//! Typed lines with single spaces and none at the ends. The smallest module with a place in the app: what a copy of
//! `template/` looks like when it is done.

#[cfg(test)]
mod tests;
mod wire;

use super::{Context, Module};
use crate::Result;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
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
