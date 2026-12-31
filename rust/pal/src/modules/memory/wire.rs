//! The input as a message. A request can be cancelled; what is to be remembered can't.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{from_json, json_message};
use crate::transport::{CORRELATION_ID, MEMORY, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        match self {
            Self::Request(request) => match request.id() {
                Some(id) => json_message("request", self).with_metadata_kv(CORRELATION_ID, id),
                None => json_message("prefill", self),
            },
            Self::Remember { .. } => json_message("remember", self),
            Self::Cut { .. } => json_message("cut", self),
        }
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        from_json(MEMORY, msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::Request;

    #[test]
    fn inputs_survive_the_wire_and_only_requests_can_be_cancelled() {
        let turn = || "turn-1".to_string();
        let reply = Request::Reply { turn: turn(), said: vec!["Hallo".into()], line: "Hallo [leise]".into() };
        let remember = In::Remember { turn: turn(), line: "Hallo".into(), reply: "Na?".into() };
        let cut = In::Cut { turn: turn(), heard: String::new() };
        for (input, id) in
            [(In::Request(reply), Some("turn-1")), (In::Request(Request::Prefill), None), (remember, None), (cut, None)]
        {
            let msg = input.to_message();
            assert_eq!(In::from_message(&msg).unwrap(), input);
            assert_eq!(msg.get_correlation_id(), id);
        }
        assert!(In::from_message(&CanonicalMessage::from(r#"{"Forget":{}}"#)).is_err());
    }
}
