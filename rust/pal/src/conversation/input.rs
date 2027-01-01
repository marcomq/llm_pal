//! What the conversation reads, as messages of `[pal.inbox]`: the only way anything reaches it.

use std::sync::Arc;
use std::time::Instant;

use mq_bridge::CanonicalMessage;
use serde::{Deserialize, Serialize};

use crate::modules::audio_in::event::Event;
use crate::transport::messages::KIND;
use crate::transport::{INBOX, Wire};

/// `[pal.inbox]`: everything the conversation reacts to, in arrival order.
#[derive(Debug, Serialize, Deserialize)]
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

impl Wire for Input {
    const TOPIC: &'static str = INBOX;

    fn sound(&self) -> Option<&[f32]> {
        if let Self::Event(Event::Pause(seg) | Event::Segment(seg)) = self { Some(&seg.pcm) } else { None }
    }

    fn set_sound(&mut self, pcm: Vec<f32>) {
        if let Self::Event(Event::Pause(seg) | Event::Segment(seg)) = self {
            seg.pcm = pcm;
        }
    }
}

/// Sent by one of Pal's parts. If it can't be read, the conversation would wait for what it said.
pub fn from_pal(msg: &CanonicalMessage) -> bool {
    msg.has_metadata(KIND)
}

/// What the reply routes report back to the conversation, on `[pal.inbox]`.
#[derive(Debug, Serialize, Deserialize)]
pub enum Spoken {
    /// A sentence was queued for speech at `at`.
    Said {
        turn: String,
        /// Numbered through all turns.
        sentence: u64,
        text: String,
        #[serde(with = "moment")]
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
        #[serde(with = "moment")]
        at: Instant,
    },
    /// A sentence of the turn began to play, audible from `at` on; `None` if it can't be heard.
    Audible {
        turn: String,
        sentence: u64,
        #[serde(with = "moment::option")]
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

/// An `Instant` means nothing outside its process, so it travels as the time of day in µs.
mod moment {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    fn now_us() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
    }

    pub fn serialize<S: Serializer>(at: &Instant, to: S) -> Result<S::Ok, S::Error> {
        (now_us() - at.elapsed().as_micros() as u64).serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Instant, D::Error> {
        let ago = Duration::from_micros(now_us().saturating_sub(u64::deserialize(from)?));
        Ok(Instant::now().checked_sub(ago).unwrap_or_else(Instant::now))
    }

    pub mod option {
        use super::*;

        #[derive(Serialize, Deserialize)]
        struct Moment(#[serde(with = "super")] Instant);

        pub fn serialize<S: Serializer>(at: &Option<Instant>, to: S) -> Result<S::Ok, S::Error> {
            at.map(Moment).serialize(to)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Instant>, D::Error> {
            Ok(Option::deserialize(from)?.map(|Moment(at)| at))
        }
    }
}

/// Sends a report to `[pal.inbox]`.
pub type Report = Arc<dyn Fn(Spoken) + Send + Sync>;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::modules::audio_in::event::{Features, Segment};
    use crate::transport::messages::{TICK, is_tick};

    fn sent(input: Input) -> Input {
        Input::from_message(&input.to_message()).unwrap()
    }

    #[test]
    fn inputs_survive_the_wire() {
        let features =
            Features { f0_median_hz: Some(120.0), pitch_contour_hz: vec![None, Some(1.5)], ..Default::default() };
        let segment = Segment {
            id: 3,
            start_ms: 100,
            end_ms: 200,
            forced_split: false,
            during_output: true,
            turn_complete: true,
            silence_ms: 40,
            features,
            pcm: vec![0.25, -1.0, 0.0],
        };
        let turn = || "turn-1".to_string();
        for input in [
            Input::Tick,
            Input::Typed("Hallo \"Kitt\"".into()),
            Input::Event(Event::Segment(segment.clone())),
            Input::Event(Event::Pause(segment)),
            Input::Event(Event::BargeIn { at_ms: 7 }),
            Input::Event(Event::Opened { device: "Mikrofon".into() }),
            Input::Event(Event::Hearing(false)),
            Input::Transcribed { id: 3, text: Ok("Hallo.".into()) },
            Input::Transcribed { id: 3, text: Err("gone".into()) },
            Input::Overheard { id: 3, text: "Prost!".into() },
            Input::Quiet { talk: vec!["Prost!".into()], prompt: "Sag was.".into() },
            Input::Spoken(Spoken::Prefilled),
            Input::Spoken(Spoken::Audible { turn: turn(), sentence: 5, at: None }),
            Input::Spoken(Spoken::Unvoiced { turn: turn(), sentence: 6, error: "no voice".into() }),
        ] {
            let before = format!("{input:?}");
            assert_eq!(format!("{:?}", sent(input)), before);
        }
    }

    #[test]
    fn a_moment_stays_the_same_moment() {
        let earlier = Instant::now() - Duration::from_millis(15);
        let said = Spoken::Said { turn: "turn-1".into(), sentence: 4, text: "Hallo.".into(), at: earlier };
        let audible = Spoken::Audible { turn: "turn-1".into(), sentence: 4, at: Some(earlier) };
        for spoken in [said, audible] {
            let Input::Spoken(Spoken::Said { at, .. } | Spoken::Audible { at: Some(at), .. }) =
                sent(Input::Spoken(spoken))
            else {
                panic!("another input")
            };
            let off = at.max(earlier) - at.min(earlier);
            assert!(off < Duration::from_millis(2), "{off:?}");
        }
    }

    #[test]
    fn a_tick_is_what_the_ticker_sends_and_anything_unknown_is_an_error() {
        let tick = CanonicalMessage::from(TICK);
        assert!(is_tick(&tick) && matches!(Input::from_message(&tick), Ok(Input::Tick)));
        let foreign = CanonicalMessage::from(r#"{"Spokne":{}}"#);
        assert!(Input::from_message(&foreign).is_err() && !from_pal(&foreign));
        let damaged = foreign.with_metadata_kv(KIND, "Spokne");
        assert!(Input::from_message(&damaged).is_err_and(|e| e.to_string().contains("'Spokne'")) && from_pal(&damaged));
        let empty = CanonicalMessage::from(r#"{"Event":{"Segment":{}}}"#);
        assert!(Input::from_message(&empty).is_err(), "a segment without its data");
    }
}
