//! What several parts share of the messages. The type of each topic is with its reader: the conversation's
//! `Input` in `conversation/input.rs`, each module's `In` in its `mod.rs`.
//!
//! A turn's data (requests, tokens) carries the turn in `correlation_id`. mq-bridge's `CancelHandle`
//! cancels by that key, so a cancelled turn's waiting data is skipped in every route. Control messages to the
//! speaker (`Hold`, `Release`, `Discard`, `Stop`, `Pause`, `Resume`) carry the turn under `turn` instead: a cancel
//! never drops them.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mq_bridge::{CanonicalMessage, StreamEnd, StreamToken};

use super::Key;
use crate::Error;

/// mq-bridge's key for the id a message belongs to; here always the turn.
pub const CORRELATION_ID: &str = "correlation_id";
/// The turn of a control message, which a cancel must not skip.
pub(crate) const TURN: &str = "turn";
pub(crate) const KIND: &str = "kind";
/// A message that isn't what its topic carries: an error, never a default.
pub(crate) fn unreadable(topic: &str, msg: &CanonicalMessage) -> Error {
    let kind = msg.get_metadata(KIND).unwrap_or("unknown");
    Error::Routes(format!("{topic}: unreadable message of kind '{kind}'"))
}

/// The turn of a message; empty if it has none, such as a prefill (a read-ahead has an id of its own).
pub(crate) fn turn_of(msg: &CanonicalMessage) -> String {
    msg.get_metadata(CORRELATION_ID).or(msg.get_metadata(TURN)).unwrap_or_default().to_string()
}

/// Turns are numbered from 1; the greeting is 0.
pub fn turn_id(number: u64) -> String {
    format!("turn-{number}")
}

pub(crate) fn turn_number(id: &str) -> Option<u64> {
    id.strip_prefix("turn-")?.parse().ok()
}

/// Logs a message as it reaches `route`, with its age: the time since its id was made.
pub fn trace_received(route: &str, msg: &CanonicalMessage) {
    if !tracing::enabled!(tracing::Level::TRACE) {
        return;
    }
    tracing::trace!(
        route,
        turn = turn_of(msg),
        kind = msg.get_metadata(KIND),
        age_us = age_us(msg.message_id),
        id = %mq_bridge::canonical_message::format_message_id(msg.message_id),
        "received"
    );
}

/// Microseconds since `id` was made. mq-bridge's ids are UUID v7: 48 bits of Unix milliseconds, the version, then
/// the millisecond's fraction in sixteenths.
pub(crate) fn age_us(id: u128) -> i64 {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum End {
    Complete,
    Cancelled,
    /// The token's text is the error.
    Failed,
}

/// A piece of a reply, the same for the local model, a server and canned replies.
/// The last token of a reply has `end` set and no text unless it failed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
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
}

impl From<StreamToken> for Token {
    fn from(token: StreamToken) -> Self {
        let end = token.end().map(|end| match end {
            StreamEnd::Complete => End::Complete,
            StreamEnd::Cancelled => End::Cancelled,
            _ => End::Failed,
        });
        Self { turn: token.correlation_id().into(), index: token.index(), text: token.text().into_owned(), end }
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

    pub(crate) fn key(&self) -> Key {
        self.id().map_or(Key::None, |id| Key::Cancellable(id.into()))
    }
}

/// What a ticker sends: `Input::Tick` as JSON.
pub(crate) const TICK: &str = r#""Tick""#;

pub(crate) fn is_tick(msg: &CanonicalMessage) -> bool {
    msg.payload == TICK.as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_message_is_younger_than_a_millisecond_and_ages() {
        let id = CanonicalMessage::from("x").message_id;
        assert!((-100..1000).contains(&age_us(id)), "{}", age_us(id));
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!((4000..100_000).contains(&age_us(id)), "{}", age_us(id));
    }

    #[test]
    fn a_servers_tokens_say_how_the_reply_ended() {
        for (theirs, ours) in [
            (StreamEnd::Complete, End::Complete),
            (StreamEnd::Cancelled, End::Cancelled),
            (StreamEnd::Failed, End::Failed),
        ] {
            assert_eq!(Token::from(StreamToken::last("t1", 3, theirs, "boom")), Token::last("t1", 3, ours, "boom"));
        }
        assert_eq!(Token::from(StreamToken::piece("t1", 2, "Na?")), Token::piece("t1", 2, "Na?"));
    }
}
