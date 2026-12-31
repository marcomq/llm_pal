//! What travels on each topic, as one Rust type per topic: `[pal.inbox]` [`Input`],
//! and each module's `In`.
//!
//! A turn's data (requests, tokens) carries the turn in `correlation_id`. mq-bridge's `CancelHandle`
//! cancels by that key, so a cancelled turn's waiting data is skipped in every route. Control messages to the
//! speaker (`Hold`, `Release`, `Discard`, `Stop`, `Pause`, `Resume`) carry the turn under `turn` instead: a cancel
//! never drops them.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mq_bridge::CanonicalMessage;

use crate::modules::audio_in::event::{EVENT, Event};
use crate::{Error, Result};

/// mq-bridge's key for the id a message belongs to; here always the turn.
pub const CORRELATION_ID: &str = "correlation_id";
/// The turn of a control message, which a cancel must not skip.
pub(crate) const TURN: &str = "turn";
const SENTENCE: &str = "sentence";
/// The id of the speech that was transcribed.
const TRANSCRIPT: &str = "transcript";
pub(crate) const KIND: &str = "kind";
/// How long before the message was made a report's `at` was, in µs.
const AT_BEFORE: &str = "at_before_us";
/// mq-bridge's `stream_to` keys, used for every token.
const STREAM_INDEX: &str = "mqb.stream.index";
const STREAM_END: &str = "mqb.stream.end";
const STREAM_STATUS: &str = "mqb.stream.status";

/// A message whose kind its topic doesn't know, or without what its kind needs: an error, never a default.
pub(crate) fn unreadable(topic: &str, msg: &CanonicalMessage) -> Error {
    let kind = if msg.has_metadata(EVENT) { meta(msg, EVENT) } else { meta(msg, KIND) };
    Error::Routes(format!("{topic}: unreadable message of kind '{kind}'"))
}

pub(crate) fn meta<'a>(msg: &'a CanonicalMessage, key: &str) -> &'a str {
    msg.get_metadata(key).unwrap_or("")
}

/// The turn of a data or control message; empty for a message of no turn, such as a prefill (a read-ahead has an id of its own).
pub(crate) fn turn_of(msg: &CanonicalMessage) -> String {
    Some(meta(msg, CORRELATION_ID)).filter(|turn| !turn.is_empty()).unwrap_or(meta(msg, TURN)).to_string()
}

/// 16 kHz mono speech as mq-bridge-onnx's `transcribe` task reads it.
pub(crate) fn pcm_message(pcm: &[f32]) -> CanonicalMessage {
    CanonicalMessage::new(pcm.iter().flat_map(|s| s.to_le_bytes()).collect(), None)
        .with_metadata_kv(mq_bridge_onnx::DTYPE_KEY, "float32")
        .with_metadata_kv(mq_bridge_onnx::SHAPE_KEY, pcm.len().to_string())
        .with_metadata_kv("audio_sample_rate", "16000")
}

pub(crate) fn pcm_of(msg: &CanonicalMessage) -> Vec<f32> {
    msg.payload.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// Turns are numbered from 1; the greeting is 0.
pub fn turn_id(number: u64) -> String {
    format!("turn-{number}")
}

pub(crate) fn turn_number(id: &str) -> Option<u64> {
    id.strip_prefix("turn-")?.parse().ok()
}

/// An event, a report or a transcript. If it can't be read, the conversation would wait for what it said.
pub fn from_pal(msg: &CanonicalMessage) -> bool {
    [EVENT, TURN, TRANSCRIPT].iter().any(|key| msg.has_metadata(key))
}

/// Logs a message as it reaches `route`, with its age: the time since its id was made.
pub fn trace_received(route: &str, msg: &CanonicalMessage) {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    let either = |a: &str, b: &str| Some(meta(msg, a)).filter(|v| !v.is_empty()).unwrap_or(meta(msg, b)).to_string();
    tracing::trace!(
        route,
        turn = either(CORRELATION_ID, TURN),
        kind = either(KIND, crate::modules::audio_in::event::EVENT),
        index = meta(msg, STREAM_INDEX),
        age_us = age_us(msg.message_id),
        id = %mq_bridge::canonical_message::format_message_id(msg.message_id),
        "received"
    );
}

/// Microseconds since `id` was made. mq-bridge's ids are UUID v7: 48 bits of Unix milliseconds, the version, then
/// the millisecond's fraction in sixteenths.
fn age_us(id: u128) -> i64 {
    let ms = (id >> 80) as i64;
    let sixteenths = ((id >> 72) & 0xF) as i64;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as i64);
    now - (ms * 1000 + sixteenths * 1000 / 16)
}

