//! The conversation's way to the other parts, and what travels there. Which part reads which topic: the diagram in
//! `app/wiring.rs`.
//!
//! - Every reply message carries its turn id. What travels on each topic is one type: on `[pal.inbox]` the
//!   conversation's `Input`, on each module's topic its `In`. What several parts share is in [`messages`].
//! - `[pal.speech]` carries control messages and, in one order with them, tokens from the server, the local model and
//!   canned replies alike; a reply's last token says how it ended.
//! - A `conversation::input::Report` publishes to `[pal.inbox]` from inside a handler; a failed send is only logged.
//!
//! Ending a turn:
//!
//! | Method | Generation | Held sentences | Running voice |
//! |---|---|---|---|
//! | `cancel` | stops | – | – |
//! | `discard` | stops | drops | – |
//! | `interrupt` | stops | – | cuts off |
//!
//! A `read_ahead` has an id of its own (`read-<n>`): the next request to the model cancels it.

pub(crate) mod messages;
mod wire;

use std::cell::Cell;

use mq_bridge::blocking_handler::CancelHandle;
use mq_bridge::endpoints::memory::MemoryChannel;
use mq_bridge::get_or_create_channel;
use mq_bridge::models::{Endpoint, MemoryConfig};
use mq_bridge::{CanonicalMessage, HandlerError, Publisher};
use tokio::runtime::Handle;

pub use messages::{CORRELATION_ID, End, Message, Role, Token, Turns, sent_at, trace_received, turn_id};
pub use wire::{Key, Wire};

use crate::modules::llm::{self, SERVER_CANCEL, SERVER_TOKENS};
use crate::modules::{audio_in, audio_out, stt, tts};
use crate::{Error, Result};

pub(crate) const CAPACITY: usize = 1024;
/// So many messages for the model mean that it is stuck. Below [`CAPACITY`], as the conversation would wait for room in
/// a full queue and could no longer be stopped.
const MAX_BACKLOG: usize = 256;
/// One topic per module with a route, and the conversation's own.
pub(crate) const INBOX: &str = "pal.inbox";
pub(crate) const LLM_IN: &str = "pal.llm";
pub(crate) const SPEECH: &str = "pal.speech";
pub(crate) const STT: &str = "pal.stt";
pub(crate) const AUDIO_IN: &str = "pal.audio_in";
pub(crate) const AUDIO_OUT: &str = "pal.audio_out";

/// The conversation's way into the reply routes. `app/wiring.rs` starts and stops them.
pub struct Transport {
    rt: Handle,
    routes: Routes,
    /// What waits for the model.
    waiting: MemoryChannel,
    /// Read-aheads so far; the last one's id is `read-<reads>`.
    reads: Cell<u64>,
}

impl Transport {
    /// `cancels` are those of the reply routes.
    pub(crate) async fn connect(rt: Handle, cancels: Vec<CancelHandle>) -> mq_bridge::anyhow::Result<Self> {
        let routes = Routes {
            llm: publisher(LLM_IN).await?,
            speech: publisher(SPEECH).await?,
            stt: publisher(STT).await?,
            audio_in: publisher(AUDIO_IN).await?,
            audio_out: publisher(AUDIO_OUT).await?,
            cancels,
        };
        Ok(Self { rt, routes, waiting: channel(LLM_IN), reads: Cell::new(0) })
    }

    /// Asked before each input, so the model's queue never fills up and no send of the conversation waits for room.
    pub fn check_backlog(&self) -> Result<()> {
        if self.waiting.len() < MAX_BACKLOG { Ok(()) } else { Err(Error::Routes("the model is stuck".into())) }
    }

    /// Asks for the text of 16 kHz speech; `Input::Transcribed` with this `id` follows.
    pub fn transcribe(&self, id: u64, pcm: &[f32]) -> Result<()> {
        self.send(&self.routes.stt, stt::In::Transcribe { id, pcm: pcm.to_vec() }.to_message())
    }

    /// The model reads the messages into its cache; `Spoken::Prefilled` follows.
    pub fn prefill(&self, messages: Vec<Message>) -> Result<()> {
        self.to_model(llm::In::Prefill { messages })
    }

    /// The local model reads the messages into its cache, the last one up to the byte `mark`. The next request cancels
    /// it, as the model reads on from there itself.
    pub fn read_ahead(&self, messages: Vec<Message>, mark: usize) -> Result<()> {
        self.stop_reading();
        self.reads.set(self.reads.get() + 1);
        self.send(&self.routes.llm, llm::In::ReadAhead { id: self.read_id(), messages, mark }.to_message())
    }

    fn read_id(&self) -> String {
        format!("read-{}", self.reads.get())
    }

