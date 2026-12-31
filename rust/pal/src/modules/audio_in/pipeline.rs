//! Sound to speech events, the same for every source: resample → echo cancellation → VAD, then per chunk the segmenter,
//! Smart Turn and prosody.

use super::Config;
use super::echo::EchoCanceller;
use super::event::{Event, Segment};
use super::prosody;
use super::resample::{Resampler16k, TARGET_RATE};
use super::segmenter::{SegOut, Segmenter, SegmenterConfig};
use super::turn::{self, SmartTurn};
use super::vad::{self, SileroVad};
use crate::Result;
use crate::audio_device::EchoReference;

/// Pal's voice still echoes in the room this long after the output stopped.
const ECHO_MS: u64 = 300;

fn ms(samples: u64) -> u64 {
    samples * 1000 / TARGET_RATE as u64
}

pub struct Pipeline {
    resampler: Resampler16k,
    echo: Option<EchoCanceller>,
    resampled: Vec<f32>,
    pending: Vec<f32>,
    vad: SileroVad,
    pub speech: Speech,
}

impl Pipeline {
    pub fn new(cfg: &Config, rate: u32, echo: Option<EchoReference>) -> Result<Self> {
        let turn = cfg.turn_model.as_deref().map(SmartTurn::new).transpose()?;
        Ok(Self {
            resampler: Resampler16k::new(rate)?,
            echo: echo.map(EchoCanceller::new).transpose()?,
            resampled: Vec::new(),
            pending: Vec::with_capacity(TARGET_RATE as usize),
            vad: SileroVad::new(&cfg.vad_model)?,
            speech: Speech::new(turn, cfg.drop_echo),
        })
    }

    /// Mono samples at the input rate.
    pub fn feed(&mut self, input: &[f32], events: &mut Vec<Event>) -> Result<()> {
        match &mut self.echo {
            Some(echo) => {
                self.resampler.push(input, &mut self.resampled)?;
                echo.process(&self.resampled, &mut self.pending)?;
                self.resampled.clear();
            }
            None => self.resampler.push(input, &mut self.pending)?,
        }
        self.run_chunks(events)
    }

    /// The source has ended: what is left of it, and the speech still open.
    pub fn finish(&mut self, events: &mut Vec<Event>) -> Result<()> {
        self.resampler.flush(&mut self.pending)?;
        if !self.pending.is_empty() {
            let padded = self.pending.len().next_multiple_of(vad::CHUNK);
            self.pending.resize(padded, 0.0);
        }
        self.run_chunks(events)?;
        self.speech.finish(events);
        Ok(())
    }

    fn run_chunks(&mut self, events: &mut Vec<Event>) -> Result<()> {
        let whole = self.pending.len() / vad::CHUNK * vad::CHUNK;
        for chunk in self.pending[..whole].chunks(vad::CHUNK) {
            let prob = self.vad.process(chunk)?;
            self.speech.chunk(chunk, prob, events);
        }
        self.pending.drain(..whole);
        Ok(())
    }
}

/// What follows the VAD: when speech starts, pauses and ends, and whether Pal's voice was active meanwhile.
pub struct Speech {
    turn: Option<SmartTurn>,
    /// The next `Done` comes from Smart Turn.
    turn_ended: bool,
    segmenter: Segmenter,
    outs: Vec<SegOut>,
    next_id: u64,
    drop_echo: bool,
    pub voice_active: bool,
    /// Sample position (16 kHz) until which input counts as overlapping the output.
    output_until: u64,
    pos: u64,
    during_output: bool,
    hearing: bool,
}

impl Speech {
    pub fn new(turn: Option<SmartTurn>, drop_echo: bool) -> Self {
        Self {
            turn,
            turn_ended: false,
            segmenter: Segmenter::new(SegmenterConfig::default()),
            outs: Vec::new(),
            next_id: 1,
            drop_echo,
            voice_active: false,
            output_until: 0,
            pos: 0,
            during_output: false,
            hearing: false,
        }
    }

    /// The next `vad::CHUNK` samples and how likely they are speech.
    pub fn chunk(&mut self, chunk: &[f32], prob: f32, events: &mut Vec<Event>) {
        self.pos += chunk.len() as u64;
        let output = self.output();
        if self.drop_echo && !output && self.during_output && self.segmenter.in_speech() {
            self.segmenter.discard();
            self.during_output = false;
        }
        self.segmenter.push(chunk, prob, &mut self.outs);
        self.drain_outs(events);
        self.during_output |= self.segmenter.in_speech() && output;
        self.tell_hearing(events);
    }

    fn finish(&mut self, events: &mut Vec<Event>) {
        self.segmenter.finish(&mut self.outs);
        self.drain_outs(events);
        self.tell_hearing(events);
    }

    fn tell_hearing(&mut self, events: &mut Vec<Event>) {
        let hearing = self.segmenter.in_speech();
        if hearing != self.hearing {
            self.hearing = hearing;
            events.push(Event::Hearing(hearing));
        }
    }

    fn drain_outs(&mut self, events: &mut Vec<Event>) {
        let mut outs = std::mem::take(&mut self.outs);
        // A finished turn at a pause adds a `Done` to `self.outs`, handled in the next round.
        while !outs.is_empty() {
            for out in outs.drain(..) {
                self.handle(out, events);
            }
            std::mem::swap(&mut outs, &mut self.outs);
        }
        self.outs = outs;
    }

    fn handle(&mut self, out: SegOut, events: &mut Vec<Event>) {
        match out {
            SegOut::Start { at } => {
                events.push(Event::SpeechStart { at_ms: ms(at) });
                self.during_output = self.output();
                if self.during_output {
                    events.push(Event::BargeIn { at_ms: ms(at) });
                }
            }
            SegOut::Done { start, pcm, forced } => {
                let mut seg = self.segment(start, pcm, forced);
                seg.turn_complete = std::mem::take(&mut self.turn_ended);
                seg.silence_ms = ms(self.pos).saturating_sub(seg.end_ms);
                events.push(Event::Segment(seg));
                self.next_id += 1;
            }
            SegOut::Pause { start, pcm } => {
                let over = self.turn_over(&pcm);
                events.push(Event::Pause(self.segment(start, pcm, false)));
                if over {
                    self.turn_ended = true;
                    self.segmenter.finish(&mut self.outs);
                }
            }
            SegOut::Resume => events.push(Event::Resume),
        }
    }

    /// Smart Turn's verdict on the speech so far; false without the model and for likely echo of the output.
    fn turn_over(&mut self, pcm: &[f32]) -> bool {
        let Some(model) = &mut self.turn else { return false };
        if self.drop_echo && self.during_output {
            return false;
        }
        match model.complete(pcm) {
            Ok(p) => p >= turn::COMPLETE,
            Err(e) => {
                eprintln!("llm_pal: {e}");
                false
            }
        }
    }
}

impl Speech {
    /// True while output plays and for `ECHO_MS` after.
    fn output(&mut self) -> bool {
        if self.voice_active {
            self.output_until = self.pos + ECHO_MS * TARGET_RATE as u64 / 1000;
        }
        self.pos < self.output_until
    }

    fn segment(&self, start: u64, pcm: Vec<f32>, forced_split: bool) -> Segment {
        Segment {
            id: self.next_id,
            start_ms: ms(start),
            end_ms: ms(start + pcm.len() as u64),
            forced_split,
            during_output: self.during_output,
            turn_complete: false,
            silence_ms: 0,
            features: prosody::analyze(&pcm),
            pcm,
        }
    }
}
