use super::*;
use crate::think::language::Language;

const QUESTION: &str = "Erzähl mir etwas über Vulkane in Island.";

fn kitt() -> Persona {
    Persona::kitt(Language::German, DEFAULT_NAME)
}

fn history() -> Turns {
    vec![("Hallo".into(), "Na?".into())]
}

fn answer(persona: &mut Persona, turn: &str, said: &[&str], line: &str) -> Answer {
    persona.answer(turn, &history(), &said.iter().map(|s| s.to_string()).collect::<Vec<_>>(), line)
}

#[test]
fn the_model_gets_the_character_the_history_and_the_line() {
    let mut persona = kitt();
    let Answer::Prompt(messages) = answer(&mut persona, "turn-1", &[QUESTION], "Erzähl [leise]") else {
        panic!("a fixed reply")
    };
    let last: Vec<&str> = messages.iter().rev().take(3).map(|m| m.content.as_str()).collect();
    assert_eq!(last, ["Erzähl [leise]", "Na?", "Hallo"]);
    assert_eq!(persona.context(&history()), messages[..messages.len() - 1], "what the model reads before the line");
}

#[test]
fn a_joke_needs_no_model_and_the_greeting_names_the_user() {
    let mut persona = kitt();
    let joke = "Erzähl einen Witz.";
    assert!(matches!(answer(&mut persona, "turn-1", &[joke], joke), Answer::Fixed(_)));
    assert_eq!(persona.greeting(), "Hallo Michael.");
}

#[test]
fn a_remark_on_the_rooms_talk_takes_the_last_line_that_has_a_fixed_reply() {
    let remark = answer(&mut kitt(), "turn-1", &["Wie ist das Wetter?", QUESTION], "Sag was dazu.");
    assert!(matches!(remark, Answer::Fixed(_)));
}

#[test]
fn the_model_reads_ahead_up_to_the_last_word_unless_the_reply_was_fixed() {
    let mut persona = kitt();
    answer(&mut persona, "turn-1", &[QUESTION], QUESTION);
    let (messages, mark) =
        persona.read_ahead("turn-1", &history(), QUESTION, &format!("{QUESTION} [leise]")).expect("something to read");
    let line = &messages.last().unwrap().content;
    assert_eq!(&line[..mark], "Erzähl mir etwas über Vulkane in", "the last word may still change");

    let joke = "Erzähl einen Witz.";
    answer(&mut persona, "turn-2", &[joke], joke);
    assert!(persona.read_ahead("turn-2", &history(), joke, joke).is_none());
}
