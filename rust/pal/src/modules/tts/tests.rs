//! Tokens in, sentences and sound out; the voice makes no sound.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use super::*;
use crate::modules::Context;
use crate::think::language::Language;
use crate::transport::End;

struct Rig {
    speech: Speech,
    sound: Receiver<Out>,
}

fn rig() -> Rig {
    let (tx, sound) = channel();
    let voice = Voice::text(move |out| {
        let _ = tx.send(out);
        Ok(())
    });
    Rig { speech: Speech::new(voice, Language::German), sound }
}

impl Rig {
    /// What the module reports, without times.
    fn handle(&mut self, input: In, cancelled: bool) -> Vec<String> {
        let out = RefCell::new(Vec::new());
        let send = |report| {
            out.borrow_mut().push(match report {
                Out::Begun { turn, .. } => format!("{turn} begun"),
                Out::Said { turn, sentence, text, .. } => format!("{turn} {sentence}: {text}"),
                Out::Done { turn } => format!("{turn} done"),
                Out::Failed { turn, error } => format!("{turn} failed: {error}"),
                other => panic!("{other:?}"),
            });
            Ok(())
        };
        let is_cancelled = || cancelled;
        self.speech.handle(input, &Context::new(Instant::now(), &send).with_cancelled(&is_cancelled)).unwrap();
        out.into_inner()
    }

    fn reply(&mut self, turn: &str, text: &str, end: End, error: &str) -> Vec<String> {
        let mut out = self.handle(In::Token(Token::piece(turn, 0, text)), false);
        out.extend(self.handle(In::Token(Token::last(turn, 1, end, error)), false));
        out
    }

    fn sounds(&self) -> Vec<(u64, u64)> {
        let wait = Duration::from_secs(5);
        let next = || match self.sound.recv_timeout(wait).expect("a sentence") {
            Out::Sound { turn, sentence, end: true, .. } => (turn, sentence),
            other => panic!("{other:?}"),
        };
        vec![next(), next()]
    }
}

fn turn(turn: &str) -> String {
    turn.into()
}

#[test]
fn a_reply_is_said_sentence_by_sentence() {
    let mut rig = rig();
    let out = rig.reply("turn-1", "Feuer und Eis. Und Wind.", End::Complete, "");
    assert_eq!(out, ["turn-1 begun", "turn-1 1: Feuer und Eis.", "turn-1 2: Und Wind.", "turn-1 done"]);
    assert_eq!(rig.sounds(), [(1, 1), (1, 2)]);
}

#[test]
fn a_held_reply_is_said_once_released() {
    let mut rig = rig();
    assert!(rig.handle(In::Hold { turn: turn("turn-1") }, false).is_empty());
    assert_eq!(rig.reply("turn-1", "Feuer und Eis. Und Wind.", End::Complete, ""), ["turn-1 begun"]);
    assert!(rig.handle(In::Release { turn: turn("turn-7") }, false).is_empty(), "another turn's release");
    let out = rig.handle(In::Release { turn: turn("turn-1") }, false);
    assert_eq!(out, ["turn-1 1: Feuer und Eis.", "turn-1 2: Und Wind.", "turn-1 done"]);
    assert!(rig.handle(In::Release { turn: turn("turn-1") }, false).is_empty(), "only once");
    assert_eq!(rig.sounds(), [(1, 1), (1, 2)]);
}

#[test]
fn a_discarded_or_failed_reply_is_not_said() {
    let mut rig = rig();
    rig.handle(In::Hold { turn: turn("turn-1") }, false);
    rig.reply("turn-1", "Feuer und Eis.", End::Complete, "");
    rig.handle(In::Discard { turn: turn("turn-1") }, false);
    assert!(rig.handle(In::Release { turn: turn("turn-1") }, false).is_empty());

    rig.handle(In::Hold { turn: turn("turn-2") }, false);
    assert_eq!(rig.reply("turn-2", "Feuer. Und", End::Failed, "weg"), ["turn-2 begun", "turn-2 failed: weg"]);
    assert!(rig.handle(In::Release { turn: turn("turn-2") }, false).is_empty());

    rig.reply("turn-3", "Feuer und Eis. Und Wind.", End::Complete, "");
    assert_eq!(rig.sounds(), [(3, 1), (3, 2)], "the first sound is of the next reply");
}

#[test]
fn a_cancelled_reply_says_nothing_more() {
    let mut rig = rig();
    let piece = |text| In::Token(Token::piece("turn-1", 0, text));
    assert_eq!(rig.handle(piece("Feuer und Eis. Und "), false), ["turn-1 begun", "turn-1 1: Feuer und Eis."]);
    assert!(rig.handle(piece("Wind. Und Schnee."), true).is_empty());
    assert!(rig.handle(In::Token(Token::last("turn-1", 2, End::Cancelled, "")), false).is_empty());
    rig.reply("turn-2", "Den Ätna.", End::Complete, "");
    assert_eq!(rig.sounds(), [(1, 1), (2, 2)]);
}
