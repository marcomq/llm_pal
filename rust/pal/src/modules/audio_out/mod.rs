//! Plays Pal's voice and reports what is really heard. The sound of a sentence arrives in pieces, sentence by
//! sentence.

mod capture;
mod speaker;
#[cfg(test)]
mod tests;
mod wire;

use std::time::Instant;

pub use capture::Capture;
pub use speaker::Speaker;

use super::Module;

/// Any implementation, as the app chose it.
pub type AudioOut = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    Play(Play),
    /// Holds the voice where it is, until `Resume` or `Stop`.
    Pause,
    Resume,
    /// Drops all sound of this turn and those before it, also what arrives later, and ends a pause. A stop that
    /// drops something comes before the next turn's sound; one that comes again spares it.
    Stop {
        turn: u64,
    },
}

/// A piece of a sentence, mono at `rate`. The last one has `end` set and may be empty.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Play {
    pub turn: u64,
    pub sentence: u64,
    #[serde(skip)]
    pub pcm: Vec<f32>,
    pub rate: u32,
    pub end: bool,
}

/// Each sentence starts and ends once, in order; one that was stopped may do neither.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// `audible_at` is when its first sound left for the loudspeaker, `None` if nobody could hear it.
    SentenceStarted {
        turn: u64,
        sentence: u64,
        audible_at: Option<Instant>,
    },
    SentenceEnded {
        turn: u64,
        sentence: u64,
    },
}

/// Which turns were stopped: sound still on its way must not play.
#[derive(Default)]
struct Stopped(Option<u64>);

impl Stopped {
    fn stop(&mut self, turn: u64) {
        self.0 = self.0.max(Some(turn));
    }

    fn has(&self, turn: u64) -> bool {
        self.0.is_some_and(|stopped| turn <= stopped)
    }
}
