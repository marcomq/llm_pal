//! The way to a reply, step by step: the one place that says what comes after what. As its job is the order of the
//! steps, it is the only module that knows other modules' messages. [`Standard`]:
//!
//! ```text
//! conversation ──► Request ──► memory ──► FromMemory ──► persona ──► FromPersona ──► the model, or the voice
//! ```
//!
//! [`Plain`] leaves the persona out.

mod plain;
#[cfg(test)]
mod tests;
mod wire;

pub use plain::Plain;

use super::{Context, Module, llm, memory, persona};
use crate::Result;
use crate::transport::{Request, Token};

/// Any implementation, as the app chose it.
pub type Pipeline = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    Request(Request),
    /// Say that Pal listens, as this turn.
    Greet {
        turn: String,
    },
    /// The turn is over: the user's line and what Pal said.
    Remember {
        turn: String,
        line: String,
        reply: String,
    },
    /// The user interrupted the turn that was remembered last: only `heard` of its reply counts.
    Cut {
        turn: String,
        heard: String,
    },
    /// What a step gave back.
    FromMemory(memory::Out),
    FromPersona(persona::Out),
}

/// The next step and what it gets.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Memory(memory::In),
    Persona(persona::In),
    Llm(llm::In),
    Tts(Token),
}

/// History, character, then the model unless the character had a fixed reply.
pub struct Standard;

impl Module for Standard {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        cx.send(match input {
            In::Request(request) => Out::Memory(memory::In::Request(request)),
            In::Remember { turn, line, reply } => Out::Memory(memory::In::Remember { turn, line, reply }),
            In::Cut { turn, heard } => Out::Memory(memory::In::Cut { turn, heard }),
            In::Greet { turn } => Out::Persona(persona::In::Greet { turn }),
            In::FromMemory(memory::Out::Request { request, history }) => {
                Out::Persona(persona::In::Request { request, history })
            }
            In::FromPersona(answer) => match answer {
                persona::Out::Token(token) => Out::Tts(token),
                persona::Out::Prefill { messages } => Out::Llm(llm::In::Prefill { messages }),
                persona::Out::ReadAhead { id, messages, mark } => Out::Llm(llm::In::ReadAhead { id, messages, mark }),
                persona::Out::Reply { turn, messages } => Out::Llm(llm::In::Reply { turn, messages }),
            },
        })
    }
}
