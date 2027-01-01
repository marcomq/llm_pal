//! One turn: `cue` decides whether an input asks for an answer, `turn` answers it, `follow.rs` passes the
//! reply on until `done`.
//!
//! ```text
//! cue          Pause → reply prepared but held, Segment → answered, BargeIn → voice paused (barge_in.rs)
//! turn         asks for the transcript                                              (transcript.rs)
//!   understood an unfinished sentence waits first                                   (unfinished.rs)
//!   answer     asks for the reply, unless party mode took it for room talk         (answer.rs)
//!   start      transport.reply → Phase::Replying
//! follow       one report or event while the reply runs                            (follow.rs)
//! done         once the reply is complete and heard: timing, history, prefill for the next turn
//! ```

use std::time::{Duration, Instant};

use super::answer::{Prepared, Words};
use super::input::Input;
use super::transcript::Then;
use super::unfinished::{UNFINISHED_WAIT, waits_for_more};
use super::{AgentEvent, Conversation, MAX_LAG, Phase};
use crate::modules::audio_in::event::{Event, Segment};
use crate::modules::party;
use crate::think::prosody_tags::ProsodyTags;
use crate::transport::{Happened, ReplyEnd, turn_id};

impl Conversation {
    /// What the input asks Pal to answer, if anything. A reply to a pause is prepared but held back until the
    /// segment really ends.
    pub(super) fn cue(&mut self, input: Input) -> Option<Cue> {
        let (mut seg, early) = match input {
            // Someone may have begun to speak since; then party mode reports the next silence.
            Input::Quiet { talk, prompt } if !self.speaking() && !self.hearing => {
                return Some(Cue::Silence { talk, prompt });
            }
            Input::Event(Event::SpeechStart { .. }) => {
                self.speech_started();
                if self.starts_barge_in() {
                    self.pause_for_barge_in();
                }
                return None;
            }
            Input::Event(Event::BargeIn { .. }) => {
                if self.cfg.barge_in {
                    self.pause_for_barge_in();
                }
                return None;
            }
            Input::Event(Event::Pause(seg)) => (seg, true),
            Input::Event(Event::Segment(seg)) => (seg, false),
            Input::Tick
            | Input::Event(Event::Resume | Event::Hearing(_) | Event::Opened { .. } | Event::Live | Event::Lost)
            | Input::Spoken(_)
            | Input::Transcribed { .. }
            | Input::Overheard { .. }
            | Input::Quiet { .. }
            | Input::Typed(_) => {
                return None;
            }
        };
        if self.too_late() || (self.cfg.demo && seg.forced_split) {
            self.drop_speech(early);
            return None;
        }
        if let Some(before) = &self.carry {
            seg.pcm = [before.as_slice(), &seg.pcm].concat();
        }
        // Without barge-in, speech that overlaps Pal's output is ignored: it may be Pal's own voice.
        if seg.during_output && !self.cfg.barge_in {
            if !early {
                self.ignored("ignored: speech over Pal's voice without barge-in");
            }
            return None;
        }
        Some(Cue::Speech(seg, early))
    }

    pub(super) fn turn(&mut self, cue: Cue) -> Phase {
        let t0 = self.now();
        if let Some(t) = self.timing.take() {
            t.finish(None, &|e| self.send(e));
        }
        match cue {
            Cue::Silence { talk, prompt } => {
                let tags_before = self.tags.clone();
                let p = self.silence(talk, prompt, t0);
                self.start(p, t0, tags_before)
            }
            Cue::Speech(seg, early) => self.transcribe(Then::Answer { seg, early, t0 }),
        }
    }

    /// The transcript of the speech to answer is there.
    pub(super) fn turn_heard(&mut self, seg: Segment, early: bool, t0: Instant, words: Option<Words>) -> Phase {
        let Some(words) = words else { return Phase::Listening };
        if self.too_late() {
            self.drop_speech(early);
            return Phase::Listening;
        }
        self.understood(seg, early, words, t0)
    }

    /// How long ago the input being handled was sent.
    fn lag(&self) -> Duration {
        self.now().saturating_duration_since(self.sent_at)
    }

