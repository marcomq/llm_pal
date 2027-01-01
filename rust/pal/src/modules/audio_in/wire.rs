//! The input as a message.

use super::In;
use crate::transport::{AUDIO_IN, Wire};

impl Wire for In {
    const TOPIC: &'static str = AUDIO_IN;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire() {
        for active in [true, false] {
            let input = In::SetVoiceActive { active };
            assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        }
    }
}
