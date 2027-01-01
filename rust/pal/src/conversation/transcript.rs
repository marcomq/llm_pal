//! Speech is transcribed by the module `stt`, which answers with a message: `transcribe` asks and says what to do
//! then, `transcript` does it. Until then the conversation stays in `Phase::Transcribing`, so everything else is
//! handled in the order it came.

use std::time::{Duration, Instant};

use super::turn::Turn;
use super::{Conversation, Phase};
use crate::modules::audio_in::event::{Event, Segment};
use crate::{Error, Result};

/// A transcript takes well under 1 s; after this long, speech recognition is stuck.
pub(super) const TRANSCRIPT_WAIT: Duration = Duration::from_secs(30);

/// So many inputs only wait if speech recognition can't keep up.
pub(super) const MAX_WAITING: usize = 256;

pub(super) struct Transcribing {
    id: u64,
    asked_at: Instant,
    /// When the speech was sent, as `Conversation::sent_at`.
    sent_at: Instant,
    then: Then,
}

/// What the transcript is for.
pub(super) enum Then {
    /// To answer it (turn.rs).
    Answer { seg: Segment, early: bool, t0: Instant },
    /// The user went on before the reply `t` was heard: words drop it (follow.rs).
    GoOn { t: Turn, event: Event },
    /// Speech after a barge-in over the reply `t`: words end it (follow.rs).
    Barged { t: Turn, seg: Segment, early: bool, t0: Instant },
}

impl Transcribing {
    /// The reply that runs meanwhile.
    pub(super) fn turn(&self) -> Option<&Turn> {
        match &self.then {
            Then::Answer { .. } => None,
            Then::GoOn { t, .. } | Then::Barged { t, .. } => Some(t),
        }
    }
}

impl Then {
    fn pcm(&self) -> &[f32] {
        match self {
            Then::Answer { seg, .. } | Then::Barged { seg, .. } => &seg.pcm,
            Then::GoOn { event: Event::Pause(seg) | Event::Segment(seg), .. } => &seg.pcm,
            Then::GoOn { .. } => &[],
        }
    }
}

impl Conversation {
    pub(super) fn transcribe(&mut self, then: Then) -> Phase {
        self.transcripts += 1;
        let (id, asked_at) = (self.transcripts, self.now());
        match self.transport.transcribe(id, then.pcm()) {
            Ok(()) => Phase::Transcribing(Transcribing { id, asked_at, sent_at: self.sent_at, then }),
            Err(e) => self.transcribed(then, Err(e.to_string()), true),
        }
    }

    /// Without transcripts Pal can't go on, as without a microphone: that ends the conversation.
    pub(super) fn check_transcription(&self) -> Result<()> {
        let Phase::Transcribing(speech) = &self.phase else { return Ok(()) };
        if self.now().saturating_duration_since(speech.asked_at) >= TRANSCRIPT_WAIT {
            return Err(Error::Stt("speech recognition doesn't answer".into()));
        }
        if self.waiting.len() >= MAX_WAITING {
            return Err(Error::Stt("speech recognition can't keep up".into()));
        }
        Ok(())
    }

    /// The transcript `id` arrived; one that isn't awaited is ignored.
    pub(super) fn transcript(&mut self, id: u64, text: std::result::Result<String, String>) {
        match std::mem::replace(&mut self.phase, Phase::Listening) {
            Phase::Transcribing(speech) if speech.id == id => {
                let now = self.now();
                let for_pal = match (&mut self.party, &text) {
                    (Some(party), Ok(text)) => party.heard(text, now),
                    _ => true,
                };
                self.sent_at = speech.sent_at;
                let phase = self.transcribed(speech.then, text, for_pal);
                self.enter(phase);
            }
            phase => self.phase = phase,
        }
    }

    fn transcribed(&mut self, then: Then, text: std::result::Result<String, String>, for_pal: bool) -> Phase {
        let text = text.unwrap_or_else(|e| {
            eprintln!("llm_pal: {e}");
            String::new()
        });
        match then {
            Then::Answer { seg, early, t0 } => {
                let answers = self.asked(self.last_reply.as_deref());
                let words = self.words(&seg, early, text, for_pal, answers);
                self.turn_heard(seg, early, t0, words)
            }
            Then::GoOn { t, event } => self.went_on(t, event, &text),
            Then::Barged { t, seg, early, t0 } => {
                let answers = self.asked(Some(&t.spoken));
                match self.words(&seg, early, text, for_pal, answers) {
                    Some(words) => self.barged_with(t, seg, early, t0, words),
                    None => Phase::Replying(t),
                }
            }
        }
    }
}
