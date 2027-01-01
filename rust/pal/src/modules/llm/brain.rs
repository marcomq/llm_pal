//! Pal's own choice of who replies: the server if there is one, else the local model, which also steps in if the server
//! fails before any text.

use super::model::Model;
use super::server::Server;
use super::{In, Out};
use crate::modules::{Context, Module};
use crate::transport::{End, Token};
use crate::{Error, Result};

pub struct Brain {
    model: Option<Model>,
    server: Option<Server>,
}

impl Brain {
    /// With a `server`, `model` is only its fallback.
    pub fn new(model: Option<Model>, server: Option<Server>) -> Self {
        Self { model, server }
    }

    fn read(&self, messages: Vec<super::Message>, mark: Option<usize>, cx: &Context<Out>) -> Result<()> {
        // The server keeps no cache; a fallback model reads everything on its first turn instead.
        if let (None, Some(model)) = (&self.server, &self.model) {
            model.prefill(messages, mark, &|| cx.cancelled())?;
        }
        cx.send(Out::Prefilled)
    }
}

impl Module for Brain {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        let (turn, messages) = match input {
            In::Prefill { messages } => return self.read(messages, None, cx),
            In::ReadAhead { messages, mark, .. } => return self.read(messages, Some(mark), cx),
            In::Reply { turn, messages } => (turn, messages),
        };
        if let Some(server) = &mut self.server {
            let last = server.reply(&turn, &messages, cx)?;
            if self.model.is_none() || !unanswered(&last) || cx.cancelled() {
                return cx.send(Out::Token(last));
            }
            eprintln!("llm_pal: {turn}: {}; the local model answers", last.text);
        }
        match &self.model {
            Some(model) => model.reply(&turn, messages, cx),
            None => Err(Error::Llm("no model".into())),
        }
    }
}

/// The server failed before any text, so the model may answer instead: after some text it would say things twice.
fn unanswered(last: &Token) -> bool {
    last.end == Some(End::Failed) && last.index == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_failure_before_any_text_is_answered_by_the_model() {
        assert!(unanswered(&Token::last("turn-1", 0, End::Failed, "no server")));
        assert!(!unanswered(&Token::last("turn-1", 2, End::Failed, "connection lost")));
        assert!(!unanswered(&Token::last("turn-1", 0, End::Cancelled, "")));
        assert!(!unanswered(&Token::last("turn-1", 0, End::Complete, "")), "silence is an answer");
    }
}
