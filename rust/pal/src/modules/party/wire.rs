//! The input as a message.

use super::In;
use crate::transport::{PARTY, Wire};

impl Wire for In {
    const TOPIC: &'static str = PARTY;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire() {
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
    }
}
