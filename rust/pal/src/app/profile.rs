//! Which implementation each module runs with. A new implementation gets a variant here and its line in `app/load.rs`.

use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub typed: Typed,
    pub audio_in: AudioIn,
    pub stt: Stt,
    pub llm: Llm,
    pub tts: Tts,
    pub audio_out: AudioOut,
}

/// The way of a typed line to the conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    Direct,
    /// Through the module `normalize_spaces`.
    NormalizeSpaces,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AudioIn {
    Microphone,
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stt {
    Parakeet,
    /// These answers, one per request.
    Scripted(Vec<String>),
    /// Nothing is said: a request fails.
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Llm {
    /// The local model or a server, as `AgentConfig` says.
    Model,
    /// These replies, one per request.
    Scripted(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tts {
    /// Pocket TTS, or Fish Audio with Pocket as its fallback.
    Pocket,
    /// Sentences without sound.
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AudioOut {
    Speaker,
    /// Keeps the sound instead of playing it.
    Capture,
}

impl Profile {
    /// Spoken conversation.
    pub fn voice(llm: Llm) -> Self {
        Self {
            typed: Typed::Direct,
            audio_in: AudioIn::Microphone,
            stt: Stt::Parakeet,
            llm,
            tts: Tts::Pocket,
            audio_out: AudioOut::Speaker,
        }
    }

    /// Typed lines and replies to read: no audio device and none of its models.
    pub fn text(llm: Llm) -> Self {
        Self {
            typed: Typed::Direct,
            audio_in: AudioIn::None,
            stt: Stt::None,
            llm,
            tts: Tts::Text,
            audio_out: AudioOut::Capture,
        }
    }

    /// Choices that don't go together, found before anything loads.
    pub(super) fn check(&self) -> Result<()> {
        let microphone = self.audio_in == AudioIn::Microphone;
        if microphone && self.audio_out != AudioOut::Speaker {
            return Err(Error::Profile("the microphone needs the speaker, as they share the device".into()));
        }
        if microphone && self.stt == Stt::None {
            return Err(Error::Profile("the microphone needs speech recognition".into()));
        }
        Ok(())
    }
}
