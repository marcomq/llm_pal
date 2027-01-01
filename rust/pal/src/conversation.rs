//! The control center: Pal's main loop, the handler of the route `pal_conversation`. Everything Pal does starts here.
//!
//! Loading, starting and stopping: `app.rs`. How the parts are connected: `app/wiring.rs`.
//!
//! ```text
//!   Phase        input                    →
//!   Prefilling   Prefilled, then mic live   Listening → AgentEvent::Ready, greeting (at the latest after LIVE_TIMEOUT)
//!   Listening    speech (cue → turn)        Transcribing                            conversation/turn.rs
//!   Transcribing its transcript             Replying, Unfinished or Listening       conversation/transcript.rs
//!   Unfinished   speech starts or goes on   Listening, the audio kept in `carry`   conversation/unfinished.rs
//!                UNFINISHED_WAIT passed     answered → Replying                    conversation/answer.rs
//!   Replying     reports, held reply, …     Replying until done                    conversation/follow.rs
//!                Done                       Listening
//! ```
//!
//! Alongside: `barge_in.rs` (speech while Pal speaks).
//! See AGENTS.md for each step.

mod answer;
mod barge_in;
mod follow;
pub mod input;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod properties;
#[cfg(test)]
pub(crate) mod tests;
mod transcript;
mod turn;
mod unfinished;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::modules::audio_in::event::{Event, Segment};
use crate::modules::party;
use crate::think::language::Language;
use crate::think::prosody_tags::ProsodyTags;
use crate::transport::messages::turn_number;
use crate::transport::{Happened, Transport};
use crate::{Error, Result};
use answer::Words;
use input::{Input, Spoken};
use transcript::Transcribing;
use turn::{Timing, Turn};

impl Conversation {
    /// The main loop's body: moves the conversation on by one input from `[pal.inbox]`.
    /// An error ends the conversation.
    fn handle(&mut self, input: Input) -> Result<()> {
        if self.quit() {
            return Err(Error::Stopped);
        }
        self.transport.check_backlog()?;
        match &input {
            Input::Event(Event::SpeechStart { .. }) => self.tell(Happened::SpeechStarted),
            Input::Event(Event::Hearing(hearing)) => {
                self.hearing = *hearing;
                self.shared.hearing.store(*hearing, Ordering::Relaxed);
                self.tell_party(party::In::Hearing { active: *hearing });
                return Ok(());
            }
            Input::Event(Event::Opened { device }) => {
                self.device.clone_from(device);
                return Ok(());
            }
            Input::Event(Event::Live) => {
                self.live = true;
                return Ok(());
            }
            Input::Event(Event::Lost) => return Err(Error::Audio("the microphone stopped".into())),
            Input::Spoken(Spoken::AudioLost { error }) => return Err(Error::Audio(error.clone())),
            _ => {}
        }
        if !matches!(self.phase, Phase::Transcribing(_)) {
            return self.step(input);
        }
        match input {
            Input::Transcribed { id, text } => self.transcript(id, text, true),
            Input::Overheard { id, text } => self.transcript(id, Ok(text), false),
            // The next tick comes in 20 ms; party mode reports the silence again if there is still one.
            Input::Tick | Input::Quiet { .. } => {}
            input => self.waiting.push_back((input, self.sent_at)),
        }
        while !matches!(self.phase, Phase::Transcribing(_))
            && let Some((input, sent_at)) = self.waiting.pop_front()
        {
            self.sent_at = sent_at;
            self.step(input)?;
        }
        self.check_transcription()
    }