    /// Tells party mode, also if the news waited for a transcript.
    pub(super) fn speech_started(&self) {
        self.tell_party(party::In::SpeechStarted { ms_ago: self.lag().as_millis() as u64 });
    }

    /// Demo mode: the input waited, or its transcription took, longer than `MAX_LAG`.
    fn too_late(&self) -> bool {
        self.cfg.demo && self.lag() > MAX_LAG
    }

    /// Demo mode: the room's talk came faster than Pal could follow, or without a break.
    fn drop_speech(&mut self, early: bool) {
        eprintln!("llm_pal: talk dropped after {} ms", self.lag().as_millis());
        self.carry = None;
        if !early {
            self.ignored("ignored: too late or without a break in demo mode");
        }
    }

    /// The transcript is there: an unfinished sentence waits for more, anything else is answered.
    pub(super) fn understood(&mut self, seg: Segment, early: bool, words: Words, t0: Instant) -> Phase {
        if !early && waits_for_more(&words.text, seg.turn_complete, self.cfg.language) {
            self.trace("the sentence sounds unfinished, waiting");
            return Phase::Unfinished { until: words.at + UNFINISHED_WAIT, seg, words, t0 };
        }
        self.answer(seg, early, words, t0)
    }

    /// Asks for the reply; a reply to a pause stays held until the speech ends.
    pub(super) fn start(&mut self, p: Prepared, t0: Instant, tags_before: ProsodyTags) -> Phase {
        self.turns += 1;
        let id = turn_id(self.turns);
        self.last_reply = None;
        self.tell_party(party::In::Answered);
        if let Err(e) = self.transport.reply(&id, &p.said, &p.line, p.early) {
            eprintln!("llm_pal: {e}");
            self.tags = tags_before;
            return Phase::Listening;
        }
        self.tell(Happened::ReplyStarted { turn: self.turns });
        self.trace(if p.early { "reply to a pause asked for, held" } else { "reply asked for" });
        Phase::Replying(Turn {
            id,
            held: p.early,
            p,
            ending: None,
            complete: false,
            t0,
            sent_at: self.now(),
            tags_before,
            spoken: Vec::new(),
            first_piece: None,
            first_sentence: None,
            first_audio: None,
        })
    }

    /// The reply is through: logs its timing, keeps it in the history and warms the LLM for the next turn.
    pub(super) fn done(&mut self, t: Turn) -> Phase {
        self.reply_ended(if t.complete { ReplyEnd::Complete } else { ReplyEnd::Stopped });
        let now = self.now();
        let ended = t.p.ended.unwrap_or(t.t0);
        let reply = t.spoken.join(" ");
        if let Err(e) = self.transport.remember(&t.id, &t.p.line, &reply) {
            eprintln!("llm_pal: {e}");
        }
        self.tell_party(party::In::Replied {
            question: reply.trim_end().ends_with('?'),
            voice_active: self.speaking(),
        });
        let timing = Timing {
            turn: t.id,
            ended,
            marks: vec![
                ("segment", Some(t.t0)),
                ("text", Some(t.p.text_at)),
                ("prompt sent", Some(t.sent_at)),
                ("first token", t.first_piece),
                ("first sentence", t.first_sentence),
            ],
            reply,
            stt_ms: t.p.text_at.saturating_duration_since(t.t0).as_millis(),
            total_ms: now.saturating_duration_since(ended).as_millis(),
        };
        match t.first_audio {
            Some(audio) => timing.finish(Some(audio), &|e| self.send(e)),
            None if !self.speaking() => timing.finish(None, &|e| self.send(e)),
            None => self.timing = Some(timing),
        }
        self.last_reply = Some(t.spoken);
        if let Err(e) = self.transport.prefill() {
            eprintln!("llm_pal: {e}");
        }
        Phase::Listening
    }

