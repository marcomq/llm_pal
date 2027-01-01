//! The input as a message. A request can be cancelled; what is to be remembered can't.

use super::In;
use crate::transport::{Key, MEMORY, Wire};

impl Wire for In {
    const TOPIC: &'static str = MEMORY;

    fn key(&self) -> Key {
        match self {
            Self::Request(request) => request.key(),
            Self::Remember { .. } | Self::Cut { .. } => Key::None,
        }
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
    }
}
