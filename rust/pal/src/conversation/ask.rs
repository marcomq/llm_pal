//! The way to a reply: the last turns (`memory`), the character (`persona`), then the model, unless the character has a
//! fixed reply.

use super::{Conversation, GREETING_TURN};
use crate::Result;
use crate::modules::persona::Answer;

impl Conversation {
    /// Asks for the reply to `line`; `said` are its words without tags, or the lines of the room's talk. A `held` reply
    /// waits for `release` or `discard`.
    pub(super) fn ask(&mut self, turn: &str, said: &[String], line: &str, held: bool) -> Result<()> {
        if held {
            self.transport.hold(turn)?;
        }
        match self.persona.answer(turn, self.memory.turns(), said, line) {
            Answer::Fixed(reply) => self.transport.say(turn, &reply),
            Answer::Prompt(messages) => self.transport.reply(turn, messages),
        }
    }

    /// The model reads the conversation so far, so the next reply comes sooner.
    pub(crate) fn prefill(&self) -> Result<()> {
        self.transport.prefill(self.persona.context(self.memory.turns()))
    }

    /// The model reads the line of the dropped `turn` up to the last word, while the user goes on saying it.
    pub(super) fn read_ahead(&self, turn: &str, text: &str, line: &str) -> Result<()> {
        match self.persona.read_ahead(turn, self.memory.turns(), text, line) {
            Some((messages, mark)) => self.transport.read_ahead(messages, mark),
            None => Ok(()),
        }
    }

    /// Says that Pal listens, as turn 0, outside the history: words after a barge-in stop it like a reply.
    pub(super) fn greet(&mut self) {
        match self.transport.say(GREETING_TURN, &self.persona.greeting()) {
            Ok(()) => self.greeting = true,
            Err(e) => eprintln!("llm_pal: {e}"),
        }
    }
}
