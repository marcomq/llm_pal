//! Hears the user and reports speech: when it starts, pauses, goes on and ends, each stretch with its sound and prosody.
//!
//! ```text
//! microphone, wav   where the sound comes from; one step per tick
//!    │
//!    ▼              pipeline.rs, the same for both
//! resample → echo (barge-in only) → vad → segmenter ─┬─ speech starts  → SpeechStart, BargeIn while Pal speaks
//!                                                    ├─ short pause    → turn (Smart Turn) → Pause(Segment)
//!                                                    └─ speech ended   → Segment(Segment), with prosody.rs
//! ```

pub mod echo;
pub mod event;
mod microphone;
mod none;
mod pipeline;
pub mod prosody;
pub mod resample;
pub mod segmenter;
#[cfg(test)]
mod tests;
pub mod turn;
pub mod vad;
mod wav;
mod wire;

use std::path::PathBuf;

pub use event::{Event as Out, Features, Segment};
pub use microphone::Microphone;
pub use none::Nothing;
pub use wav::{Wav, process_samples};

use super::Module;

/// Any implementation, as the app chose it.
pub type AudioIn = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// Pal's voice started or stopped: speech meanwhile may interrupt it, or be its echo.
    SetVoiceActive { active: bool },
}

pub struct Config {
    pub vad_model: PathBuf,
    /// Smart Turn model: at a pause, a finished turn ends the segment at once instead of after `end_silence_ms`.
    pub turn_model: Option<PathBuf>,
    /// When the output stops, speech that began during it is dropped: without barge-in it is Pal's own echo, and
    /// the user's next words would otherwise join it.
    pub drop_echo: bool,
}
