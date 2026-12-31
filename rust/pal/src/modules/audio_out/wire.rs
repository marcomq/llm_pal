//! The inputs as messages. The sound travels as raw samples, the rest as metadata. A message has no correlation id,
//! as a cancelled turn may still have sentences to play: only `Stop` drops them.

use mq_bridge::CanonicalMessage;

use super::{In, Play};
use crate::Result;
use crate::transport::messages::{KIND, TURN, meta, turn_id, turn_number, unreadable};
use crate::transport::{AUDIO_OUT, Wire};

const SENTENCE: &str = "sentence";
const RATE: &str = "rate";
const END: &str = "end";

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let kind = |kind| CanonicalMessage::from("").with_metadata_kv(KIND, kind);
        match self {
            Self::Play(Play { turn, sentence, pcm, rate, end }) => {
                let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                CanonicalMessage::from(bytes)
                    .with_metadata_kv(KIND, "play")
                    .with_metadata_kv(TURN, turn_id(*turn))
                    .with_metadata_kv(SENTENCE, sentence.to_string())
                    .with_metadata_kv(RATE, rate.to_string())
                    .with_metadata_kv(END, end.to_string())
            }
            Self::Pause => kind("pause"),
            Self::Resume => kind("resume"),
            Self::Stop { turn } => kind("stop").with_metadata_kv(TURN, turn_id(*turn)),
        }
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        let turn = || turn_number(meta(msg, TURN));
        let play = || {
            let (samples, rest) = msg.payload.as_chunks::<4>();
            rest.is_empty().then_some(())?;
            Some(Play {
                turn: turn()?,
                sentence: meta(msg, SENTENCE).parse().ok()?,
                pcm: samples.iter().map(|b| f32::from_le_bytes(*b)).collect(),
                rate: meta(msg, RATE).parse().ok().filter(|rate| *rate > 0)?,
                end: meta(msg, END).parse().ok()?,
            })
        };
        let input = match meta(msg, KIND) {
            "play" => play().map(Self::Play),
            "pause" => Some(Self::Pause),
            "resume" => Some(Self::Resume),
            "stop" => turn().map(|turn| Self::Stop { turn }),
            _ => None,
        };
        input.ok_or_else(|| unreadable(AUDIO_OUT, msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire_and_damaged_ones_are_errors() {
        let play = In::Play(Play { turn: 3, sentence: 7, pcm: vec![0.5, -1.0], rate: 24_000, end: true });
        for input in [play.clone(), In::Pause, In::Resume, In::Stop { turn: 3 }] {
            assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        }
        for (key, value) in [(KIND, "plya"), (TURN, "three"), (SENTENCE, ""), (RATE, "0"), (END, "maybe")] {
            assert!(In::from_message(&play.to_message().with_metadata_kv(key, value)).is_err(), "{key} = '{value}'");
        }
    }
}
