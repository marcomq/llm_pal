//! The input as a message: the speech as raw samples.

use super::In;
use crate::transport::{Key, STT, Wire};

impl Wire for In {
    const TOPIC: &'static str = STT;

    fn key(&self) -> Key {
        let Self::Transcribe { id, .. } = self;
        Key::Cancellable(id.to_string())
    }

    fn sound(&self) -> Option<&[f32]> {
        let Self::Transcribe { pcm, .. } = self;
        Some(pcm)
    }

    fn set_sound(&mut self, sound: Vec<f32>) {
        let Self::Transcribe { pcm, .. } = self;
        *pcm = sound;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_survives_the_wire_with_its_sound() {
        let input = In::Transcribe { id: 3, pcm: vec![0.25, -1.0] };
        let msg = input.to_message();
        assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (input, Some("3")));
    }
}
