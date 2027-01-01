//! When Pal is meant, and when the room has gone quiet.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::think::language::tokens;

/// How long the room must be quiet after talk before Pal says something.
const SILENCE: Duration = Duration::from_secs(5);
/// Lines of the room's talk a remark can be about.
const KEPT_LINES: usize = 6;
/// How long after Pal's question speech may begin and count as the answer, without his name.
const ANSWER_WINDOW: Duration = Duration::from_secs(8);
/// Speech that begins this soon after his voice stopped may still be its echo.
const ECHO_TAIL: Duration = Duration::from_millis(150);

pub struct Party {
    /// His names and what asks for a joke.
    call_words: Vec<String>,
    silence_prompt: String,
    /// Transcripts not meant for Pal since he last spoke.
    talk: VecDeque<String>,
    last_speech: Instant,
    /// When Pal's last reply, a question, ended.
    question: Option<Instant>,
    /// The voice of that reply has stopped; a later stop belongs to another reply.
    voice_over: bool,
    /// The current speech began in time to answer that question.
    answering: bool,
    /// Whether someone speaks.
    hearing: bool,
    speaking: bool,
}

impl Party {
    /// A line with one of `call_words` is for Pal; `silence_prompt` asks for a remark on `{talk}`.
    pub fn new(call_words: Vec<String>, silence_prompt: &str) -> Self {
        Self {
            call_words,
            silence_prompt: silence_prompt.to_string(),
            talk: VecDeque::new(),
            last_speech: Instant::now(),
            question: None,
            voice_over: false,
            answering: false,
            hearing: false,
            speaking: false,
        }
    }

    /// A transcript arrived: true if it is for Pal, also if it has no words.
    pub fn heard(&mut self, text: &str, now: Instant) -> bool {
        let for_pal = text.is_empty() || self.addressed(text);
        if !for_pal {
            self.last_speech = now;
        }
        for_pal
    }

    pub fn hearing(&mut self, active: bool) {
        self.hearing = active;
    }

    /// True if `text` is meant for Pal: it names him, or answers his question.
    fn addressed(&self, text: &str) -> bool {
        self.called(text) || self.answering
    }

    /// Pal's reply is complete. If its voice has already stopped, the time to answer starts now.
    pub fn replied(&mut self, question: bool, voice_active: bool, now: Instant) {
        self.question = question.then_some(now);
        self.voice_over = !voice_active;
        self.answering = false;
    }

    /// Whether Pal's voice is heard. Once it has stopped, the time to answer his question starts, once per question.
    pub fn voice(&mut self, active: bool, now: Instant) {
        self.speaking = active;
        if !active && let Some(at) = self.question.as_mut().filter(|_| !self.voice_over) {
            *at = now;
            self.voice_over = true;
        }
    }

    /// True if `text` names Pal or asks for a joke.
    fn called(&self, text: &str) -> bool {
        tokens(text).iter().any(|w| self.call_words.contains(w))
    }

    /// Someone began to speak at `began`; the silence starts again after it.
    pub fn speech(&mut self, began: Instant) {
        self.last_speech = self.last_speech.max(began);
        self.answering = self.voice_over
            && self.question.is_some_and(|at| (ECHO_TAIL..ANSWER_WINDOW).contains(&began.duration_since(at)));
    }

    /// A line that wasn't for Pal is over: it belongs to the talk.
    pub fn overhear(&mut self, text: String, now: Instant) {
        self.question = None;
        self.answering = false;
        self.talk.push_back(text);
        while self.talk.len() > KEPT_LINES {
            self.talk.pop_front();
        }
        self.last_speech = now;
    }

    /// Pal answered someone; the talk before it needs no remark.
    pub fn forget(&mut self) {
        self.talk.clear();
    }

    /// The talk a remark is due on, and the model's prompt for it, once the room is quiet.
    pub fn remark(&mut self, now: Instant) -> Option<(Vec<String>, String)> {
        let talk = self.quiet(now)?;
        let prompt = self.prompt(&talk);
        Some((talk, prompt))
    }

    /// The talk since Pal last spoke, once the room has been quiet for [`SILENCE`] after it. If Pal can't answer
    /// just then, it is given again after as long.
    fn quiet(&mut self, now: Instant) -> Option<Vec<String>> {
        if self.talk.is_empty() || self.hearing || self.speaking || now.duration_since(self.last_speech) < SILENCE {
            return None;
        }
        self.last_speech = now;
        Some(self.talk.iter().cloned().collect())
    }

