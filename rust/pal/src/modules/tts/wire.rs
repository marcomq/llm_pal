//! The input as a message. A token carries its turn in `correlation_id`, by which a cancel skips it; a control message
//! carries it under `turn`, so no cancel does.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{KIND, TURN, meta, unreadable};
use crate::transport::{SPEECH, Token, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let (kind, turn) = match self {
            Self::Token(token) => return token.to_message(),
            Self::Hold { turn } => ("hold", turn),
            Self::Release { turn } => ("release", turn),
            Self::Discard { turn } => ("discard", turn),
            Self::Stop { turn } => ("stop", turn),
        };
        CanonicalMessage::from("").with_metadata_kv(KIND, kind).with_metadata_kv(TURN, turn)
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        let turn = meta(msg, TURN).to_string();
        match meta(msg, KIND) {
            // As a server's `stream_to` sends them.
            "" if Token::is_token(msg) => Token::from_message(msg).map(Self::Token),
            "hold" => Ok(Self::Hold { turn }),
            "release" => Ok(Self::Release { turn }),
            "discard" => Ok(Self::Discard { turn }),
            "stop" => Ok(Self::Stop { turn }),
            _ => Err(unreadable(SPEECH, msg)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::CORRELATION_ID;

    #[test]
    fn inputs_survive_the_wire_and_unknown_ones_are_errors() {
        let turn = || "turn-2".to_string();
        let controls = [
            In::Hold { turn: turn() },
            In::Release { turn: turn() },
            In::Discard { turn: turn() },
            In::Stop { turn: turn() },
        ];
        for input in controls {
            assert!(!input.to_message().has_metadata(CORRELATION_ID), "a cancel skips tokens only");
            assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        }
        let token = In::Token(Token::piece("turn-2", 0, "Hallo."));
        assert!(token.to_message().has_metadata(CORRELATION_ID));
        assert_eq!(In::from_message(&token.to_message()).unwrap(), token);
        assert!(In::from_message(&CanonicalMessage::from("")).is_err());
        let unknown = In::from_message(&CanonicalMessage::from("").with_metadata_kv(KIND, "stopp"));
        assert!(unknown.is_err_and(|e| e.to_string().contains("'stopp'")));
    }
}
