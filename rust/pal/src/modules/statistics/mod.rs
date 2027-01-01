//! An observer: counts what happened in a run and logs one line when the run ends. A new observer is a copy of this
//! folder with a line in `app/profile.rs` and one in `app/load.rs`.

#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::fmt;

use super::{Context, Module};
use crate::Result;
use crate::transport::{Fact, Happened, ReplyEnd};

#[derive(Debug, Default, PartialEq)]
pub struct Statistics {
    replies: u64,
    complete: u64,
    stopped: u64,
    dropped: u64,
    failed: u64,
    interruptions: u64,
    voice_failures: u64,
    ignored: u64,
    /// The number of the last fact, and how many before it never came.
    last: u64,
    missed: u64,
}

impl Module for Statistics {
    type In = Fact;
    type Out = Infallible;

    fn handle(&mut self, Fact { number, what, .. }: Fact, _: &Context<Infallible>) -> Result<()> {
        self.missed += number.saturating_sub(self.last + 1);
        self.last = number;
        match what {
            Happened::ReplyStarted { .. } => self.replies += 1,
            Happened::ReplyEnded { how: ReplyEnd::Complete, .. } => self.complete += 1,
            Happened::ReplyEnded { how: ReplyEnd::Stopped, .. } => self.stopped += 1,
            Happened::ReplyEnded { how: ReplyEnd::Dropped, .. } => self.dropped += 1,
            Happened::ReplyEnded { how: ReplyEnd::Failed, .. } => self.failed += 1,
            Happened::Interrupted { .. } => self.interruptions += 1,
            Happened::VoiceFailed { .. } => self.voice_failures += 1,
            Happened::Ignored => self.ignored += 1,
            Happened::SpeechStarted | Happened::TranscriptReady { .. } => {}
        }
        Ok(())
    }
}

impl fmt::Display for Statistics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            replies, complete, stopped, dropped, failed, interruptions, voice_failures, ignored, missed, ..
        } = self;
        write!(f, "{replies} replies: {complete} complete, {stopped} stopped, {dropped} dropped, {failed} failed; ")?;
        write!(
            f,
            "{interruptions} interruptions, {voice_failures} sentences without voice, {ignored} times speech ignored"
        )?;
        if *missed > 0 { write!(f, "; incomplete, {missed} facts missed") } else { Ok(()) }
    }
}

/// The run is over.
impl Drop for Statistics {
    fn drop(&mut self) {
        eprintln!("llm_pal: statistics, best effort: {self}");
    }
}
