//! Barge-in: speech during Pal's output pauses its voice. Words end the reply and cut it in the history to what
//! was heard; no words within `RESUME_AFTER`, or only a "mhm", let the voice go on.

use std::time::Duration;

use super::{AgentEvent, Conversation, TRACE};
use crate::modules::audio_in::event::Segment;
use crate::think::language::{Language, tokens};
use crate::transport::{Happened, turn_id};

/// Quiet after a barge-in with no words heard, after which Pal's paused voice goes on. Longer than the segmenter's
/// `end_silence_ms`, so a segment of real speech arrives first.
pub(super) const RESUME_AFTER: Duration = Duration::from_millis(1200);

/// Longer speech than this says more than "mhm", whatever was understood; it includes the silence around it.
const LISTENING_MS: u64 = 2500;

/// Someone who hears Pal says that they are listening, such as "mhm" or "ah, okay": nothing to answer.
pub(super) fn only_listens(text: &str, seg: &Segment, language: Language) -> bool {
    /// The words consist of nothing but `phrases` and hums.
    fn only(words: &[String], phrases: &[&str]) -> bool {
        let hum = |word: &String| word.chars().all(|c| matches!(c, 'h' | 'm'));
        words.is_empty()
            || (hum(&words[0]) && only(&words[1..], phrases))
            || phrases.iter().any(|phrase| {
                let count = phrase.split(' ').count();
                words.len() >= count && words[..count].join(" ") == *phrase && only(&words[count..], phrases)
            })
    }
    let words = tokens(text);
    let short = seg.end_ms.saturating_sub(seg.start_ms) <= LISTENING_MS;
    short && !words.is_empty() && !text.contains('?') && only(&words, language.profile().listening)
}

impl Conversation {
    /// One of the last two sentences heard of a reply asks something; without a reply, that isn't known.
    pub(super) fn asked(&self, said: Option<&[String]>) -> bool {
        let Some(said) = said else { return true };
        let heard = if self.heard.0 == turn_id(self.turns) { self.heard.1.min(said.len()) } else { 0 };
        said[..heard].iter().rev().take(2).any(|sentence| sentence.trim_end().ends_with('?'))
    }

    pub(super) fn pause_for_barge_in(&mut self) {
        if self.barge.replace(None).is_some() {
            return;
        }
        self.trace("voice paused: the user speaks");
        if let Err(e) = self.transport.pause() {
            eprintln!("llm_pal: {e}");
        }
    }

    /// Speech starts over Pal's voice. The microphone says so itself (`BargeIn`), unless it hasn't learned yet that Pal
    /// speaks.
    pub(super) fn starts_barge_in(&self) -> bool {
        self.cfg.barge_in && self.speaking()
    }

    /// Lets Pal's paused voice go on after a barge-in with no words.
    pub(super) fn resume_barged(&mut self, why: &'static str) {
        if self.barge.take().is_none() {
            return;
        }
        self.trace(why);
        if let Err(e) = self.transport.resume() {
            eprintln!("llm_pal: {e}");
        }
    }

    pub(super) fn resume_if_quiet(&mut self) {
        let (now, hearing) = (self.now(), self.hearing);
        let Some(quiet_since) = &mut self.barge else { return };
        if hearing {
            *quiet_since = None;
        } else if now.duration_since(*quiet_since.get_or_insert(now)) >= RESUME_AFTER {
            self.resume_barged("voice goes on: quiet after the barge-in");
        }
    }

    /// Words after a barge-in: the last reply stops, and the history keeps only what was heard of it.
    pub(super) fn interrupt_last_reply(&mut self) {
        // A greeting of which nothing was said yet: for the UI there is nothing to interrupt.
        let unsaid = std::mem::take(&mut self.greeting) && !self.speaking();
        let said = self.last_reply.take().unwrap_or_default();
        let turn = turn_id(self.turns);
        let heard = if self.heard.0 == turn { self.heard.1.min(said.len()) } else { 0 };
        tracing::debug!(target: TRACE, turn = self.turns, heard, of = said.len(), "interrupted");
        self.interrupt(&turn);
        if heard < said.len()
            && let Err(e) = self.transport.cut(&turn, &said[..heard].join(" "))
        {
            eprintln!("llm_pal: {e}");
        }
        if self.heard.0 == turn {
            self.tell(Happened::Interrupted { turn: self.turns });
        }
        if !unsaid {
            self.send(AgentEvent::Interrupted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::audio_in::event::Features;

    fn listens(text: &str, ms: u64, language: Language) -> bool {
        let seg = Segment {
            id: 1,
            start_ms: 0,
            end_ms: ms,
            forced_split: false,
            during_output: true,
            turn_complete: true,
            silence_ms: 0,
            features: Features::default(),
            pcm: Vec::new(),
        };
        only_listens(text, &seg, language)
    }

    /// As Parakeet writes them, German ones often in English.
    #[test]
    fn a_sound_of_listening_is_told_from_words() {
        let de = Language::German;
        for text in
            ["Mm-hmm.", "Hm.", "H M", "Uh-huh.", "Yeah, yeah.", "Ah, okay.", "Ach so.", "Ja, genau.", "Ich verstehe."]
        {
            assert!(listens(text, 1500, de), "{text}");
        }
        for text in ["", "Stopp.", "Nein.", "Ja?", "Hm?", "Ja, aber warum.", "So.", "Okay, danke, das reicht."] {
            assert!(!listens(text, 1500, de), "{text}");
        }
        assert!(!listens("Ja.", 4000, de), "more was said than understood");
        assert!(listens("I see.", 1500, Language::English));
        assert!(!listens("I see.", 1500, de));
    }
}
