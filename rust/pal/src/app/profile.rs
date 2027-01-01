//! Which implementation each module runs with. A new implementation gets a variant here and its line in `app/load.rs`.

use crate::{Error, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub typed: Typed,
    pub audio_in: AudioIn,
    pub stt: Stt,
    pub pipeline: Pipeline,
    pub llm: Llm,
    pub tts: Tts,
    pub audio_out: AudioOut,
    /// Who listens in.
    pub observers: Vec<Observer>,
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

/// The steps to a reply.
#[derive(Clone, Debug, PartialEq)]
pub enum Pipeline {
    /// Memory, persona, model.
    Standard,
    /// The model without a character.
    Plain,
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

#[derive(Clone, Debug, PartialEq)]
pub enum Observer {
    /// Counts the replies and how they ended.
    Statistics,
}

impl Profile {
    /// Spoken conversation.
    pub fn voice(llm: Llm) -> Self {
        Self {
            typed: Typed::Direct,
            audio_in: AudioIn::Microphone,
            stt: Stt::Parakeet,
            pipeline: Pipeline::Standard,
            llm,
            tts: Tts::Pocket,
            audio_out: AudioOut::Speaker,
            observers: Vec::new(),
        }
    }

    /// Typed lines and replies to read: no audio device and none of its models.
    pub fn text(llm: Llm) -> Self {
        Self {
            typed: Typed::Direct,
            audio_in: AudioIn::None,
            stt: Stt::None,
            pipeline: Pipeline::Standard,
            llm,
            tts: Tts::Text,
            audio_out: AudioOut::Capture,
            observers: Vec::new(),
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
