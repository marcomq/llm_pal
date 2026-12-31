//! Barge-in: speech during Pal's output pauses its voice. Words end the reply and cut it in the history to what
//! was heard; no words within `RESUME_AFTER` let the voice go on.

use std::time::Duration;

use super::{AgentEvent, Conversation};
use crate::transport::turn_id;

/// Quiet after a barge-in with no words heard, after which Pal's paused voice goes on. Longer than the segmenter's
/// `end_silence_ms`, so a segment of real speech arrives first.
pub(super) const RESUME_AFTER: Duration = Duration::from_millis(1200);

impl Conversation {
    pub(super) fn pause_for_barge_in(&mut self) {
        if self.barge.replace(None).is_none()
            && let Err(e) = self.transport.pause()
        {
            eprintln!("llm_pal: {e}");
        }
    }

    /// Speech starts over Pal's voice. The microphone says so itself (`BargeIn`), unless it hasn't learned yet that Pal
    /// speaks.
    pub(super) fn starts_barge_in(&self) -> bool {
        self.cfg.barge_in && self.speaking()
    }

    /// Lets Pal's paused voice go on after a barge-in with no words.
    pub(super) fn resume_barged(&mut self) {
        if self.barge.take().is_some()
            && let Err(e) = self.transport.resume()
        {
            eprintln!("llm_pal: {e}");
        }
    }

    pub(super) fn resume_if_quiet(&mut self) {
        let (now, hearing) = (self.now(), self.hearing);
        let Some(quiet_since) = &mut self.barge else { return };
        if hearing {
            *quiet_since = None;
        } else if now.duration_since(*quiet_since.get_or_insert(now)) >= RESUME_AFTER {
            self.resume_barged();
            eprintln!("llm_pal: no words after the barge-in, going on");
        }
    }

    /// Words after a barge-in: the last reply stops, and the history keeps only what was heard of it.
    pub(super) fn interrupt_last_reply(&mut self) {
        self.greeting = false;
        let said = self.last_reply.take().unwrap_or_default();
        let turn = turn_id(self.turns);
        let heard = if self.heard.0 == turn { self.heard.1.min(said.len()) } else { 0 };
        self.interrupt(&turn);
        if heard < said.len()
            && let Err(e) = self.transport.cut(&turn, &said[..heard].join(" "))
        {
            eprintln!("llm_pal: {e}");
        }
        self.send(AgentEvent::Interrupted);
    }
}
