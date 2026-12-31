//! Answers from a list, in place of speech recognition.

use std::collections::VecDeque;

use super::{In, Out};
use crate::modules::{Context, Module};
use crate::{Error, Result};

/// One answer per request; an empty one is silence, one request too many fails.
#[derive(Default)]
pub struct Scripted {
    answers: VecDeque<String>,
}

impl Scripted {
    pub fn new(answers: Vec<String>) -> Self {
        Self { answers: answers.into() }
    }
}

impl Module for Scripted {
    type In = In;
    type Out = Out;

    fn handle(&mut self, In::Transcribe { id, .. }: In, cx: &Context<Out>) -> Result<()> {
        let text = self.answers.pop_front().ok_or_else(|| Error::Stt("the script has no answer left".into()))?;
        cx.send(Out::Transcribed { id, text })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Instant;

    use super::*;

    #[test]
    fn each_request_gets_the_next_answer_until_the_script_ends() {
        let mut stt = Scripted::new(vec!["Hallo.".into(), String::new()]);
        let out = RefCell::new(Vec::new());
        let send = |answer| {
            out.borrow_mut().push(answer);
            Ok(())
        };
        let mut ask = |id| stt.handle(In::Transcribe { id, pcm: Vec::new() }, &Context::new(Instant::now(), &send));
        assert!(ask(7).is_ok() && ask(8).is_ok() && ask(9).is_err());
        let answer = |id, text: &str| Out::Transcribed { id, text: text.into() };
        assert_eq!(*out.borrow(), [answer(7, "Hallo."), answer(8, "")]);
    }
}
