use super::{In, Out, Standard};
use crate::Result;
use crate::modules::{Context, Module, llm, memory};
use crate::transport::{End, Message, Request, Role, Token};

/// Without a character: the model gets what was said and nothing else. No greeting, no fixed replies, no reading ahead.
pub struct Plain;

impl Module for Plain {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Greet { turn } => cx.send(Out::Tts(Token::last(&turn, 0, End::Complete, ""))),
            In::FromMemory(memory::Out::Request { request, history }) => {
                let turns = history.into_iter();
                let mut messages: Vec<_> = turns
                    .flat_map(|(line, reply)| [Message::new(Role::User, line), Message::new(Role::Assistant, reply)])
                    .collect();
                match request {
                    Request::Prefill => cx.send(Out::Llm(llm::In::Prefill { messages })),
                    Request::ReadAhead { .. } => Ok(()),
                    Request::Reply { turn, line, .. } => {
                        messages.push(Message::new(Role::User, line));
                        cx.send(Out::Llm(llm::In::Reply { turn, messages }))
                    }
                }
            }
            input => Standard.handle(input, cx),
        }
    }
}
