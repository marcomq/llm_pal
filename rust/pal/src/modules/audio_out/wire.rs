//! The inputs as messages. They have no key, as a cancelled turn may still have sentences to play: only `Stop`
//! drops them.

use super::{In, Play};
use crate::transport::{AUDIO_OUT, Wire};

impl Wire for In {
    const TOPIC: &'static str = AUDIO_OUT;

    fn sound(&self) -> Option<&[f32]> {
        if let Self::Play(Play { pcm, .. }) = self { Some(pcm) } else { None }
    }

    fn set_sound(&mut self, sound: Vec<f32>) {
        if let Self::Play(Play { pcm, .. }) = self {
            *pcm = sound;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_survive_the_wire_and_cannot_be_cancelled() {
        let play = In::Play(Play { turn: 3, sentence: 7, pcm: vec![0.5, -1.0], rate: 24_000, end: true });
        for input in [play, In::Pause, In::Resume, In::Stop { turn: 3 }] {
            let msg = input.to_message();
            assert_eq!((In::from_message(&msg).unwrap(), msg.get_correlation_id()), (input, None));
        }
    }
}