    fn stop_reading(&self) {
        self.cancel(&self.read_id());
    }

    /// The model answers the messages; its tokens go to the voice.
    pub fn reply(&self, turn: &str, messages: Vec<Message>) -> Result<()> {
        self.to_model(llm::In::Reply { turn: turn.into(), messages })
    }

    /// A reply without the model. It takes the same way to the voice.
    pub fn say(&self, turn: &str, text: &str) -> Result<()> {
        self.stop_reading();
        self.to_speaker(tts::In::Token(Token::piece(turn, 0, text)))?;
        self.to_speaker(tts::In::Token(Token::last(turn, 1, End::Complete, "")))
    }

    /// The turn's reply, asked for next, waits for `release` or `discard`.
    pub fn hold(&self, turn: &str) -> Result<()> {
        self.to_speaker(tts::In::Hold { turn: turn.into() })
    }

    /// Speaks a held reply: what is ready now, the rest as it comes.
    pub fn release(&self, turn: &str) -> Result<()> {
        self.to_speaker(tts::In::Release { turn: turn.into() })
    }

    /// Drops a held reply and stops its generation.
    pub fn discard(&self, turn: &str) -> Result<()> {
        self.cancel(turn);
        self.to_speaker(tts::In::Discard { turn: turn.into() })
    }

    /// Stops the turn and cuts off its speech, including a sentence that slipped past the cancel.
    pub fn interrupt(&self, turn: &str) -> Result<()> {
        self.cancel(turn);
        self.to_speaker(tts::In::Stop { turn: turn.into() })?;
        let number = messages::turn_number(turn).ok_or_else(|| Error::Routes(format!("no turn '{turn}'")))?;
        self.to_audio_out(audio_out::In::Stop { turn: number })
    }

    /// Holds Pal's voice where it is, until `resume`.
    pub fn pause(&self) -> Result<()> {
        self.to_audio_out(audio_out::In::Pause)
    }

    pub fn resume(&self) -> Result<()> {
        self.to_audio_out(audio_out::In::Resume)
    }

    /// Stops the turn in every route: running work ends, waiting data is skipped. Control messages to the
    /// speaker still arrive.
    pub fn cancel(&self, turn: &str) {
        self.routes.cancels.iter().for_each(|c| c.cancel(turn));
    }

    fn to_model(&self, input: llm::In) -> Result<()> {
        self.stop_reading();
        self.send(&self.routes.llm, input.to_message())
    }

    fn to_speaker(&self, input: tts::In) -> Result<()> {
        self.send(&self.routes.speech, input.to_message())
    }

    /// Tells the microphone whether Pal's voice is active.
    pub fn voice_active(&self, active: bool) -> Result<()> {
        self.send(&self.routes.audio_in, audio_in::In::SetVoiceActive { active }.to_message())
    }

    fn to_audio_out(&self, input: audio_out::In) -> Result<()> {
        self.send(&self.routes.audio_out, input.to_message())
    }

    fn send(&self, to: &Publisher, msg: CanonicalMessage) -> Result<()> {
        self.rt.block_on(to.send(msg)).map(|_| ()).map_err(routes_error)
    }
}

/// The topics live as long as the process: what a stopped agent left in them must not reach the next one.
pub(crate) fn clear_topics() {
    for topic in [INBOX, STT, LLM_IN, SPEECH, AUDIO_IN, AUDIO_OUT, SERVER_TOKENS, SERVER_CANCEL] {
        channel(topic).drain_messages();
    }
}

fn channel(topic: &str) -> MemoryChannel {
    get_or_create_channel(&MemoryConfig::new(topic, Some(CAPACITY)))
}

/// `[pal.inbox]`: everything the conversation reacts to, as `Input`.
pub fn inbox() -> Endpoint {
    Endpoint::new_memory(INBOX, CAPACITY)
}

/// The deployed reply routes: where to send, and how to cancel a turn in them.
struct Routes {
    llm: Publisher,
    speech: Publisher,
    stt: Publisher,
    audio_in: Publisher,
    audio_out: Publisher,
    cancels: Vec<CancelHandle>,
}

pub fn failed(e: impl std::fmt::Display) -> HandlerError {
    HandlerError::NonRetryable(mq_bridge::anyhow::anyhow!("{e}"))
}

pub(crate) fn routes_error(e: impl std::fmt::Display) -> Error {
    Error::Routes(format!("{e:#}"))
}

pub(crate) async fn publisher(topic: &str) -> mq_bridge::anyhow::Result<Publisher> {
    Publisher::new(Endpoint::new_memory(topic, CAPACITY)).await
}
