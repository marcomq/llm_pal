//! The last turns, kept while Pal runs.

use super::{In, Out};
use crate::Result;
use crate::modules::{Context, Module};
use crate::transport::Turns;

/// The turns left after a cut.
const MAX_TURNS: usize = 3;

/// The history may grow this many turns past `MAX_TURNS` before it is cut back. Each cut changes the prompt's start,
/// and the model, which can't drop its oldest tokens, reads the whole history again.
const SLACK: usize = 2;

#[derive(Default)]
pub struct History {
    /// The user's line and Pal's reply, oldest first.
    turns: Turns,
    /// The turn of the last entry.
    last: String,
}

impl Module for History {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Request(request) => return cx.send(Out::Request { request, history: self.turns.clone() }),
            In::Remember { turn, line, reply } => self.remember(turn, line, reply),
            In::Cut { turn, heard } if turn == self.last => self.cut_last_reply(heard),
            // That turn was not kept.
            In::Cut { .. } => {}
        }
        Ok(())
    }
}

impl History {
    /// A reply that is already in the history is not kept again, so a small model doesn't settle into repeating it.
    fn remember(&mut self, turn: String, line: String, reply: String) {
        if reply.is_empty() || self.turns.iter().any(|(_, r)| *r == reply) {
            return;
        }
        self.turns.push((line, reply));
        self.last = turn;
        if self.turns.len() > MAX_TURNS + SLACK {
            self.turns.drain(..self.turns.len() - MAX_TURNS);
        }
    }

    /// Keeps only what the user heard of the reply, or drops the turn if nothing.
    fn cut_last_reply(&mut self, heard: String) {
        if heard.is_empty() {
            self.turns.pop();
            self.last.clear();
        } else if let Some((_, reply)) = self.turns.last_mut() {
            *reply = heard;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Instant;

    use super::*;
    use crate::transport::Request;

    impl History {
        fn say(&mut self, turn: usize, reply: &str) {
            self.input(In::Remember { turn: format!("turn-{turn}"), line: format!("u{turn}"), reply: reply.into() });
        }

        fn cut(&mut self, turn: usize, heard: &str) {
            self.input(In::Cut { turn: format!("turn-{turn}"), heard: heard.into() });
        }

        fn input(&mut self, input: In) -> Vec<Out> {
            let out = RefCell::new(Vec::new());
            let send = |o| {
                out.borrow_mut().push(o);
                Ok(())
            };
            self.handle(input, &Context::new(Instant::now(), &send)).unwrap();
            out.into_inner()
        }

        /// What a request takes along, in short.
        fn kept(&mut self) -> String {
            let out = self.input(In::Request(Request::Prefill));
            let [Out::Request { request: Request::Prefill, history }] = &out[..] else { panic!("{out:?}") };
            history.iter().map(|(u, r)| format!("{u} {r}")).collect::<Vec<_>>().join(" / ")
        }
    }

    #[test]
    fn a_request_takes_the_last_turns_along_and_old_ones_go_in_blocks() {
        let mut m = History::default();
        (0..5).for_each(|i| m.say(i, &format!("a{i}")));
        assert_eq!(m.turns.len(), 5, "grows past MAX_TURNS by the slack");
        m.say(5, "a5");
        m.say(6, "");
        assert_eq!(m.kept(), "u3 a3 / u4 a4 / u5 a5");
    }

    #[test]
    fn a_repeated_reply_is_not_kept_again_and_cutting_it_leaves_the_others_alone() {
        let mut m = History::default();
        m.say(0, "Sorry.");
        m.say(1, "Sorry.");
        m.cut(1, "");
        assert_eq!(m.kept(), "u0 Sorry.");
    }

    #[test]
    fn a_cut_reply_keeps_only_what_was_heard() {
        let mut m = History::default();
        m.say(0, "One. Two.");
        m.say(1, "Three. Four.");
        m.cut(1, "Three.");
        assert_eq!(m.kept(), "u0 One. Two. / u1 Three.");
        m.cut(1, "");
        m.cut(1, "");
        assert_eq!(m.kept(), "u0 One. Two.");
    }
}
