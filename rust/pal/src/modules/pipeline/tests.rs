use std::cell::RefCell;
use std::time::Instant;

use mq_bridge::CanonicalMessage;

use super::*;
use crate::transport::{End, Message, Role, Wire};

fn next(input: In) -> Out {
    let out = RefCell::new(Vec::new());
    let send = |o| {
        out.borrow_mut().push(o);
        Ok(())
    };
    Standard.handle(input, &Context::new(Instant::now(), &send)).unwrap();
    let [out] = <[Out; 1]>::try_from(out.into_inner()).expect("each input has one next step");
    out
}

fn turn() -> String {
    "turn-1".into()
}

fn requests() -> [Request; 3] {
    let text = || "Hallo".to_string();
    [
        Request::Prefill,
        Request::ReadAhead { id: "read-1".into(), turn: turn(), text: text(), line: text() },
        Request::Reply { turn: turn(), said: vec![text()], line: text() },
    ]
}

/// The persona's answers, each with the id of its request.
fn answers() -> [(persona::Out, Option<&'static str>); 5] {
    let messages = || vec![Message::new(Role::User, "Hallo")];
    [
        (persona::Out::Token(Token::piece("turn-1", 0, "Na?")), Some("turn-1")),
        (persona::Out::Token(Token::last("turn-1", 1, End::Complete, "")), Some("turn-1")),
        (persona::Out::Prefill { messages: messages() }, None),
        (persona::Out::ReadAhead { id: "read-1".into(), messages: messages(), mark: 3 }, Some("read-1")),
        (persona::Out::Reply { turn: turn(), messages: messages() }, Some("turn-1")),
    ]
}

#[test]
fn a_request_gets_the_history_then_the_character() {
    let history = vec![("Hi".to_string(), "Na?".to_string())];
    for request in requests() {
        assert_eq!(next(In::Request(request.clone())), Out::Memory(memory::In::Request(request.clone())));
        let from_memory = memory::Out::Request { request: request.clone(), history: history.clone() };
        let with_history = persona::In::Request { request, history: history.clone() };
        assert_eq!(next(In::FromMemory(from_memory)), Out::Persona(with_history));
    }
}

#[test]
fn a_fixed_reply_goes_to_the_voice_and_a_prompt_to_the_model() {
    for (answer, _) in answers() {
        let fixed = matches!(answer, persona::Out::Token(_));
        match next(In::FromPersona(answer)) {
            Out::Tts(_) => assert!(fixed),
            Out::Llm(_) => assert!(!fixed),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(next(In::Greet { turn: turn() }), Out::Persona(persona::In::Greet { turn: turn() }));
}

#[test]
fn what_was_said_goes_to_the_memory() {
    let (line, reply, heard) = ("Hallo".to_string(), "Na? Und du?".to_string(), "Na?".to_string());
    let remember = In::Remember { turn: turn(), line: line.clone(), reply: reply.clone() };
    assert_eq!(next(remember), Out::Memory(memory::In::Remember { turn: turn(), line, reply }));
    let cut = In::Cut { turn: turn(), heard: heard.clone() };
    assert_eq!(next(cut), Out::Memory(memory::In::Cut { turn: turn(), heard }));
}

#[test]
fn inputs_survive_the_wire_and_only_requests_can_be_cancelled_at_every_step() {
    let [prefill, read_ahead, reply] = requests();
    let from_memory = memory::Out::Request { request: read_ahead.clone(), history: Vec::new() };
    let mut inputs = vec![
        (In::Request(prefill), None),
        (In::Request(read_ahead), Some("read-1")),
        (In::Request(reply), Some("turn-1")),
        (In::FromMemory(from_memory), Some("read-1")),
        (In::Greet { turn: turn() }, Some("turn-1")),
        (In::Remember { turn: turn(), line: "Hallo".into(), reply: "Na?".into() }, None),
        (In::Cut { turn: turn(), heard: String::new() }, None),
    ];
    inputs.extend(answers().map(|(answer, id)| (In::FromPersona(answer), id)));
    for (input, id) in inputs {
        let msg = input.to_message();
        assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (input, id));
    }
    assert!(In::from_message(&CanonicalMessage::from(r#"{"Forget":{}}"#)).is_err());
}
