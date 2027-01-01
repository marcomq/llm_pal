//! A reply's text to sound, sentence by sentence.
//!
//! ```text
//! speech.rs   tokens → sentences (sentences.rs), held until released; digits → words (numbers.rs)
//! voice.rs    a thread: Fish Audio (optional, fish.rs) or Pocket TTS → leveler.rs → sound in pieces;
//!             or no sound at all, for replies that are only read
//! ```

pub mod fish;
pub mod leveler;
pub mod numbers;
pub mod sentences;
mod speech;
#[cfg(test)]
mod tests;
mod voice;
pub mod voice_file;
mod wire;

use std::time::Instant;

pub use speech::{Speech, Split};
pub use voice::{Voice, use_local_files};

use super::Module;
use crate::transport::Token;

/// Any implementation, as the app chose it.
pub type Tts = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// A piece of a reply; a cancel of its turn drops those that wait.
    Token(Token),
    /// Keep this turn's sentences until `Release` or `Discard`.
    Hold { turn: String },
    /// Speak the held sentences, and the rest as they come.
    Release { turn: String },
    /// Drop the held sentences.
    Discard { turn: String },
    /// Say nothing more of what came so far.
    Stop { turn: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// The first piece of the turn's reply arrived.
    Begun {
        turn: String,
        at: Instant,
    },
    /// A sentence is queued for the voice; its `Sound` comes after it. Numbered through all turns.
    Said {
        turn: String,
        sentence: u64,
        text: String,
        at: Instant,
    },
    /// A piece of a sentence, mono at `rate`. The last one has `end` set and may be empty.
    Sound {
        turn: u64,
        sentence: u64,
        pcm: Vec<f32>,
        rate: u32,
        end: bool,
    },
    /// Every sentence of the turn is queued; for a held turn, only after its release.
    Done {
        turn: String,
    },
    Failed {
        turn: String,
        error: String,
    },
    /// The voice failed on the sentence; its `Sound` ends with what was made before.
    Unvoiced {
        turn: u64,
        sentence: u64,
        error: String,
    },
    /// The sentence can't be spoken: no `Sound` comes.
    Unspoken {
        turn: String,
        sentence: u64,
    },
}
