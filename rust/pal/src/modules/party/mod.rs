//! Party mode: Pal hears the whole room and speaks only when he is meant, or once the talk stops.
//!
//! ```text
//! Heard ──► ForPal or Overheard         on the way of every transcript
//! what the conversation does ──► rules.rs ──► Quiet once the room is silent after talk
//! ```

mod rules;
mod wire;

pub use rules::Party;

use std::time::Duration;

use super::{Context, Module};
use crate::Result;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum In {
    /// The transcript of the speech `id`: is it meant for Pal?
    Heard { id: u64, text: String },
    /// Someone began to speak so long ago; the news may have waited for a transcript.
    SpeechStarted { ms_ago: u64 },
    /// Whether someone speaks.
    Hearing { active: bool },
    /// Whether Pal's voice is heard.
    Voice { active: bool },
    /// A line that wasn't for Pal is over: it belongs to the talk.
    Overheard { text: String },
    /// Pal answers; the talk before needs no remark.
    Answered,
    /// Pal's reply is complete; its voice may still be heard.
    Replied { question: bool, voice_active: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    /// The line calls Pal, asks for a joke or answers his question; also a transcript without words.
    ForPal {
        id: u64,
        text: String,
    },
    Overheard {
        id: u64,
        text: String,
    },
    /// The room is quiet after this talk; `prompt` asks the model for a remark. Comes again until `Answered`.
    Quiet {
        talk: Vec<String>,
        prompt: String,
    },
}

impl Module for Party {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        let now = cx.now();
        match input {
            In::Heard { id, text } if text.is_empty() || self.addressed(&text) => {
                return cx.send(Out::ForPal { id, text });
            }
            In::Heard { id, text } => {
                self.last_speech = now;
                return cx.send(Out::Overheard { id, text });
            }
            In::SpeechStarted { ms_ago } => {
                self.speech(now.checked_sub(Duration::from_millis(ms_ago)).unwrap_or(now));
            }
            In::Hearing { active } => self.hearing = active,
            In::Voice { active } => self.voice(active, now),
            In::Overheard { text } => self.overhear(text, now),
            In::Answered => self.forget(),
            In::Replied { question, voice_active } => self.replied(question, voice_active, now),
        }
        Ok(())
    }

    fn tick(&mut self, cx: &Context<Out>) -> Result<()> {
        let Some(talk) = self.quiet(cx.now()) else { return Ok(()) };
        cx.send(Out::Quiet { prompt: self.prompt(&talk), talk })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_new_transcript_starts_the_silence_again_before_it_counts_as_talk() {
        let mut party = Party::new(vec!["kitt".into()], "Say something about {talk}.");
        let (begin, out) = (Instant::now(), RefCell::new(Vec::new()));
        let send = |o| {
            out.borrow_mut().push(o);
            Ok(())
        };
        let late = Context::new(begin + Duration::from_secs(60), &send);
        party.handle(In::Overheard { text: "Prost!".into() }, &Context::new(begin, &send)).unwrap();
        party.handle(In::Heard { id: 1, text: "Das Essen ist gut.".into() }, &late).unwrap();
        party.tick(&late).unwrap();
        assert_eq!(out.take(), [Out::Overheard { id: 1, text: "Das Essen ist gut.".into() }]);
    }

    #[test]
    fn an_answer_counts_from_when_it_began_not_from_when_it_was_reported() {
        for (ms_ago, for_pal) in [(1000, true), (0, false)] {
            let mut party = Party::new(vec!["kitt".into()], "Say something about {talk}.");
            let (begin, out) = (Instant::now(), RefCell::new(Vec::new()));
            let send = |o| {
                out.borrow_mut().push(o);
                Ok(())
            };
            let late = Context::new(begin + Duration::from_millis(8500), &send);
            party.handle(In::Replied { question: true, voice_active: false }, &Context::new(begin, &send)).unwrap();
            party.handle(In::SpeechStarted { ms_ago }, &late).unwrap();
            party.handle(In::Heard { id: 1, text: "Ja, gerne.".into() }, &late).unwrap();
            assert_eq!(matches!(out.take()[..], [Out::ForPal { id: 1, .. }]), for_pal, "{ms_ago} ms ago");
        }
    }
}
