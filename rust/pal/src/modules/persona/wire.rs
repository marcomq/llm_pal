//! The input as a message.

use super::In;
use crate::transport::{Key, PERSONA, Wire};

impl Wire for In {
    const TOPIC: &'static str = PERSONA;

    fn key(&self) -> Key {
        match self {
            Self::Request { request, .. } => request.key(),
            Self::Greet { turn } => Key::Cancellable(turn.clone()),
        }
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
    }
}
