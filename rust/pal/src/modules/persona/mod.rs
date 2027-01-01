//! Who Pal is. It answers a line with a fixed reply, or with the prompt: the character, the history and the line. The
//! conversation calls it directly, as it never waits; a lookup that does belongs on a route of its own.
//!
//! ```text
//! replies.rs       jokes, quips and the pool; else the prompt: system prompt, sample turns, history, line
//! character.rs     the built-in character or one from a text file, per language
//! enrich.rs        facts for this turn's prompt
//! placeholders.rs  time, date and the like in a fixed reply
//! ```

pub mod character;
pub mod enrich;
pub mod placeholders;
mod replies;
#[cfg(test)]
mod tests;

pub use character::DEFAULT_NAME;
pub use replies::Persona;

use crate::transport::{Message, Turns};

#[derive(Debug, PartialEq)]
pub enum Answer {
    Fixed(String),
    /// What the model should answer.
    Prompt(Vec<Message>),
}

impl Persona {
    /// Answers `line`. `said` are its words without tags, or the lines of the room's talk.
    pub fn answer(&mut self, turn: &str, history: &Turns, said: &[String], line: &str) -> Answer {
        if let Some(reply) = self.fixed_reply(turn, history, said) {
            return Answer::Fixed(reply);
        }
        let prompt = enrich::prompt_line(&said.join(" "), line, self.language());
        Answer::Prompt(self.messages(history, &prompt))
    }

    /// What the model can read while the user goes on with the line of the dropped `turn`, and up to which byte the last
    /// message will likely stay as it is. Nothing if that turn got a fixed reply: the rest of the line likely will too.
    pub fn read_ahead(&self, turn: &str, history: &Turns, text: &str, line: &str) -> Option<(Vec<Message>, usize)> {
        if self.was_fixed(turn) {
            return None;
        }
        let prompt = enrich::prompt_line(text, line, self.language());
        let mark = prompt.len() - line.len() + text.trim_end().rfind(' ').unwrap_or(0);
        Some((self.messages(history, &prompt), mark))
    }
}
