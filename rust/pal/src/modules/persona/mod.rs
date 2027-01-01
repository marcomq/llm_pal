//! Who Pal is. It answers a request with a fixed reply, or with the prompt: the character, the history and the line.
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
mod wire;

pub use character::DEFAULT_NAME;
pub use replies::Persona;

use super::{Context, Module};
use crate::Result;
use crate::transport::{End, Message, Request, Token, Turns};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// A request with the turns before it.
    Request { request: Request, history: Turns },
    /// Say that Pal listens, as this turn.
    Greet { turn: String },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Out {
    /// A fixed reply, in the format of the model's.
    Token(Token),
    /// What the model should read.
    Prefill {
        messages: Vec<Message>,
    },
    /// `mark`: up to this byte the last message will likely stay as it is.
    ReadAhead {
        id: String,
        messages: Vec<Message>,
        mark: usize,
    },
    Reply {
        turn: String,
        messages: Vec<Message>,
    },
}

impl Module for Persona {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        let (request, history) = match input {
            In::Request { request, history } => (request, history),
            In::Greet { turn } => return say(&turn, &self.greeting(), cx),
        };
        match request {
            Request::Prefill => cx.send(Out::Prefill { messages: self.context(&history) }),
            Request::Reply { turn, said, line } => {
                if let Some(reply) = self.fixed_reply(&turn, &history, &said) {
                    return say(&turn, &reply, cx);
                }
                let prompt = enrich::prompt_line(&said.join(" "), &line, self.language());
                cx.send(Out::Reply { turn, messages: self.messages(&history, &prompt) })
            }
            // The model wasn't asked for that turn, so it likely won't be for the rest of the line either.
            Request::ReadAhead { turn, .. } if self.was_fixed(&turn) => Ok(()),
            Request::ReadAhead { id, text, line, .. } => {
                let prompt = enrich::prompt_line(&text, &line, self.language());
                let mark = prompt.len() - line.len() + text.trim_end().rfind(' ').unwrap_or(0);
                cx.send(Out::ReadAhead { id, messages: self.messages(&history, &prompt), mark })
            }
        }
    }
}

fn say(turn: &str, text: &str, cx: &Context<Out>) -> Result<()> {
    cx.send(Out::Token(Token::piece(turn, 0, text)))?;
    cx.send(Out::Token(Token::last(turn, 1, End::Complete, "")))
}
