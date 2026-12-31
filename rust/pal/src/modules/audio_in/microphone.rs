//! The microphone of the audio device.

use super::pipeline::Pipeline;
use super::{Config, In, Out};
use crate::Result;
use crate::audio_device::{Capture, EchoReference};
use crate::modules::{Context, Module};

pub struct Microphone {
    pipeline: Pipeline,
    capture: Capture,
    opened: bool,
    live: bool,
    lost: bool,
    new: Vec<f32>,
}

impl Microphone {
    /// Loads the models. With `echo`, Pal's own voice is removed from the sound.
    pub fn new(cfg: &Config, capture: Capture, echo: Option<EchoReference>) -> Result<Self> {
        let pipeline = Pipeline::new(cfg, capture.sample_rate, echo)?;
        Ok(Self { pipeline, capture, opened: false, live: false, lost: false, new: Vec::new() })
    }

    fn listen(&mut self, cx: &Context<Out>) -> Result<()> {
        self.new.clear();
        self.capture.read(&mut self.new);
        if self.new.is_empty() && self.capture.failed() {
            eprintln!("llm_pal: the audio streams ended");
            return self.lose(cx);
        }
        if !self.live && self.new.iter().any(|&s| s != 0.0) {
            self.live = true;
            cx.send(Out::Live)?;
        }
        let mut events = Vec::new();
        let fed = self.pipeline.feed(&self.new, &mut events);
        events.into_iter().try_for_each(|event| cx.send(event))?;
        if let Err(e) = fed {
            eprintln!("llm_pal: the microphone stopped: {e}");
            return self.lose(cx);
        }
        Ok(())
    }

    fn lose(&mut self, cx: &Context<Out>) -> Result<()> {
        self.lost = true;
        cx.send(Out::Lost)
    }
}

impl Module for Microphone {
    type In = In;
    type Out = Out;

    fn handle(&mut self, In::SetVoiceActive { active }: In, _: &Context<Out>) -> Result<()> {
        self.pipeline.speech.voice_active = active;
        Ok(())
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        if self.lost {
            return Ok(());
        }
        if !self.opened {
            self.opened = true;
            // Recorded while the app was loading.
            self.capture.clear();
            cx.send(Out::Opened { device: self.capture.device_name.clone() })?;
        }
        self.listen(cx)
    }
}