/// When `msg` was made, before it waited in its topic.
pub fn sent_at(msg: &CanonicalMessage) -> Instant {
    let now = Instant::now();
    now.checked_sub(Duration::from_micros(age_us(msg.message_id).max(0) as u64)).unwrap_or(now)
}

/// How a reply ended, on its last token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Complete,
    Cancelled,
    /// The token's text is the error.
    Failed,
}

/// A piece of a reply in mq-bridge's `stream_to` format, the same for the local model, a server and canned replies.
/// The last token of a reply has `end` set and no text unless it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub turn: String,
    pub index: usize,
    pub text: String,
    pub end: Option<End>,
}

impl Token {
    pub fn piece(turn: &str, index: usize, text: &str) -> Self {
        Self { turn: turn.into(), index, text: text.into(), end: None }
    }

    pub fn last(turn: &str, index: usize, end: End, text: &str) -> Self {
        Self { turn: turn.into(), index, text: text.into(), end: Some(end) }
    }

    pub fn to_message(&self) -> CanonicalMessage {
        let msg = CanonicalMessage::from(self.text.as_str())
            .with_metadata_kv(CORRELATION_ID, &self.turn)
            .with_metadata_kv(STREAM_INDEX, self.index.to_string())
            .with_metadata_kv(STREAM_END, self.end.is_some().to_string());
        match self.end {
            Some(End::Complete) => msg.with_metadata_kv(STREAM_STATUS, "complete"),
            Some(End::Cancelled) => msg.with_metadata_kv(STREAM_STATUS, "cancelled"),
            Some(End::Failed) => msg.with_metadata_kv(STREAM_STATUS, "error"),
            None => msg,
        }
    }

    pub(crate) fn is_token(msg: &CanonicalMessage) -> bool {
        msg.has_metadata(STREAM_END)
    }

    pub fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        let (turn, index) = (meta(msg, CORRELATION_ID), meta(msg, STREAM_INDEX).parse());
        let end = match (meta(msg, STREAM_END), meta(msg, STREAM_STATUS)) {
            ("false", _) => Some(None),
            ("true", "complete") => Some(Some(End::Complete)),
            ("true", "error") => Some(Some(End::Failed)),
            ("true", "cancelled") => Some(Some(End::Cancelled)),
            _ => None,
        };
        match (index, end) {
            (Ok(index), Some(end)) if !turn.is_empty() => {
                Ok(Self { turn: turn.to_string(), index, text: msg.get_payload_str().into_owned(), end })
            }
            _ => Err(Error::Routes(format!("unreadable token of turn '{turn}'"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// Serialises like an OpenAI chat message, so the same request can go to an external model.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self { role, content: content.into() }
    }
}

/// The user's lines and Pal's replies, oldest first.
pub type Turns = Vec<(String, String)>;

/// What the conversation wants from the reply side; `memory` and `persona` add their part on the way to the model.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Request {
    /// Read the conversation so far, so the next reply comes sooner; no reply.
    Prefill,
    /// The same while the user goes on with the line of the dropped `turn`, until `id` is cancelled.
    ReadAhead { id: String, turn: String, text: String, line: String },
    /// Answer `line`. `said` are its words without tags, or the lines of the room's talk.
    Reply { turn: String, said: Vec<String>, line: String },
}

impl Request {
    /// By which it is cancelled.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Prefill => None,
            Self::ReadAhead { id, .. } => Some(id),
            Self::Reply { turn, .. } => Some(turn),
        }
    }
}

