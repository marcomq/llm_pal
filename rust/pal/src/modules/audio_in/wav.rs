//! A recording in place of the microphone. Each tick hears the next 10 ms: in the app that is real time, a test ticks
//! as fast as it likes and gets the same events.

use std::cell::RefCell;
use std::time::Instant;

use super::pipeline::Pipeline;
use super::{Config, In, Out};
use crate::modules::{Context, Module};
use crate::{Error, Result};

pub struct Wav {
    pipeline: Pipeline,
    samples: Vec<f32>,
    rate: u32,
    heard: usize,
    ticks: u64,
    opened: bool,
    finished: bool,
}

impl Wav {
    /// Mono `samples` at `rate`.
    pub fn new(cfg: &Config, samples: Vec<f32>, rate: u32) -> Result<Self> {
        if rate == 0 {
            return Err(Error::Audio("a recording without a sample rate".into()));
        }
        let pipeline = Pipeline::new(cfg, rate, None)?;
        Ok(Self { pipeline, samples, rate, heard: 0, ticks: 0, opened: false, finished: false })
    }

    /// Everything was heard; nothing follows.
    pub fn finished(&self) -> bool {
        self.finished
    }
}

impl Module for Wav {
    type In = In;
    type Out = Out;

    fn handle(&mut self, In::SetVoiceActive { active }: In, _: &Context<Out>) -> Result<()> {
        self.pipeline.speech.voice_active = active;
        Ok(())
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        if !self.opened {
            self.opened = true;
            cx.send(Out::Opened { device: "wav".into() })?;
            cx.send(Out::Live)?;
        }
        self.ticks += 1;
        let end = samples_after(self.ticks, self.rate).min(self.samples.len());
        let mut events = Vec::new();
        self.pipeline.feed(&self.samples[self.heard..end], &mut events)?;
        self.heard = end;
        if end == self.samples.len() {
            self.finished = true;
            self.pipeline.finish(&mut events)?;
        }
        events.into_iter().try_for_each(|event| cx.send(event))
    }
}

/// Counted from the start: a rate that 100 doesn't divide loses nothing.
fn samples_after(ticks: u64, rate: u32) -> usize {
    (ticks * rate as u64 / 100) as usize
}

/// All events of a recording, for tests.
pub fn process_samples(cfg: &Config, samples: &[f32], rate: u32) -> Result<Vec<Out>> {
    let mut wav = Wav::new(cfg, samples.to_vec(), rate)?;
    let events = RefCell::new(Vec::new());
    let send = |event| {
        events.borrow_mut().push(event);
        Ok(())
    };
    while !wav.finished() {
        wav.tick(&Context::new(Instant::now(), &send))?;
    }
    Ok(events.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hundred_ticks_are_a_second_at_any_rate() {
        for rate in [50, 16_000, 22_050, 44_100, 48_000] {
            assert_eq!(samples_after(100, rate), rate as usize);
        }
        let cfg = Config { vad_model: "".into(), turn_model: None, drop_echo: false };
        assert!(matches!(Wav::new(&cfg, vec![0.0], 0), Err(Error::Audio(_))));
    }
}
