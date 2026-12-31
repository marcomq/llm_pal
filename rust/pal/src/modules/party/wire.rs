//! The input as a message.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{from_json, json_message};
use crate::transport::{PARTY, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        json_message(if let Self::Heard { .. } = self { "heard" } else { "state" }, self)
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        from_json(PARTY, msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire_and_unknown_ones_are_errors() {
        for input in [
            In::Heard { id: 3, text: "Kitt?".into() },
            In::SpeechStarted { ms_ago: 40 },
            In::Hearing { active: true },
            In::Voice { active: false },
            In::Overheard { text: "Das Essen ist gut.".into() },
            In::Answered,
            In::Replied { question: true, voice_active: false },
        ] {
            assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        }
        assert!(In::from_message(&CanonicalMessage::from("\"Answerd\"")).is_err());
    }
}