/// An input as JSON; `kind` is for the log.
pub(crate) fn json_message(kind: &str, input: &impl serde::Serialize) -> CanonicalMessage {
    CanonicalMessage::from(serde_json::to_string(input).expect("an input serializes")).with_metadata_kv(KIND, kind)
}

pub(crate) fn from_json<T: serde::de::DeserializeOwned>(topic: &str, msg: &CanonicalMessage) -> Result<T> {
    serde_json::from_slice(&msg.payload).map_err(|_| unreadable(topic, msg))
}

/// `[pal.inbox]`: everything the conversation reacts to, in arrival order.
pub enum Input {
    /// About every 20 ms: the conversation checks its waiting times.
    Tick,
    Event(Event),
    Spoken(Spoken),
    /// The text of the speech sent as `id`, empty if nothing was understood, or why there is none.
    Transcribed {
        id: u64,
        text: std::result::Result<String, String>,
    },
    /// The same for speech that party mode took for room talk.
    Overheard {
        id: u64,
        text: String,
    },
    /// Party mode: the room went quiet after this talk; `prompt` asks the model for a remark.
    Quiet {
        talk: Vec<String>,
        prompt: String,
    },
    /// A line the user typed instead of saying it.
    Typed(String),
}

impl Input {
    pub fn typed(text: &str) -> CanonicalMessage {
        CanonicalMessage::from(text).with_metadata_kv(KIND, "typed")
    }

    pub fn transcribed(id: &str, text: std::result::Result<&str, &str>) -> CanonicalMessage {
        let (kind, text) = match text {
            Ok(text) => ("transcribed", text),
            Err(error) => ("not_transcribed", error),
        };
        CanonicalMessage::from(text).with_metadata_kv(KIND, kind).with_metadata_kv(TRANSCRIPT, id)
    }

    pub fn overheard(id: u64, text: &str) -> CanonicalMessage {
        CanonicalMessage::from(text).with_metadata_kv(KIND, "overheard").with_metadata_kv(TRANSCRIPT, id.to_string())
    }

    pub fn quiet(talk: &[String], prompt: &str) -> CanonicalMessage {
        json_message("quiet", &(talk, prompt))
    }

    pub fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        if msg.has_metadata(EVENT) {
            return Event::from_message(msg).map(Input::Event).ok_or_else(|| unreadable("pal.inbox", msg));
        }
        let turn = || meta(msg, TURN).to_string();
        let text = || msg.get_payload_str().into_owned();
        match meta(msg, KIND) {
            "typed" => return Ok(Input::Typed(text())),
            "quiet" => return from_json("pal.inbox", msg).map(|(talk, prompt)| Input::Quiet { talk, prompt }),
            kind @ ("transcribed" | "not_transcribed" | "overheard") => {
                let id = meta(msg, TRANSCRIPT).parse().map_err(|_| unreadable("pal.inbox", msg))?;
                return Ok(match kind {
                    "transcribed" => Input::Transcribed { id, text: Ok(text()) },
                    "overheard" => Input::Overheard { id, text: text() },
                    _ => Input::Transcribed { id, text: Err(text()) },
                });
            }
            kind if kind == TICK.1 => return Ok(Input::Tick),
            _ => {}
        }
        let sentence = || meta(msg, SENTENCE).parse().map_err(|_| unreadable("pal.inbox", msg));
        let before = meta(msg, AT_BEFORE).parse().unwrap_or(0);
        let at = || Instant::now().checked_sub(Duration::from_micros(age_us(msg.message_id).max(0) as u64 + before));
        Ok(Input::Spoken(match meta(msg, KIND) {
            "said" => Spoken::Said {
                turn: turn(),
                sentence: sentence()?,
                text: text(),
                at: at().unwrap_or_else(Instant::now),
            },
            "done" => Spoken::Done { turn: turn() },
            "failed" => Spoken::Failed { turn: turn(), error: text() },
            "prefilled" => Spoken::Prefilled,
            "first_piece" => Spoken::FirstPiece { turn: turn(), at: at().unwrap_or_else(Instant::now) },
            "audible" => Spoken::Audible {
                turn: turn(),
                sentence: sentence()?,
                at: msg.has_metadata(AT_BEFORE).then(|| at().unwrap_or_else(Instant::now)),
            },
            "unvoiced" => Spoken::Unvoiced { turn: turn(), sentence: sentence()?, error: text() },
            "audio_lost" => Spoken::AudioLost { error: text() },
            "ended" => Spoken::Ended { turn: turn(), sentence: sentence()? },
            _ => return Err(unreadable("pal.inbox", msg)),
        }))
    }
}

