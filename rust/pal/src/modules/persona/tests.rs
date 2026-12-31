use std::cell::RefCell;
use std::time::Instant;

use super::*;
use crate::think::language::Language;

const QUESTION: &str = "Erzähl mir etwas über Vulkane in Island.";

fn out_of(persona: &mut Persona, input: In) -> Vec<Out> {
    let out = RefCell::new(Vec::new());
    let send = |o| {
        out.borrow_mut().push(o);
        Ok(())
    };
    persona.handle(input, &Context::new(Instant::now(), &send)).unwrap();
    out.into_inner()
}

fn kitt() -> Persona {
    Persona::kitt(Language::German, DEFAULT_NAME)
}

fn request(request: Request) -> In {
    In::Request { request, history: vec![("Hallo".into(), "Na?".into())] }
}

fn reply(turn: &str, said: &[&str], line: &str) -> In {
    request(Request::Reply { turn: turn.into(), said: said.iter().map(|s| s.to_string()).collect(), line: line.into() })
}

fn is_fixed(out: &[Out]) -> bool {
    matches!(out, [Out::Token(Token { end: None, .. }), Out::Token(Token { end: Some(End::Complete), .. })])
}

#[test]
fn the_model_gets_the_character_the_history_and_the_line() {
    let mut persona = kitt();
    let out = out_of(&mut persona, reply("turn-1", &[QUESTION], "Erzähl [leise]"));
    let [Out::Reply { turn, messages }] = &out[..] else { panic!("{out:?}") };
    let last: Vec<&str> = messages.iter().rev().take(3).map(|m| m.content.as_str()).collect();
    assert_eq!((turn.as_str(), &last[..]), ("turn-1", &["Erzähl [leise]", "Na?", "Hallo"][..]));
    let out = out_of(&mut persona, request(Request::Prefill));
    assert!(matches!(&out[..], [Out::Prefill { messages: context }] if context[..] == messages[..messages.len() - 1]));
}

#[test]
fn a_joke_and_the_greeting_need_no_model() {
    let mut persona = kitt();
    assert!(is_fixed(&out_of(&mut persona, reply("turn-1", &["Erzähl einen Witz."], "Erzähl einen Witz."))));
    let out = out_of(&mut persona, In::Greet { turn: "turn-0".into() });
    assert!(is_fixed(&out) && matches!(&out[0], Out::Token(t) if t.turn == "turn-0" && t.text == "Hallo Michael."));
}

#[test]
fn a_remark_on_the_rooms_talk_takes_the_last_line_that_has_a_fixed_reply() {
    let mut persona = kitt();
    assert!(is_fixed(&out_of(&mut persona, reply("turn-1", &["Wie ist das Wetter?", QUESTION], "Sag was dazu."))));
}

#[test]
fn the_model_reads_ahead_up_to_the_last_word_unless_the_reply_was_fixed() {
    let ahead = |turn: &str, text: &str| {
        request(Request::ReadAhead {
            id: "read-1".into(),
            turn: turn.into(),
            text: text.into(),
            line: format!("{text} [leise]"),
        })
    };
    let mut persona = kitt();
    out_of(&mut persona, reply("turn-1", &[QUESTION], QUESTION));
    let out = out_of(&mut persona, ahead("turn-1", QUESTION));
    let [Out::ReadAhead { messages, mark, .. }] = &out[..] else { panic!("{out:?}") };
    let line = &messages.last().unwrap().content;
    assert_eq!(&line[..*mark], "Erzähl mir etwas über Vulkane in", "the last word may still change");

    let joke = "Erzähl einen Witz.";
    out_of(&mut persona, reply("turn-2", &[joke], joke));
    assert!(out_of(&mut persona, ahead("turn-2", joke)).is_empty());
}
