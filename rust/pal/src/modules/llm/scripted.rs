//! Answers from a list, in place of a model.

use std::collections::VecDeque;

use super::{In, Out};
use crate::modules::{Context, Module};
use crate::transport::{End, Token};
use crate::{Error, Result};

/// One reply per request, word by word; an empty one is silence, one request too many fails.
pub struct Scripted {
    replies: VecDeque<String>,
}

impl Scripted {
    pub fn new(replies: Vec<String>) -> Self {
        Self { replies: replies.into() }
    }
}

impl Module for Scripted {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        let turn = match input {
            In::Prefill { .. } | In::ReadAhead { .. } => return cx.send(Out::Prefilled),
            In::Reply { turn, .. } => turn,
        };
        let reply = self.replies.pop_front().ok_or_else(|| Error::Llm("the script has no reply left".into()))?;
        let mut index = 0;
        for piece in reply.split_inclusive(' ') {
            cx.send(Out::Token(Token::piece(&turn, index, piece)))?;
            index += 1;
        }
        cx.send(Out::Token(Token::last(&turn, index, End::Complete, "")))
    }
}
