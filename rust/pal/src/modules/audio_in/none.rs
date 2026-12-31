//! No microphone, for typed lines only.

use super::{In, Out};
use crate::Result;
use crate::modules::{Context, Module};

#[derive(Default)]
pub struct Nothing {
    opened: bool,
}

impl Module for Nothing {
    type In = In;
    type Out = Out;

    fn handle(&mut self, _: In, _: &Context<Out>) -> Result<()> {
        Ok(())
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        if std::mem::replace(&mut self.opened, true) {
            return Ok(());
        }
        cx.send(Out::Opened { device: String::new() })?;
        cx.send(Out::Live)
    }
}