    /// Handles an input while no transcript is awaited.
    fn step(&mut self, input: Input) -> Result<()> {
        match &input {
            Input::Spoken(Spoken::Audible { turn, sentence, at }) => self.audible(turn, *sentence, *at),
            Input::Spoken(Spoken::Ended { sentence, .. }) => {
                if self.voice.contains(sentence) {
                    self.voice.retain(|s| s != sentence);
                    self.voice_changed();
                }
            }
            // The text is still there to read, so the turn goes on.
            Input::Spoken(Spoken::Unvoiced { turn, sentence, error }) if self.voice.contains(sentence) => {
                if let Some(turn) = turn_number(turn) {
                    self.tell(Happened::VoiceFailed { turn });
                }
                self.send(AgentEvent::ReplyFailed(error.clone()));
            }
            // No `Phase::Replying` follows the greeting, so its reports are passed on here.
            Input::Spoken(Spoken::Said { turn, sentence, text, .. }) if self.greeting && turn == GREETING_TURN => {
                self.voice.push(*sentence);
                self.voice_changed();
                self.send(AgentEvent::Said(text.clone()));
            }
            Input::Spoken(Spoken::Failed { turn, error }) if self.greeting && turn == GREETING_TURN => {
                eprintln!("llm_pal: {error}");
                self.greeting = false;
                self.send(AgentEvent::ReplyFailed(error.clone()));
            }
            // A greeting without a word: no voice will end it.
            Input::Spoken(Spoken::Done { turn }) if turn == GREETING_TURN && !self.speaking() => self.greeting = false,
            _ => {}
        }
        let phase = match (std::mem::replace(&mut self.phase, Phase::Listening), input) {
            (Phase::Prefilling { since, live_by: None }, Input::Spoken(Spoken::Prefilled)) => self.ready(since, None),
            (Phase::Prefilling { .. }, Input::Spoken(Spoken::Failed { error, .. })) => {
                return Err(Error::Llm(error));
            }
            (Phase::Prefilling { since, live_by: Some(by) }, _) => self.ready(since, Some(by)),
            (Phase::Prefilling { since, live_by }, _) => Phase::Prefilling { since, live_by },
            (phase, Input::Typed(text)) => self.typed(phase, text),
            (Phase::Listening, input) => self.listening(input),
            // New speech, or after a forced split the rest of the same speech, which comes without a `SpeechStart`.
            (
                Phase::Unfinished { seg, .. },
                input @ Input::Event(Event::SpeechStart { .. } | Event::Pause(_) | Event::Segment(_)),
            ) => {
                self.trace("the user goes on with the unfinished sentence");
                self.carry = Some(seg.pcm);
                self.listening(input)
            }
            (Phase::Unfinished { until, seg, words, t0 }, _) if self.now() >= until => {
                self.answer(seg, false, words, t0)
            }
            (Phase::Unfinished { until, seg, words, t0 }, _) => Phase::Unfinished { until, seg, words, t0 },
            (Phase::Replying(turn), input) => self.follow(turn, input),
            (phase @ Phase::Transcribing(_), _) => phase,
        };
        self.enter(phase);
        Ok(())
    }

    fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        if matches!(self.phase, Phase::Listening)
            && let Some(seg) = self.pending.take()
        {
            self.phase = self.listening(Input::Event(Event::Segment(seg)));
        }
        self.shared.set(match self.phase {
            Phase::Prefilling { .. } => State::Loading,
            _ if self.speaking() => State::Speaking,
            Phase::Listening => State::Listening,
            Phase::Transcribing(_) | Phase::Unfinished { .. } | Phase::Replying(_) => State::Thinking,
        });
    }

    /// The first prompt, which is slow, has left the system prompt in the LLM's cache: Pal listens once the
    /// microphone is live, or at `live_by` without it. Checked per input, so `stop` and `Lost` still come through.
    fn ready(&mut self, loading_since: Instant, live_by: Option<Instant>) -> Phase {
        let now = self.now();
        let live_by = live_by.unwrap_or_else(|| {
            eprintln!("llm_pal: llm prefilled after {} ms", now.duration_since(loading_since).as_millis());
            now + LIVE_TIMEOUT
        });
        if !self.live && now < live_by {
            return Phase::Prefilling { since: loading_since, live_by: Some(live_by) };
        }
        if !self.live {
            eprintln!("llm_pal: no sound from '{}' yet", self.device);
        }
        self.send(AgentEvent::Ready { device: self.device.clone() });
        self.greet();
        Phase::Listening
    }

    /// Says that Pal listens, as turn 0, outside the history: words after a barge-in stop it like a reply.
    fn greet(&mut self) {
        match self.transport.greet(GREETING_TURN) {
            Ok(()) => self.greeting = true,
            Err(e) => eprintln!("llm_pal: {e}"),
        }
    }

    /// No turn runs: an input that asks for an answer starts one.
    fn listening(&mut self, input: Input) -> Phase {
        if matches!(input, Input::Tick) {
            self.resume_if_quiet();
        }
        match self.cue(input) {
            Some(cue) => self.turn(cue),
            None => Phase::Listening,
        }
    }
}

