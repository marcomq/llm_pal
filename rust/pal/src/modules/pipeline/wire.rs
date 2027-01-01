//! The input as a message. A request keeps its id through all steps, so a cancel also stops what a step gives back;
//! what is to be remembered can't be cancelled.

use super::{In, memory, persona};
use crate::transport::{Key, PIPELINE, Wire};

impl Wire for In {
    const TOPIC: &'static str = PIPELINE;

    fn key(&self) -> Key {
        match self {
            Self::Request(request) | Self::FromMemory(memory::Out::Request { request, .. }) => request.key(),
            Self::Greet { turn } => Key::Cancellable(turn.clone()),
            Self::Remember { .. } | Self::Cut { .. } => Key::None,
            Self::FromPersona(answer) => match answer {
                persona::Out::Token(token) => Key::Cancellable(token.turn.clone()),
                persona::Out::Prefill { .. } => Key::None,
                persona::Out::ReadAhead { id, .. } => Key::Cancellable(id.clone()),
                persona::Out::Reply { turn, .. } => Key::Cancellable(turn.clone()),
            },
        }
    }
}
