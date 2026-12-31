//! The input as a message. Work that can be cancelled has its id in `correlation_id`, by which mq-bridge cancels.

use mq_bridge::CanonicalMessage;

use super::{In, Message};
use crate::Result;
use crate::transport::messages::{KIND, meta, unreadable};
use crate::transport::{CORRELATION_ID, LLM_IN, Wire};

const MARK: &str = "mark";

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let request = |kind: &str, messages: &[Message]| {
            CanonicalMessage::from(serde_json::to_string(messages).expect("chat messages serialize"))
                .with_metadata_kv(KIND, kind)
        };
        match self {
            Self::Prefill { messages } => request("prefill", messages),
            Self::ReadAhead { id, messages, mark } => request("read_ahead", messages)
                .with_metadata_kv(CORRELATION_ID, id)
                .with_metadata_kv(MARK, mark.to_string()),
            Self::Reply { turn, messages } => request("reply", messages).with_metadata_kv(CORRELATION_ID, turn),
        }
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        let unreadable = || unreadable(LLM_IN, msg);
        let messages = serde_json::from_slice(&msg.payload).map_err(|_| unreadable())?;
        let id = meta(msg, CORRELATION_ID).to_string();
        match (meta(msg, KIND), id.is_empty()) {
            ("prefill", _) => Ok(Self::Prefill { messages }),
            ("read_ahead", false) => {
                Ok(Self::ReadAhead { id, messages, mark: meta(msg, MARK).parse().map_err(|_| unreadable())? })
            }
            ("reply", false) => Ok(Self::Reply { turn: id, messages }),
            _ => Err(unreadable()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Role;
    use super::*;

    #[test]
    fn requests_survive_the_wire_and_unknown_ones_are_errors() {
        let messages = vec![Message::new(Role::User, "Hallo")];
        let reply = In::Reply { turn: "turn-1".into(), messages: messages.clone() };
        let read_ahead = In::ReadAhead { id: "read-1".into(), messages: messages.clone(), mark: 3 };
        for request in [&reply, &read_ahead, &In::Prefill { messages }] {
            assert_eq!(In::from_message(&request.to_message()).unwrap(), *request);
        }
        let unknown = In::from_message(&reply.to_message().with_metadata_kv(KIND, "replay"));
        assert!(unknown.is_err_and(|e| e.to_string().contains("'replay'")));
        assert!(In::from_message(&CanonicalMessage::from("[]")).is_err());
        assert!(In::from_message(&reply.to_message().with_metadata_kv(CORRELATION_ID, "")).is_err());
        assert!(In::from_message(&read_ahead.to_message().with_metadata_kv(MARK, "")).is_err());
    }
}
