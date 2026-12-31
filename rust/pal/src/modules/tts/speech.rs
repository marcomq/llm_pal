//! Tokens → sentences → voice, with the gate that holds a reply until the user has really finished.

use std::time::Instant;

use super::sentences::Sentences;
use super::{In, Out, Voice, numbers};
use crate::modules::{Context, Module};
use crate::think::language::Language;
use crate::transport::messages::turn_number;
use crate::transport::{End, Token};
use crate::{Error, Result};

/// Numbers as words, and words the voice reads wrong respelled.
fn pronounced(text: &str, language: Language) -> String {
    let text = numbers::spell(text, language);
    language.profile().pronunciations.iter().fold(text, |t, (word, spoken)| t.replace(word, spoken))
}

/// Cuts the tokens of the current turn into sentences.
pub struct Split {
    language: Language,
    sentences: Sentences,
    turn: String,
}

impl Split {
    pub fn new(language: Language) -> Self {
        Self { language, sentences: Sentences::new(language), turn: String::new() }
    }

    /// The sentences `token` completed; `begun` is called for the first token of a turn. A cancelled turn ends without its last sentence, which is dropped here.
    pub fn sentences(&mut self, token: &Token, begun: impl FnOnce(Instant)) -> Vec<String> {
        if token.turn != self.turn {
            self.sentences = Sentences::new(self.language);
            self.turn = token.turn.clone();
            begun(Instant::now());
        }
        match token.end {
            Some(End::Complete) => self.sentences.finish().into_iter().collect(),
            Some(_) => Vec::new(),
            None => self.sentences.push(&token.text),
        }
    }
}

/// A reply to a pause, kept until the segment ends.
struct Held {
    turn: String,
    sentences: Vec<String>,
    done: bool,
}

pub struct Speech {
    voice: Voice,
    language: Language,
    split: Split,
    held: Option<Held>,
    /// The voice's thread is gone: nothing is said or done any more, each sentence reports `Failed`.
    broken: bool,
    /// Sentences so far, through all turns.
    sentences: u64,
}

impl Module for Speech {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Token(token) => return self.token(token, cx),
            In::Hold { turn } => self.held = Some(Held { turn, sentences: Vec::new(), done: false }),
            In::Release { turn } => return self.release(&turn, cx),
            In::Discard { turn } => {
                self.held.take_if(|held| held.turn == turn);
            }
            In::Stop { .. } => self.voice.stop(),
        }
        Ok(())
    }
}

impl Speech {
    pub fn new(voice: Voice, language: Language) -> Self {
        Self { voice, language, split: Split::new(language), held: None, broken: false, sentences: 0 }
    }

    fn release(&mut self, turn: &str, cx: &Context<Out>) -> Result<()> {
        let Some(held) = self.held.take_if(|held| held.turn == turn) else { return Ok(()) };
        for sentence in held.sentences {
            self.say(turn, sentence, cx)?;
        }
        if held.done { self.done(turn, cx) } else { Ok(()) }
    }

    fn token(&mut self, token: Token, cx: &Context<Out>) -> Result<()> {
        let mut begun = None;
        let sentences = self.split.sentences(&token, |at| begun = Some(at));
        let Token { turn, end, text, .. } = token;
        if let Some(at) = begun {
            cx.send(Out::Begun { turn: turn.clone(), at })?;
        }
        let sentences = if cx.cancelled() { Vec::new() } else { sentences };
        if end == Some(End::Failed) {
            self.held.take_if(|held| held.turn == turn);
            return cx.send(Out::Failed { turn, error: text });
        }
        let complete = end == Some(End::Complete);
        if let Some(held) = self.held.as_mut().filter(|held| held.turn == turn) {
            held.sentences.extend(sentences);
            held.done |= complete;
            return Ok(());
        }
        for sentence in sentences {
            self.say(&turn, sentence, cx)?;
        }
        if complete { self.done(&turn, cx) } else { Ok(()) }
    }

    fn done(&self, turn: &str, cx: &Context<Out>) -> Result<()> {
        if self.broken { Ok(()) } else { cx.send(Out::Done { turn: turn.to_string() }) }
    }

    /// `Said` goes first: what the playback reports of this sentence must reach the conversation after it.
    fn say(&mut self, turn: &str, text: String, cx: &Context<Out>) -> Result<()> {
        let spoken = pronounced(&text, self.language);
        self.sentences += 1;
        let sentence = self.sentences;
        cx.send(Out::Said { turn: turn.to_string(), sentence, text, at: Instant::now() })?;
        let queued = turn_number(turn)
            .ok_or_else(|| Error::Tts(format!("no turn '{turn}'")))
            .and_then(|turn| self.voice.say(turn, sentence, &spoken));
        if let Err(e) = queued {
            self.broken = true;
            cx.send(Out::Failed { turn: turn.to_string(), error: e.to_string() })?;
            cx.send(Out::Unspoken { turn: turn.to_string(), sentence })?;
        }
        Ok(())
    }
}
