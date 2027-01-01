//! The input as a message. A cancel skips tokens, but no control message.

use super::In;
use crate::transport::{Key, SPEECH, Wire};

impl Wire for In {
    const TOPIC: &'static str = SPEECH;

    fn key(&self) -> Key {
        match self {
            Self::Token(token) => Key::Cancellable(token.turn.clone()),
            Self::Hold { turn } | Self::Release { turn } | Self::Discard { turn } | Self::Stop { turn } => {
                Key::Kept(turn.clone())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Token;
    use crate::transport::messages::turn_of;

    #[test]
    fn inputs_survive_the_wire_and_a_cancel_skips_tokens_only() {
        let turn = || "turn-2".to_string();
        for (input, id) in [
            (In::Token(Token::piece("turn-2", 0, "Hallo.")), Some("turn-2")),
            (In::Hold { turn: turn() }, None),
            (In::Release { turn: turn() }, None),
            (In::Discard { turn: turn() }, None),
            (In::Stop { turn: turn() }, None),
        ] {
            let msg = input.to_message();
            assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (input, id));
            assert_eq!(turn_of(&msg), "turn-2");
        }
    }
}
