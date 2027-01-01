//! The last turns, kept while Pal runs.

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

impl History {
    /// The last turns, oldest first.
    pub fn turns(&self) -> &Turns {
        &self.turns
    }

    /// The turn is over: the user's line and what Pal said.
    /// A reply that is already in the history is not kept again, so a small model doesn't settle into repeating it.
    pub fn remember(&mut self, turn: &str, line: &str, reply: &str) {
        if reply.is_empty() || self.turns.iter().any(|(_, r)| r == reply) {
            return;
        }
        self.turns.push((line.into(), reply.into()));
        self.last = turn.into();
        if self.turns.len() > MAX_TURNS + SLACK {
            self.turns.drain(..self.turns.len() - MAX_TURNS);
        }
    }

    /// The user interrupted `turn`: keeps only what was `heard` of its reply, or drops the turn if nothing. A turn that
    /// was not kept changes nothing.
    pub fn cut(&mut self, turn: &str, heard: &str) {
        if turn != self.last {
            return;
        }
        if heard.is_empty() {
            self.turns.pop();
            self.last.clear();
        } else if let Some((_, reply)) = self.turns.last_mut() {
            *reply = heard.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl History {
        fn say(&mut self, turn: usize, reply: &str) {
            self.remember(&format!("turn-{turn}"), &format!("u{turn}"), reply);
        }

        fn kept(&self) -> String {
            self.turns().iter().map(|(u, r)| format!("{u} {r}")).collect::<Vec<_>>().join(" / ")
        }
    }

    #[test]
    fn the_last_turns_are_kept_and_old_ones_go_in_blocks() {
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
        m.cut("turn-1", "");
        assert_eq!(m.kept(), "u0 Sorry.");
    }

    #[test]
    fn a_cut_reply_keeps_only_what_was_heard() {
        let mut m = History::default();
        m.say(0, "One. Two.");
        m.say(1, "Three. Four.");
        m.cut("turn-1", "Three.");
        assert_eq!(m.kept(), "u0 One. Two. / u1 Three.");
        m.cut("turn-1", "");
        m.cut("turn-1", "");
        assert_eq!(m.kept(), "u0 One. Two.");
    }
}
