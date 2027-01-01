//! The empty module, to copy for a new one. It passes its input on unchanged and belongs to no app; only the tests
//! compile it. `normalize_spaces/` is the same with a job and a place in the app.
//!
//! 1. Copy this folder and rename `Template`. In `mod.rs`: what goes in, what comes out, what happens in between.
//!    `wire.rs`: the input as a message. `tests.rs`: inputs and the outputs they give.
//! 2. `modules/mod.rs`: name the module, without the `#[cfg(test)]` of this one.
//! 3. `transport.rs`: its topic instead of the one in `wire.rs`, also in `clear_topics`.
//! 4. `app/profile.rs` and `app/load.rs`: when it runs, and what it is made with.
//! 5. `app/wiring.rs`: its route, who gets its output, and its place in the diagram.
//! 6. `docs/events.md`: its messages.
//!
//! A step on the way to a reply also gets its place in `modules/pipeline/`. One that only listens in is simpler: copy
//! `statistics/`, with a line each in `modules/mod.rs`, `app/profile.rs` and `app/load.rs`.

mod tests;
mod wire;

use super::{Context, Module};
use crate::Result;

/// What it is asked to do: one variant per message.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    Text { turn: String, text: String },
}

/// What it reports. Who gets it is decided in `app/wiring.rs`.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Text { turn: String, text: String },
}

/// What it keeps between two inputs, such as a model.
#[derive(Default)]
pub struct Template;

impl Module for Template {
    type In = In;
    type Out = Out;

    /// Long work asks `cx.cancelled()` now and then. An error ends the turn.
    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Text { turn, text } => cx.send(Out::Text { turn, text }),
        }
    }
}
