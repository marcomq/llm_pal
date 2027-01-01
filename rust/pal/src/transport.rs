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

mod facts;
pub(crate) mod messages;
mod wire;

use std::cell::Cell;

use mq_bridge::blocking_handler::CancelHandle;
use mq_bridge::endpoints::memory::MemoryChannel;
use mq_bridge::get_or_create_channel;
use mq_bridge::models::{Endpoint, MemoryConfig};
use mq_bridge::{CanonicalMessage, HandlerError, Publisher};
use tokio::runtime::Handle;

pub use facts::{Fact, Happened, ReplyEnd};
pub(crate) use facts::{Observers, events_of};
pub use messages::{CORRELATION_ID, End, Message, Request, Role, Token, Turns, sent_at, trace_received, turn_id};
pub use wire::{Key, Wire};

use crate::modules::llm::{SERVER_CANCEL, SERVER_TOKENS};
use crate::modules::{audio_in, audio_out, party, pipeline, stt, tts};
use crate::{Error, Result};

pub(crate) const CAPACITY: usize = 1024;
/// So many messages on the way to a reply mean that a step is stuck. Far below [`CAPACITY`]: the pipeline and its
/// steps send to each other, so with full queues they would wait for each other, and the conversation for them.
const MAX_BACKLOG: usize = 256;
/// One topic per module, and the conversation's own.
pub(crate) const INBOX: &str = "pal.inbox";
pub(crate) const TYPED: &str = "pal.typed";
pub(crate) const PARTY: &str = "pal.party";
pub(crate) const PIPELINE: &str = "pal.pipeline";
pub(crate) const MEMORY: &str = "pal.memory";
pub(crate) const PERSONA: &str = "pal.persona";
pub(crate) const LLM_IN: &str = "pal.llm";
pub(crate) const SPEECH: &str = "pal.speech";
pub(crate) const STT: &str = "pal.stt";
pub(crate) const AUDIO_IN: &str = "pal.audio_in";
pub(crate) const AUDIO_OUT: &str = "pal.audio_out";

/// The conversation's way into the reply routes. `app/wiring.rs` starts and stops them.
pub struct Transport {
    rt: Handle,
    routes: Routes,
    observers: Observers,
    /// The queues of the pipeline and its steps.
    steps: [MemoryChannel; 3],
    /// Read-aheads so far; the last one's id is `read-<reads>`.
    reads: Cell<u64>,
}

impl Transport {
    /// `cancels` are those of the reply routes. Without `party`, nobody reads its topic, so nothing is sent there.
    pub(crate) async fn connect(
        rt: Handle,
        cancels: Vec<CancelHandle>,
        party: bool,
        observers: Observers,
    ) -> mq_bridge::anyhow::Result<Self> {
        let routes = Routes {
            party: if party { Some(publisher(PARTY).await?) } else { None },
            pipeline: publisher(PIPELINE).await?,
            speech: publisher(SPEECH).await?,
            stt: publisher(STT).await?,
            audio_in: publisher(AUDIO_IN).await?,
            audio_out: publisher(AUDIO_OUT).await?,
            cancels,
        };
        let steps = [PIPELINE, MEMORY, PERSONA].map(channel);
        Ok(Self { rt, routes, observers, steps, reads: Cell::new(0) })
    }

    /// Asked before each input, so the queues never fill up and no send of the conversation waits for room.
    pub fn check_backlog(&self) -> Result<()> {
        let waiting: usize = self.steps.iter().map(MemoryChannel::len).sum();
        if waiting < MAX_BACKLOG { Ok(()) } else { Err(Error::Routes("the way to a reply is stuck".into())) }
    }

    /// Asks for the text of 16 kHz speech; `Input::Transcribed` with this `id` follows.
    pub fn transcribe(&self, id: u64, pcm: &[f32]) -> Result<()> {
        self.send(&self.routes.stt, stt::In::Transcribe { id, pcm: pcm.to_vec() }.to_message())
    }

    /// The model reads the conversation so far into its cache; `Spoken::Prefilled` follows.
    pub fn prefill(&self) -> Result<()> {
        self.request(Request::Prefill)
    }

    /// The local model reads the line of the dropped `turn` into its cache, up to the last word, while the user goes
    /// on saying it. The next request cancels it, as the model reads on from there itself.
    pub fn read_ahead(&self, turn: &str, text: &str, line: &str) -> Result<()> {
        self.stop_reading();
        self.reads.set(self.reads.get() + 1);
        let request =
            Request::ReadAhead { id: self.read_id(), turn: turn.into(), text: text.into(), line: line.into() };
        self.to_pipeline(pipeline::In::Request(request))
    }

    fn read_id(&self) -> String {
        format!("read-{}", self.reads.get())
    }

    fn stop_reading(&self) {
        let id = self.read_id();
        self.routes.cancels.iter().for_each(|c| c.cancel(&id));
    }

    /// Starts the reply to `line`; `said` are its words without tags. A `held` reply waits in the gate for `release`
    /// or `discard`.
    pub fn reply(&self, turn: &str, said: &[String], line: &str, held: bool) -> Result<()> {
        self.hold(turn, held)?;
        self.request(Request::Reply { turn: turn.into(), said: said.to_vec(), line: line.into() })
    }

    /// Says that Pal listens, as `turn`.
    pub fn greet(&self, turn: &str) -> Result<()> {
        self.to_pipeline(pipeline::In::Greet { turn: turn.into() })
    }

    /// Keeps the turn for the requests after it.
    pub fn remember(&self, turn: &str, line: &str, reply: &str) -> Result<()> {
        self.to_pipeline(pipeline::In::Remember { turn: turn.into(), line: line.into(), reply: reply.into() })
    }

    /// Only `heard` of the turn's reply was heard.
    pub fn cut(&self, turn: &str, heard: &str) -> Result<()> {
        self.to_pipeline(pipeline::In::Cut { turn: turn.into(), heard: heard.into() })
    }

    /// Tells party mode what happens, if it is on.
    pub fn party(&self, input: party::In) -> Result<()> {
        self.routes.party.as_ref().map_or(Ok(()), |party| self.send(party, input.to_message()))
    }

    /// Tells the observers what happened, without waiting for them.
    pub fn tell(&self, what: Happened) {
        self.observers.tell(what);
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

    fn hold(&self, turn: &str, held: bool) -> Result<()> {
        if held { self.to_speaker(tts::In::Hold { turn: turn.into() }) } else { Ok(()) }
    }

    fn request(&self, request: Request) -> Result<()> {
        self.stop_reading();
        self.to_pipeline(pipeline::In::Request(request))
    }

    fn to_pipeline(&self, input: pipeline::In) -> Result<()> {
        self.send(&self.routes.pipeline, input.to_message())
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
    for topic in [
        INBOX,
        TYPED,
        STT,
        PARTY,
        PIPELINE,
        MEMORY,
        PERSONA,
        LLM_IN,
        SPEECH,
        AUDIO_IN,
        AUDIO_OUT,
        SERVER_TOKENS,
        SERVER_CANCEL,
    ] {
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
    party: Option<Publisher>,
    pipeline: Publisher,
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