/// Where the conversation stands between two inputs.
#[expect(clippy::large_enum_variant, reason = "one move per input, every 20 ms at most")]
enum Phase {
    /// Loaded; the LLM reads the system prompt, then (`live_by` set) the microphone gets live. Its events are dropped.
    Prefilling { since: Instant, live_by: Option<Instant> },
    /// No turn runs; Pal may still be speaking the last reply.
    Listening,
    /// Speech is being transcribed; what comes meanwhile waits in `Conversation::waiting`.
    Transcribing(Transcribing),
    /// A final segment whose transcript sounds unfinished: answered at `until` unless the user goes on first.
    Unfinished { until: Instant, seg: Segment, words: Words, t0: Instant },
    /// A started turn, until its reply is done.
    Replying(Turn),
}

pub(crate) struct Conversation {
    cfg: Config,
    /// The current time, for every deadline and measurement: tests set it instead of waiting.
    clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    shared: Arc<Shared>,
    events: Sender<AgentEvent>,
    transport: Transport,
    /// What `audio_in` reported last: whether the user speaks, whether the microphone delivers sound, and its name.
    hearing: bool,
    live: bool,
    device: String,
    tags: ProsodyTags,
    phase: Phase,
    /// Inputs that came during `Phase::Transcribing`, in order, each with its `sent_at`.
    waiting: VecDeque<(Input, Instant)>,
    /// Transcripts asked for so far.
    transcripts: u64,
    /// Speech that came while a reply ran, answered once it is done.
    pending: Option<Segment>,
    /// Speech of an unfinished sentence, put before the next segment.
    carry: Option<Vec<f32>>,
    turns: u64,
    /// When the input being handled was sent; it may have waited in `[pal.inbox]`.
    sent_at: Instant,
    /// The sentences of Pal's voice that are queued or play; a stop empties it, and what is still reported of them
    /// is ignored.
    voice: Vec<u64>,
    /// What `audio_in` knows of it.
    voice_told: bool,
    /// The greeting is queued or plays, until the voice is silent: a typed line stops it even before it is audible.
    greeting: bool,
    timing: Option<Timing>,
    /// Pal's voice is paused for speech during output since then (`None` while it keeps quiet): words stop the
    /// reply, a cough or noise lets it go on.
    barge: Option<Option<Instant>>,
    /// The sentences of the last reply in the history, cut to what was heard if the user interrupts it.
    last_reply: Option<Vec<String>>,
    /// How many sentences of which turn began to play (`Spoken::Audible`).
    heard: (String, usize),
    record_dir: Option<PathBuf>,
}

