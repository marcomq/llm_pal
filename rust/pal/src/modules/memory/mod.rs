//! What was said. It adds the last turns to each request for a reply on its way to the character.
//!
//! ```text
//! Request ──► Request + history
//! Remember, Cut ──► history.rs
//! ```

mod history;
mod wire;

pub use history::History;

use super::Module;
use crate::transport::{Request, Turns};

/// Any implementation, as the app chose it.
pub type Memory = Box<dyn Module<In = In, Out = Out>>;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    Request(Request),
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
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Out {
    /// The request with the turns before it, oldest first.
    Request { request: Request, history: Turns },
}