/// The ticks' `KIND`, as the ticker's static metadata.
pub const TICK: (&str, &str) = (KIND, "tick");

/// What the reply routes report back to the conversation, on `[pal.inbox]`.
#[derive(Debug)]
pub enum Spoken {
    /// A sentence was queued for speech at `at`.
    Said {
        turn: String,
        /// Numbered through all turns.
        sentence: u64,
        text: String,
        at: Instant,
    },
    /// Every sentence of the turn is queued; for a held turn, only after its release.
    Done {
        turn: String,
    },
    Failed {
        turn: String,
        error: String,
    },
    /// The model read the messages of a `prefill`.
    Prefilled,
    /// The first piece of a turn's reply reached the sentence split at `at`.
    FirstPiece {
        turn: String,
        at: Instant,
    },
    /// A sentence of the turn began to play, audible from `at` on; `None` if it can't be heard.
    Audible {
        turn: String,
        sentence: u64,
        at: Option<Instant>,
    },
    /// A sentence has played, or can't be spoken; none follows for one that was stopped.
    Ended {
        turn: String,
        sentence: u64,
    },
    /// The voice failed on a sentence, which still ends; the reply goes on.
    Unvoiced {
        turn: String,
        sentence: u64,
        error: String,
    },
    /// An audio module failed, or sound got lost: Pal no longer hears, or which sentences still play isn't known.
    AudioLost {
        error: String,
    },
}

impl Spoken {
    /// `at` travels as the message's age (its id holds when it was made) plus how long before that it was.
    pub fn to_message(&self) -> CanonicalMessage {
        let (kind, turn, text) = match self {
            Self::Said { turn, text, .. } => ("said", turn.as_str(), text.as_str()),
            Self::Done { turn } => ("done", turn.as_str(), ""),
            Self::Failed { turn, error } => ("failed", turn.as_str(), error.as_str()),
            Self::Prefilled => ("prefilled", "", ""),
            Self::FirstPiece { turn, .. } => ("first_piece", turn.as_str(), ""),
            Self::Audible { turn, .. } => ("audible", turn.as_str(), ""),
            Self::Ended { turn, .. } => ("ended", turn.as_str(), ""),
            Self::Unvoiced { turn, error, .. } => ("unvoiced", turn.as_str(), error.as_str()),
            Self::AudioLost { error } => ("audio_lost", "", error.as_str()),
        };
        let mut msg = CanonicalMessage::from(text).with_metadata_kv(KIND, kind).with_metadata_kv(TURN, turn);
        if let Self::Said { sentence, .. }
        | Self::Audible { sentence, .. }
        | Self::Ended { sentence, .. }
        | Self::Unvoiced { sentence, .. } = self
        {
            msg = msg.with_metadata_kv(SENTENCE, sentence.to_string());
        }
        match self {
            Self::Said { at, .. } | Self::FirstPiece { at, .. } | Self::Audible { at: Some(at), .. } => {
                msg.with_metadata_kv(AT_BEFORE, at.elapsed().as_micros().to_string())
            }
            _ => msg,
        }
    }
}

