//! Replies from a language model, piece by piece.
//!
//! ```text
//! brain ─┬─ server → remote_llm   Ollama, OpenAI or Anthropic through mq-bridge
//!        └─ model → local_llm     llama.cpp on its own thread; also answers if the server fails before any text
//! scripted                        replies from a list
//! ```

mod brain;
pub mod local_llm;
mod model;
pub mod remote_llm;
mod scripted;
mod server;
mod wire;

pub use brain::Brain;
pub use model::{Model, ModelThread};
pub use scripted::Scripted;
pub use server::{SERVER_CANCEL, SERVER_TOKENS, Server};

use std::time::Duration;

use super::Module;
use crate::transport::Token;
pub use crate::transport::{Message, Role};

/// How often a running reply or read-ahead checks whether it was cancelled.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Any implementation, as the app chose it.
pub type Llm = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// Read these messages into the model's cache; no reply.
    Prefill {
        messages: Vec<Message>,
    },
    /// The same while the user is still saying the last message: only up to its byte `mark`, and until `id` is
    /// cancelled.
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

#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// A piece of a reply as soon as it is there. The last one says how the reply ended; a cancelled one may have none.
    Token(Token),
    /// The messages of a `Prefill` or `ReadAhead` were read.
    Prefilled,
}
