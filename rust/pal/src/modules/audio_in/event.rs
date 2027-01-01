//! What `audio_in` reports.

use serde::{Deserialize, Serialize};

/// Prosody of one segment. Contours have one value per 10 ms frame.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Features {
    pub duration_s: f32,
    pub f0_median_hz: Option<f32>,
    /// 5th percentile of the voiced f0, robust against octave errors.
    pub f0_min_hz: Option<f32>,
    /// 95th percentile of the voiced f0.
    pub f0_max_hz: Option<f32>,
    /// Pitch movement over the last ~500 ms of voicing; rising (> 0) hints at a question.
    pub f0_slope_st_per_s: Option<f32>,
    pub voiced_ratio: f32,
    pub rms_mean_db: f32,
    pub rms_max_db: f32,
    /// Energy peaks per second, an estimate of syllables per second.
    pub syllable_rate: f32,
    pub pitch_contour_hz: Vec<Option<f32>>,
    pub rms_contour_db: Vec<f32>,
}

/// A stretch of speech at 16 kHz mono. Times count from the start of the stream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub id: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    /// Cut at the maximum length rather than ended by silence.
    pub forced_split: bool,
    /// Pal's voice was active (`SetVoiceActive`) while this segment was open, so it may hold that audio.
    pub during_output: bool,
    /// Ended at a pause because Smart Turn heard a finished turn, not after `end_silence_ms`.
    pub turn_complete: bool,
    /// Silence that followed `pcm` until the segment ended.
    pub silence_ms: u64,
    pub features: Features,
    /// In a message, the payload instead.
    #[serde(skip)]
    pub pcm: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    SpeechStart {
        at_ms: u64,
    },
    /// Speech started while Pal's voice was active.
    BargeIn {
        at_ms: u64,
    },
    Segment(Segment),
    /// The user paused (`SegmenterConfig::pause_ms`): the segment so far, with the id the final one will have.
    /// Lets work start early; `Resume` means the user went on and the final `Segment` will differ.
    Pause(Segment),
    Resume,
    /// Whether speech is heard right now, on every change; also ends without a segment, for noise or an echo.
    Hearing(bool),
    /// The microphone is open.
    Opened {
        device: String,
    },
    /// It delivers sound, not just the digital silence some devices (e.g. Bluetooth headsets switching profile) send
    /// for seconds after the start.
    Live,
    /// The microphone stopped; no events follow.
    Lost,
}
