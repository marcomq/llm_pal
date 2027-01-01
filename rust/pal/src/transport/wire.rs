//! How an input travels: serde makes the message from the type, so there is no second list of names to keep in step.

use mq_bridge::CanonicalMessage;
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::messages::{CORRELATION_ID, KIND, TURN, unreadable};
use crate::Result;

/// The JSON of an input whose payload is its sound.
const HEAD: &str = "head";

/// Whose message it is.
pub enum Key {
    /// The work of this turn or request: a cancel skips it.
    Cancellable(String),
    /// About this turn, but no cancel skips it.
    Kept(String),
    None,
}

/// An input of a part as a message of its topic: JSON, or raw samples with the JSON beside them.
pub trait Wire: Serialize + DeserializeOwned {
    const TOPIC: &'static str;

    fn key(&self) -> Key {
        Key::None
    }

    /// Sound is left out of the JSON (`#[serde(skip)]`): as raw samples it is smaller and faster.
    fn sound(&self) -> Option<&[f32]> {
        None
    }

    fn set_sound(&mut self, _pcm: Vec<f32>) {}

    fn to_message(&self) -> CanonicalMessage {
        let json = serde_json::to_string(self).expect("an input serializes");
        // The variant's name, for the log: never what was said.
        let kind = json.split('"').nth(1).unwrap_or_default().to_string();
        let msg = match self.sound() {
            Some(pcm) => CanonicalMessage::from(pcm.iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>())
                .with_metadata_kv(HEAD, json),
            None => CanonicalMessage::from(json),
        };
        let msg = msg.with_metadata_kv(KIND, kind);
        match self.key() {
            Key::Cancellable(id) => msg.with_metadata_kv(CORRELATION_ID, id),
            Key::Kept(turn) => msg.with_metadata_kv(TURN, turn),
            Key::None => msg,
        }
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        let unreadable = |_| unreadable(Self::TOPIC, msg);
        let Some(head) = msg.get_metadata(HEAD) else {
            return serde_json::from_slice(&msg.payload).map_err(unreadable);
        };
        let mut input: Self = serde_json::from_str(head).map_err(unreadable)?;
        input.set_sound(msg.payload.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect());
        Ok(input)
    }
}
