use std::cell::RefCell;
use std::time::Instant;

use mq_bridge::CanonicalMessage;

use super::*;
use crate::transport::Wire;

fn out_of(input: In) -> Vec<Out> {
    let out = RefCell::new(Vec::new());
    let send = |o| {
        out.borrow_mut().push(o);
        Ok(())
    };
    Template.handle(input, &Context::new(Instant::now(), &send)).unwrap();
    out.into_inner()
}

#[test]
fn a_text_is_passed_on() {
    let (turn, text) = ("turn-1".to_string(), "Hallo.".to_string());
    assert_eq!(out_of(In::Text { turn: turn.clone(), text: text.clone() }), [Out::Text { turn, text }]);
}

#[test]
fn an_input_survives_the_wire_and_unknown_ones_are_errors() {
    let input = In::Text { turn: "turn-1".into(), text: "Hallo.".into() };
    assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
    assert!(In::from_message(&CanonicalMessage::from(r#"{"Txet":{}}"#)).is_err());
}