    /// A sentence of `turn` began to play: counted for a barge-in. The first that can be heard ends the turn's timing.
    pub(super) fn audible(&mut self, turn: &str, sentence: u64, at: Option<Instant>) {
        if !self.voice.contains(&sentence) {
            return;
        }
        if self.heard.0 != turn {
            self.heard = (turn.to_string(), 0);
        }
        self.heard.1 += 1;
        let Some(at) = at else { return };
        if let Phase::Replying(t) = &mut self.phase
            && t.id == turn
        {
            t.first_audio.get_or_insert(at);
        } else if self.timing.as_ref().is_some_and(|t| t.turn == turn)
            && let Some(t) = self.timing.take()
        {
            t.finish(Some(at), &|e| self.send(e));
        }
    }

    /// Only one reply runs at a time, the last one started.
    pub(super) fn reply_ended(&self, how: ReplyEnd) {
        self.tell(Happened::ReplyEnded { turn: self.turns, how });
    }

    /// The voice has begun with the reply of `t`.
    pub(super) fn begun(&self, t: &Turn) -> bool {
        self.heard.0 == t.id
    }

    /// The turn is dropped unheard: the routes discard it and the prosody tags forget it. If it answered a pause, the
    /// model reads its line ahead up to the last word, which may change as the user goes on; the rest likely stays.
    pub(super) fn drop_turn(&mut self, t: Turn, how: ReplyEnd) -> Phase {
        self.reply_ended(how);
        if let Err(e) = self.transport.discard(&t.id) {
            eprintln!("llm_pal: {e}");
        }
        if t.p.early
            && let Err(e) = self.transport.read_ahead(&t.id, &t.p.text(), &t.p.line)
        {
            eprintln!("llm_pal: {e}");
        }
        self.tags = t.tags_before;
        Phase::Listening
    }
}

/// A started turn, until its reply is done.
pub(super) struct Turn {
    pub(super) id: String,
    pub(super) p: Prepared,
    /// Held back until the speech really ends; starts as `p.early`.
    pub(super) held: bool,
    /// A held reply's final segment that sounds unfinished, and when it arrived: the reply is released
    /// `UNFINISHED_WAIT` later unless the user goes on.
    pub(super) ending: Option<(Instant, Segment)>,
    /// All of its sentences are queued.
    pub(super) complete: bool,
    t0: Instant,
    sent_at: Instant,
    pub(super) tags_before: ProsodyTags,
    pub(super) spoken: Vec<String>,
    pub(super) first_piece: Option<Instant>,
    pub(super) first_sentence: Option<Instant>,
    /// When its first sentence began to play.
    pub(super) first_audio: Option<Instant>,
}

/// What a turn answers: speech up to a pause (`true`) or its end, or in party mode the room's talk before a
/// silence with the model's prompt about it.
pub(super) enum Cue {
    Speech(Segment, bool),
    Silence { talk: Vec<String>, prompt: String },
}

/// One turn's milestones, logged in ms from the end of speech once its first audio played; negative for a reply
/// prepared during a pause.
pub(super) struct Timing {
    turn: String,
    ended: Instant,
    marks: Vec<(&'static str, Option<Instant>)>,
    reply: String,
    stt_ms: u128,
    total_ms: u128,
}

impl Timing {
    /// Logs the milestones and reports the turn; `audio` is when its first sound played, if it did.
    pub(super) fn finish(self, audio: Option<Instant>, send: &dyn Fn(AgentEvent)) {
        let ms = |at: Instant| match at.checked_duration_since(self.ended) {
            Some(after) => after.as_millis() as i64,
            None => -(self.ended.duration_since(at).as_millis() as i64),
        };
        let parts: Vec<String> = (self.marks.iter().copied().chain([("audio", audio)]))
            .map(|(name, at)| at.map_or(format!("{name} -"), |at| format!("{name} {}", ms(at))))
            .collect();
        eprintln!("llm_pal: {} ms after end of speech: {}", self.turn, parts.join(", "));
        send(AgentEvent::TurnDone {
            reply: self.reply,
            stt_ms: self.stt_ms,
            first_sentence_ms: audio.map(|at| at.saturating_duration_since(self.ended).as_millis()),
            total_ms: self.total_ms,
        });
    }
}
