//! The input as a message: its topic, and whether a cancel skips it.

use super::In;
use crate::transport::{Key, Wire};

impl Wire for In {
    const TOPIC: &'static str = "pal.template";

    fn key(&self) -> Key {
        let Self::Text { turn, .. } = self;
        Key::Cancellable(turn.clone())
    }
}
