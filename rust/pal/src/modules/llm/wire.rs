//! The input as a message.

use super::In;
use crate::transport::{Key, LLM_IN, Wire};

impl Wire for In {
    const TOPIC: &'static str = LLM_IN;

    fn key(&self) -> Key {
        match self {
            Self::Prefill { .. } => Key::None,
            Self::ReadAhead { id, .. } => Key::Cancellable(id.clone()),
            Self::Reply { turn, .. } => Key::Cancellable(turn.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{Message, Role};

    #[test]
    fn requests_survive_the_wire_and_replies_and_read_aheads_can_be_cancelled() {
        let messages = || vec![Message::new(Role::User, "Hallo")];
        for (request, id) in [
            (In::Reply { turn: "turn-1".into(), messages: messages() }, Some("turn-1")),
            (In::ReadAhead { id: "read-1".into(), messages: messages(), mark: 3 }, Some("read-1")),
            (In::Prefill { messages: messages() }, None),
        ] {
            let msg = request.to_message();
            assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (request, id));
        }
    }
}
