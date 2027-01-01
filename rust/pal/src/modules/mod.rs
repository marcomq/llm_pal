//! The modules, one folder each. A module has one input type, one output type and one handler; it knows neither
//! its neighbours nor mq-bridge. `mod.rs` holds its messages, `wire.rs` their form on the topic, one file each
//! implementation, `tests.rs` what it must do. To add one, copy `template/`, whose doc lists the steps.

pub mod audio_in;
pub mod audio_out;
pub mod llm;
pub mod memory;
pub mod normalize_spaces;
pub mod party;
pub mod persona;
pub mod pipeline;
pub mod statistics;
pub mod stt;
#[cfg(test)]
mod template;
pub mod tts;

use std::convert::Infallible;
use std::time::Instant;

use crate::Result;
use crate::transport::Fact;

pub trait Module: Send + 'static {
    type In;
    type Out;

    /// An error means the work failed; the turn it belongs to ends.
    fn handle(&mut self, input: Self::In, cx: &Context<Self::Out>) -> Result<()>;

    /// About every 20 ms, for modules that watch something.
    fn tick(&mut self, _cx: &Context<Self::Out>) -> Result<()> {
        Ok(())
    }
}

impl<In: 'static, Out: 'static> Module for Box<dyn Module<In = In, Out = Out>> {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        (**self).handle(input, cx)
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        (**self).tick(cx)
    }
}

/// A module that only listens in: it learns what happened and has nothing to say.
pub type Observer = Box<dyn Module<In = Fact, Out = Infallible>>;

/// All a module sees of the world while it handles an input.
pub struct Context<'a, Out> {
    now: Instant,
    cancelled: &'a dyn Fn() -> bool,
    send: &'a dyn Fn(Out) -> Result<()>,
}

impl<'a, Out> Context<'a, Out> {
    pub fn new(now: Instant, send: &'a dyn Fn(Out) -> Result<()>) -> Self {
        Self { now, cancelled: &|| false, send }
    }

    pub fn with_cancelled(self, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self { cancelled, ..self }
    }

    /// The input's turn is no longer wanted: work that takes long asks now and then, and ends early.
    pub fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    pub fn now(&self) -> Instant {
        self.now
    }

    pub fn send(&self, out: Out) -> Result<()> {
        (self.send)(out)
    }
}
