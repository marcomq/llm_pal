//! Typed lines with single spaces and none at the ends. The smallest module, to copy for a new one:
//!
//! 1. Copy this folder. In `mod.rs`: what goes in, what comes out, what happens in between. `wire.rs`: the input as
//!    a message. `tests.rs`: inputs and the outputs they give.
//! 2. `modules/mod.rs`: name the module.
//! 3. `transport.rs`: its topic, also in `clear_topics`.
//! 4. `app/profile.rs` and `app/load.rs`: when it runs, and what it is made with.
//! 5. `app/wiring.rs`: its route, who gets its output, and its place in the diagram.

#[cfg(test)]
mod tests;
mod wire;

use super::{Context, Module};
use crate::Result;

#[derive(Clone, Debug, PartialEq)]
pub enum In {
    Line { text: String },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Line { text: String },
}

pub struct NormalizeSpaces;

impl Module for NormalizeSpaces {
    type In = In;
    type Out = Out;

    fn handle(&mut self, In::Line { text }: In, cx: &Context<Out>) -> Result<()> {
        cx.send(Out::Line { text: text.split_whitespace().collect::<Vec<_>>().join(" ") })
    }
}