/// Sends a report to `[pal.inbox]`.
pub type Report = Arc<dyn Fn(Spoken) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_and_events_reach_the_inbox_as_inputs() {
        let said = Spoken::Said { turn: "turn-1".into(), sentence: 4, text: "Hallo.".into(), at: Instant::now() };
        let Ok(Input::Spoken(Spoken::Said { turn, sentence: 4, text, at })) = Input::from_message(&said.to_message())
        else {
            panic!("not a sentence")
        };
        assert_eq!((turn.as_str(), text.as_str()), ("turn-1", "Hallo."));
        assert!(at.elapsed() < Duration::from_millis(50));
        let earlier = Instant::now() - Duration::from_millis(15);
        let audible = Spoken::Audible { turn: "turn-1".into(), sentence: 4, at: Some(earlier) }.to_message();
        let Ok(Input::Spoken(Spoken::Audible { at: Some(at), .. })) = Input::from_message(&audible) else {
            panic!("audible")
        };
        assert!(at.duration_since(earlier) < Duration::from_millis(2), "{:?}", at.duration_since(earlier));
        let silent = Spoken::Audible { turn: "turn-1".into(), sentence: 5, at: None }.to_message();
        assert!(matches!(Input::from_message(&silent), Ok(Input::Spoken(Spoken::Audible { at: None, .. }))));
        assert!(from_pal(&silent) && !from_pal(&CanonicalMessage::from("").with_metadata_kv(KIND, "hello")));
        let failed = Spoken::Failed { turn: "turn-2".into(), error: "no server".into() }.to_message();
        assert!(
            matches!(Input::from_message(&failed), Ok(Input::Spoken(Spoken::Failed { error, .. })) if error == "no server")
        );
        let unvoiced = Spoken::Unvoiced { turn: "turn-2".into(), sentence: 6, error: "no voice".into() }.to_message();
        assert!(matches!(Input::from_message(&unvoiced),
            Ok(Input::Spoken(Spoken::Unvoiced { turn, sentence: 6, error })) if turn == "turn-2" && error == "no voice"));
        assert!(matches!(Input::from_message(&Input::overheard(3, "Prost!")),
            Ok(Input::Overheard { id: 3, text }) if text == "Prost!"));
        assert!(matches!(Input::from_message(&Input::quiet(&["Prost!".into()], "Sag was.")),
            Ok(Input::Quiet { talk, prompt }) if talk == ["Prost!"] && prompt == "Sag was."));
        assert!(matches!(Input::from_message(&Event::Lost.to_message()), Ok(Input::Event(Event::Lost))));
        let tick = CanonicalMessage::from("").with_metadata_kv(TICK.0, TICK.1);
        assert!(matches!(Input::from_message(&tick), Ok(Input::Tick)));
    }

    #[test]
    fn unknown_kinds_are_errors_with_a_name() {
        let unknown = |payload: &str| CanonicalMessage::from(payload).with_metadata_kv(KIND, "replyy");
        let error = Input::from_message(&unknown("")).err();
        assert!(error.expect("no default").to_string().contains("'replyy'"));
        let bare = CanonicalMessage::from("[]");
        assert!(Input::from_message(&bare).is_err(), "not a tick");
        assert!(Token::from_message(&bare).is_err(), "not a token");
        let event = CanonicalMessage::from("").with_metadata_kv(EVENT, "cough");
        assert!(Input::from_message(&event).is_err_and(|e| e.to_string().contains("'cough'")));
        let empty = CanonicalMessage::from("").with_metadata_kv(EVENT, "segment");
        assert!(Input::from_message(&empty).is_err(), "a segment without its data");
    }

    #[test]
    fn a_damaged_token_is_no_token() {
        let last = || Token::last("t1", 3, End::Complete, "").to_message();
        assert!(Token::from_message(&last()).is_ok());
        for (key, value) in [(CORRELATION_ID, ""), (STREAM_INDEX, "x"), (STREAM_END, "maybe"), (STREAM_STATUS, "fine")]
        {
            assert!(Token::from_message(&last().with_metadata_kv(key, value)).is_err(), "{key} = '{value}'");
        }
    }

    #[test]
    fn a_new_message_is_younger_than_a_millisecond_and_ages() {
        let id = CanonicalMessage::from("x").message_id;
        assert!((-100..1000).contains(&age_us(id)), "{}", age_us(id));
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!((4000..100_000).contains(&age_us(id)), "{}", age_us(id));
    }

    #[test]
    fn messages_survive_the_wire() {
        let token = Token::from_message(&Token::last("t1", 3, End::Failed, "boom").to_message()).unwrap();
        assert_eq!(
            (token.turn.as_str(), token.index, token.text.as_str(), token.end),
            ("t1", 3, "boom", Some(End::Failed))
        );
    }
}
