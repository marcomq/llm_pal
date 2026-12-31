//! What `audio_in` reports, and its form as an mq-bridge message.

use mq_bridge::CanonicalMessage;
use serde::{Deserialize, Serialize};

use crate::transport::messages::{pcm_message, pcm_of};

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

#[derive(Debug, Clone)]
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

pub(crate) const EVENT: &str = "mic.event";
const AT_MS: &str = "mic.at_ms";
const SEGMENT: &str = "mic.segment";
const DEVICE: &str = "mic.device";

impl Event {
    /// A segment's PCM is the payload.
    pub fn to_message(&self) -> CanonicalMessage {
        let (kind, at, seg) = match self {
            Event::SpeechStart { at_ms } => ("speech_start", Some(at_ms), None),
            Event::BargeIn { at_ms } => ("barge_in", Some(at_ms), None),
            Event::Pause(seg) => ("pause", None, Some(seg)),
            Event::Segment(seg) => ("segment", None, Some(seg)),
            Event::Resume => ("resume", None, None),
            Event::Hearing(true) => ("hearing", None, None),
            Event::Hearing(false) => ("not_hearing", None, None),
            Event::Opened { .. } => ("opened", None, None),
            Event::Live => ("live", None, None),
            Event::Lost => ("lost", None, None),
        };
        let mut msg = match seg {
            Some(seg) => pcm_message(&seg.pcm)
                .with_metadata_kv(SEGMENT, serde_json::to_string(seg).expect("a segment serializes")),
            None => CanonicalMessage::from(""),
        };
        msg.set_metadata(EVENT, kind);
        if let Event::Opened { device } = self {
            msg.set_metadata(DEVICE, device);
        }
        if let Some(at) = at {
            msg.set_metadata(AT_MS, at.to_string());
        }
        msg
    }

    pub fn from_message(msg: &CanonicalMessage) -> Option<Self> {
        let get = |key: &str| msg.get_metadata(key);
        let at_ms = || get(AT_MS)?.parse().ok();
        let segment = || {
            let mut seg: Segment = serde_json::from_str(get(SEGMENT)?).ok()?;
            seg.pcm = pcm_of(msg);
            Some(seg)
        };
        Some(match get(EVENT)? {
            "speech_start" => Event::SpeechStart { at_ms: at_ms()? },
            "barge_in" => Event::BargeIn { at_ms: at_ms()? },
            "pause" => Event::Pause(segment()?),
            "segment" => Event::Segment(segment()?),
            "resume" => Event::Resume,
            "hearing" => Event::Hearing(true),
            "not_hearing" => Event::Hearing(false),
            "opened" => Event::Opened { device: get(DEVICE)?.to_string() },
            "live" => Event::Live,
            "lost" => Event::Lost,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_survive_a_message() {
        let seg = Segment {
            id: 3,
            start_ms: 100,
            end_ms: 200,
            forced_split: false,
            during_output: true,
            turn_complete: true,
            silence_ms: 40,
            features: Features {
                f0_median_hz: Some(120.0),
                pitch_contour_hz: vec![None, Some(1.5)],
                ..Default::default()
            },
            pcm: vec![0.25, -1.0, 0.0],
        };
        let back = Event::from_message(&Event::Segment(seg.clone()).to_message());
        let Some(Event::Segment(back)) = back else { panic!("{back:?}") };
        assert_eq!((back.id, back.silence_ms, back.during_output, back.pcm), (3, 40, true, seg.pcm));
        assert_eq!(back.features.pitch_contour_hz, seg.features.pitch_contour_hz);
        let start = Event::from_message(&Event::BargeIn { at_ms: 7 }.to_message());
        assert!(matches!(start, Some(Event::BargeIn { at_ms: 7 })));
        let opened = Event::from_message(&Event::Opened { device: "Mikrofon".into() }.to_message());
        assert!(matches!(opened, Some(Event::Opened { device }) if device == "Mikrofon"));
        for hearing in [true, false] {
            let read = Event::from_message(&Event::Hearing(hearing).to_message());
            assert!(matches!(read, Some(Event::Hearing(h)) if h == hearing));
        }
    }
}
