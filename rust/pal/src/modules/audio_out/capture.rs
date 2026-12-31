//! Keeps the sound instead of playing it: tests without a device read what would have been heard.

use std::sync::{Arc, Mutex, PoisonError};

use super::{In, Out, Play, Stopped};
use crate::Result;
use crate::modules::{Context, Module};

/// Every sample plays at once, unless paused.
#[derive(Default)]
pub struct Capture {
    heard: Arc<Mutex<Vec<f32>>>,
    waiting: Vec<Play>,
    paused: bool,
    stopped: Stopped,
    /// The sentence that plays.
    started: Option<(u64, u64)>,
}

impl Capture {
    /// The samples played from now on.
    pub fn heard(&self) -> Arc<Mutex<Vec<f32>>> {
        self.heard.clone()
    }

    fn resume(&mut self, cx: &Context<Out>) -> Result<()> {
        self.paused = false;
        std::mem::take(&mut self.waiting).into_iter().try_for_each(|piece| self.play(piece, cx))
    }

    fn play(&mut self, piece: Play, cx: &Context<Out>) -> Result<()> {
        let Play { turn, sentence, pcm, end, .. } = piece;
        if self.started != Some((turn, sentence)) {
            self.started = Some((turn, sentence));
            cx.send(Out::SentenceStarted { turn, sentence, audible_at: None })?;
        }
        // Without a reader the sound would only pile up.
        if Arc::strong_count(&self.heard) > 1 {
            self.heard.lock().unwrap_or_else(PoisonError::into_inner).extend(pcm);
        }
        if end { cx.send(Out::SentenceEnded { turn, sentence }) } else { Ok(()) }
    }
}

impl Module for Capture {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Play(piece) if self.stopped.has(piece.turn) => {}
            In::Play(piece) if self.paused => self.waiting.push(piece),
            In::Play(piece) => self.play(piece, cx)?,
            In::Pause => self.paused = true,
            In::Resume => self.resume(cx)?,
            In::Stop { turn } => {
                self.stopped.stop(turn);
                self.waiting.retain(|piece| !self.stopped.has(piece.turn));
                self.resume(cx)?;
            }
        }
        Ok(())
    }
}
