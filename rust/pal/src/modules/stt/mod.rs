//! Speech to text, one stretch of speech at a time.

mod parakeet;
mod scripted;
mod wire;

pub use parakeet::{PARAKEET_ROUTE, Parakeet};
pub use scripted::Scripted;

use super::Module;

/// Any implementation, as the app chose it.
pub type Stt = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// 16 kHz mono speech, whole: pieces cut at short pauses are understood worse.
    Transcribe {
        id: u64,
        #[serde(skip)]
        pcm: Vec<f32>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// The answer to the request of this id; empty if nothing was understood.
    Transcribed { id: u64, text: String },
}