impl Conversation {
    pub(crate) fn new(
        cfg: Config,
        shared: Arc<Shared>,
        events: Sender<AgentEvent>,
        transport: Transport,
        loading_since: Instant,
    ) -> Self {
        Self {
            cfg,
            clock: Arc::new(Instant::now),
            shared,
            events,
            transport,
            hearing: false,
            live: false,
            device: String::new(),
            tags: ProsodyTags::default(),
            phase: Phase::Prefilling { since: loading_since, live_by: None },
            waiting: VecDeque::new(),
            transcripts: 0,
            pending: None,
            carry: None,
            turns: 0,
            sent_at: Instant::now(),
            voice: Vec::new(),
            voice_told: false,
            greeting: false,
            timing: None,
            barge: None,
            last_reply: None,
            heard: (String::new(), 0),
            record_dir: std::env::var_os("PAL_RECORD_DIR").map(PathBuf::from),
        }
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    fn quit(&self) -> bool {
        self.shared.quit.load(Ordering::SeqCst)
    }

    /// Pal's voice plays: from the first sentence queued until the last one has ended.
    fn speaking(&self) -> bool {
        !self.voice.is_empty()
    }

    /// After every change of `voice`: tells the microphone, and once it is silent, the greeting and any question
    /// Pal asked are over.
    fn voice_changed(&mut self) {
        let active = self.speaking();
        if active != self.voice_told {
            match self.transport.voice_active(active) {
                Ok(()) => self.voice_told = active,
                Err(e) => eprintln!("llm_pal: {e}"),
            }
            self.tell_party(party::In::Voice { active });
        }
        if self.speaking() {
            return;
        }
        self.greeting = false;
        if let Some(t) = self.timing.take() {
            t.finish(None, &|e| self.send(e));
        }
    }

    fn tell_party(&self, input: party::In) {
        if let Err(e) = self.transport.party(input) {
            eprintln!("llm_pal: {e}");
        }
    }

    /// Stops the turn and Pal's voice, also what still plays of the turns before it.
    fn interrupt(&mut self, turn: &str) {
        if let Err(e) = self.transport.interrupt(turn) {
            eprintln!("llm_pal: {e}");
        }
        self.voice.clear();
        self.voice_changed();
    }

    /// Handles an input that was sent at `sent_at`.
    pub(crate) fn receive(&mut self, input: Input, sent_at: Instant) -> Result<()> {
        self.sent_at = sent_at;
        self.handle(input)
    }

    /// The conversation is over: says why, unless it was asked to stop. A running reply is cancelled, as it would hold
    /// up its route's stop for seconds.
    pub(crate) fn end(&self, error: &Error) {
        if !matches!(error, Error::Stopped) {
            self.send(AgentEvent::Failed(error.to_string()));
        }
        let turn = match &self.phase {
            Phase::Replying(turn) => Some(turn),
            Phase::Transcribing(speech) => speech.turn(),
            _ => None,
        };
        if let Some(turn) = turn {
            self.transport.cancel(&turn.id);
        }
    }

    fn send(&self, event: AgentEvent) {
        let _ = self.events.send(event);
    }

    /// Tells the observers.
    fn tell(&self, what: Happened) {
        self.transport.tell(what);
    }

    /// The conversation trace: what was decided and why, never what was said. Off unless the log filter has
    /// `pal::trace=debug`. Speech that has no turn yet counts to the last one.
    fn trace(&self, decided: &'static str) {
        tracing::debug!(target: TRACE, turn = self.turns, "{decided}");
    }

    /// Speech Pal doesn't answer.
    fn ignored(&self, why: &'static str) {
        self.trace(why);
        self.tell(Happened::Ignored);
        self.send(AgentEvent::Ignored);
    }
}

/// The conversation trace in the log filter.
pub(crate) const TRACE: &str = "pal::trace";
/// The greeting's turn id, before the first turn.
const GREETING_TURN: &str = "turn-0";
/// Demo mode: speech whose transcript isn't ready this long after it was heard is dropped.
const MAX_LAG: Duration = Duration::from_millis(2500);
const LIVE_TIMEOUT: Duration = Duration::from_secs(5);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Loading,
    Listening,
    Thinking,
    Speaking,
    Stopped,
}

#[derive(Debug)]
pub enum AgentEvent {
    Ready {
        device: String,
    },
    /// What the user said, with prosody tags.
    Heard(String),
    /// A sentence of the reply, as it is queued for speech.
    Said(String),
    /// `first_sentence_ms` (until the first sound played) and `total_ms` (until the reply was queued) count from
    /// the end of the segment; a reply prepared during a pause can be ready at 0. `stt_ms` is the transcription
    /// time. Sent once the reply's first sound played, or when the next turn starts.
    TurnDone {
        reply: String,
        stt_ms: u128,
        first_sentence_ms: Option<u128>,
        total_ms: u128,
    },
    Interrupted,
    /// Speech during output without barge-in.
    Ignored,
    /// The model failed on a turn, e.g. a server that isn't reachable; the agent keeps listening.
    ReplyFailed(String),
    /// The agent stopped.
    Failed(String),
}

/// What of the settings the conversation needs.
pub struct Config {
    pub language: Language,
    /// See [`crate::app::AgentConfig`].
    pub barge_in: bool,
    pub demo: bool,
}

/// What the UI reads at any time, and its wish to end the conversation.
#[derive(Default)]
pub(crate) struct Shared {
    pub state: AtomicU8,
    pub quit: AtomicBool,
    pub hearing: AtomicBool,
}

impl Shared {
    pub fn set(&self, s: State) {
        self.state.store(s as u8, Ordering::Relaxed);
    }
}
