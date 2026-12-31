//! The input as a message: a typed line, as the conversation takes it without this module.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{KIND, meta, unreadable};
use crate::transport::{Input, TYPED, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let Self::Line { text } = self;
        Input::typed(text)
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        match meta(msg, KIND) {
            "typed" => Ok(Self::Line { text: msg.get_payload_str().into_owned() }),
            _ => Err(unreadable(TYPED, msg)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_survives_the_wire_and_unknown_kinds_are_errors() {
        let input = In::Line { text: "  guten   Tag ".into() };
        assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        assert!(In::from_message(&input.to_message().with_metadata_kv(KIND, "tyepd")).is_err());
    }
}
