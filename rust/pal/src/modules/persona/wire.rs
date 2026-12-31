//! The input as a message.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{from_json, json_message};
use crate::transport::{CORRELATION_ID, PERSONA, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let (kind, id) = match self {
            Self::Request { request, .. } => ("request", request.id()),
            Self::Greet { turn } => ("greet", Some(turn.as_str())),
        };
        let msg = json_message(kind, self);
        if let Some(id) = id { msg.with_metadata_kv(CORRELATION_ID, id) } else { msg }
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        from_json(PERSONA, msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Request;

    #[test]
    fn inputs_survive_the_wire_and_carry_their_turn() {
        let request = Request::Reply { turn: "turn-1".into(), said: vec!["Hallo".into()], line: "Hallo".into() };
        let request = In::Request { request, history: vec![("Hi".into(), "Na?".into())] };
        for (input, turn) in [(request, "turn-1"), (In::Greet { turn: "turn-0".into() }, "turn-0")] {
            let msg = input.to_message();
            assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (input, Some(turn)));
        }
        assert!(In::from_message(&CanonicalMessage::from("{}")).is_err());
    }
}
