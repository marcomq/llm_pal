//! The loudspeaker. `handle` never waits: what the device's queue can't take yet stays here until the next tick.

use std::collections::VecDeque;

use super::{In, Out, Play, Stopped};
use crate::Result;
use crate::audio_device::{Playback, resample_linear};
use crate::modules::{Context, Module};

pub struct Speaker {
    playback: Playback,
    sentences: VecDeque<Sentence>,
    stopped: Stopped,
    last_turn: Option<u64>,
}

/// A sentence that hasn't ended yet. Positions count the samples ever given to the device.
struct Sentence {
    turn: u64,
    sentence: u64,
    /// At the device's rate, not yet given to it.
    waiting: VecDeque<f32>,
    complete: bool,
    from: Option<u64>,
    to: u64,
    started: bool,
}

impl Speaker {
    pub fn new(playback: Playback) -> Self {
        Self { playback, sentences: VecDeque::new(), stopped: Stopped::default(), last_turn: None }
    }

    fn queue(&mut self, piece: Play) {
        let samples = resample_linear(&piece.pcm, piece.rate, self.playback.sample_rate);
        let known = self.sentences.back().is_some_and(|s| (s.turn, s.sentence) == (piece.turn, piece.sentence));
        if !known {
            self.sentences.push_back(Sentence {
                turn: piece.turn,
                sentence: piece.sentence,
                waiting: VecDeque::new(),
                complete: false,
                from: None,
                to: 0,
                started: false,
            });
        }
        let sentence = self.sentences.back_mut().expect("just added");
        sentence.waiting.extend(samples);
        sentence.complete |= piece.end;
    }

    /// Gives the device what it can take. After a stop it first has to drop the old sound.
    fn feed(&mut self) {
        if self.playback.state.flushing() {
            return;
        }
        for s in &mut self.sentences {
            if s.from.is_none() {
                s.to = self.playback.state.written();
                s.from = Some(s.to);
            }
            let given = self.playback.offer(s.waiting.make_contiguous());
            s.waiting.drain(..given);
            s.to += given as u64;
            if !s.waiting.is_empty() {
                return;
            }
        }
        // Nothing more for now: the end of a sentence plays without waiting for more sound.
        self.playback.set_draining(self.sentences.back().is_none_or(|s| s.complete));
    }

    fn report(&mut self, cx: &Context<Out>) -> Result<()> {
        let taken = self.playback.state.taken();
        while let Some(s) = self.sentences.front_mut() {
            let (turn, sentence) = (s.turn, s.sentence);
            let Some(from) = s.from else { break };
            let ended = s.complete && s.waiting.is_empty() && taken >= s.to;
            let silent = s.to == from;
            if !s.started && (taken > from || ended) {
                s.started = true;
                let audible_at = (!silent).then(|| self.playback.state.take_start().unwrap_or_else(|| cx.now()));
                cx.send(Out::SentenceStarted { turn, sentence, audible_at })?;
            }
            if !ended {
                break;
            }
            self.sentences.pop_front();
            cx.send(Out::SentenceEnded { turn, sentence })?;
        }
        Ok(())
    }
}

impl Module for Speaker {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        self.report(cx)?;
        match input {
            In::Play(piece) if self.stopped.has(piece.turn) => {}
            In::Play(piece) => {
                // A start the device noted before belongs to an earlier turn.
                if self.last_turn.replace(piece.turn) != Some(piece.turn) {
                    self.playback.state.take_start();
                }
                self.queue(piece);
                self.feed();
            }
            In::Pause => self.playback.state.pause(),
            In::Resume => self.playback.state.resume(),
            In::Stop { turn } => {
                self.stopped.stop(turn);
                if self.sentences.iter().any(|s| self.stopped.has(s.turn)) {
                    self.sentences.clear();
                    self.playback.state.stop();
                } else {
                    self.playback.state.resume();
                }
            }
        }
        Ok(())
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        self.feed();
        self.report(cx)
    }
}
