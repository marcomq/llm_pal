//! The input as a message; the outputs have theirs in `event.rs`.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{KIND, meta, unreadable};
use crate::transport::{AUDIO_IN, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let Self::SetVoiceActive { active } = self;
        CanonicalMessage::from("").with_metadata_kv(KIND, if *active { "voice_active" } else { "voice_silent" })
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        match meta(msg, KIND) {
            "voice_active" => Ok(Self::SetVoiceActive { active: true }),
            "voice_silent" => Ok(Self::SetVoiceActive { active: false }),
            _ => Err(unreadable(AUDIO_IN, msg)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire_and_unknown_ones_are_errors() {
        for active in [true, false] {
            let input = In::SetVoiceActive { active };
            assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        }
        assert!(In::from_message(&CanonicalMessage::from("").with_metadata_kv(KIND, "voice")).is_err());
    }
}