    fn prompt(&self, talk: &[String]) -> String {
        let quoted: Vec<String> = talk.iter().map(|line| format!("\"{line}\"")).collect();
        self.silence_prompt.replace("{talk}", &quoted.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party() -> Party {
        Party::new(["kitt", "kit", "witz"].map(String::from).to_vec(), "Say something about {talk}.")
    }

    #[test]
    fn a_new_transcript_starts_the_silence_again_before_it_counts_as_talk() {
        let mut party = party();
        let begin = Instant::now();
        let late = begin + Duration::from_secs(60);
        party.overhear("Prost!".into(), begin);
        assert!(!party.heard("Das Essen ist gut.", late));
        assert_eq!(party.remark(late), None);
        assert!(party.heard("", late), "nobody has to decide about a transcript without words");
    }

    #[test]
    fn an_answer_counts_from_when_it_began_not_from_when_it_was_reported() {
        for (ms_ago, for_pal) in [(1000, true), (0, false)] {
            let mut party = party();
            let begin = Instant::now();
            let late = begin + Duration::from_millis(8500);
            party.replied(true, false, begin);
            party.speech(late - Duration::from_millis(ms_ago));
            assert_eq!(party.heard("Ja, gerne.", late), for_pal, "{ms_ago} ms ago");
        }
    }

    #[test]
    fn a_line_with_kitts_name_calls_him() {
        let party = party();
        assert!(party.called("Kitt, wie spät ist es?"));
        assert!(party.called("Hey Kit."));
        assert!(party.called("Erzähl einen Witz!"));
        assert!(!party.called("Wir brauchen noch Kittharz."));
    }

    #[test]
    fn speech_right_after_a_question_answers_it() {
        let mut party = party();
        let now = Instant::now();
        party.replied(true, true, now);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."), "over his voice");
        party.voice(false, now);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."), "may be the echo");
        party.question = party.question.map(|at| at - ECHO_TAIL);
        party.speech(now);
        assert!(party.addressed("Ja, gerne."));
        party.overhear("Das Essen ist gut.".into(), now);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."));
    }

    #[test]
    fn a_voice_that_stopped_before_the_reply_was_complete_opens_the_answer_window() {
        let mut party = party();
        let now = Instant::now();
        party.voice(false, now);
        party.replied(true, false, now);
        party.question = party.question.map(|at| at - ECHO_TAIL);
        party.speech(now);
        assert!(party.addressed("Ja, gerne."));
    }

    #[test]
    fn a_later_voice_stop_does_not_renew_an_old_question() {
        let mut party = party();
        let now = Instant::now();
        party.replied(true, true, now);
        party.voice(false, now);
        party.question = party.question.map(|at| at - ANSWER_WINDOW);
        party.voice(false, now);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."));
    }

    #[test]
    fn no_answer_without_a_question_or_after_the_window() {
        let mut party = party();
        let now = Instant::now();
        party.replied(false, true, now);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."));
        party.replied(true, true, now);
        party.voice(false, now);
        party.question = party.question.map(|at| at - ANSWER_WINDOW);
        party.speech(now);
        assert!(!party.addressed("Ja, gerne."));
        assert!(party.addressed("Kitt, ja."));
    }

    #[test]
    fn talk_is_given_after_the_silence_until_pal_answers() {
        let mut party = party();
        let now = Instant::now();
        assert_eq!(party.quiet(now), None);
        party.overhear("Das Essen ist gut.".into(), now);
        assert_eq!(party.quiet(now), None);
        let talk = Some(vec!["Das Essen ist gut.".to_string()]);
        let later = now + SILENCE;
        for still in [Party { hearing: true, ..self::party() }, Party { speaking: true, ..self::party() }] {
            let mut party = Party { talk: party.talk.clone(), last_speech: now, ..still };
            assert_eq!(party.quiet(later), None, "someone speaks");
        }
        assert_eq!(party.quiet(later), talk);
        assert_eq!(party.quiet(later), None);
        assert_eq!(party.quiet(later + SILENCE), talk, "nobody took it");
        party.forget();
        assert_eq!(party.quiet(later + 2 * SILENCE), None);
    }

    #[test]
    fn answering_someone_forgets_the_talk() {
        let mut party = party();
        let now = Instant::now();
        party.overhear("Nice music.".into(), now);
        party.forget();
        party.last_speech -= SILENCE;
        assert_eq!(party.quiet(now), None);
    }

    #[test]
    fn the_prompt_quotes_the_talk() {
        let party = party();
        let prompt = party.prompt(&["Nice music.".into(), "Who chose it?".into()]);
        assert!(prompt.contains("\"Nice music.\" \"Who chose it?\""));
    }
}
