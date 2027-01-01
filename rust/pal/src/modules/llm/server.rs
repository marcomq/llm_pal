//! A reply server behind mq-bridge.

use mq_bridge::models::Endpoint;
use mq_bridge::{CanonicalMessage, StreamCaller, StreamToken};
use tokio::runtime::Handle;
use tokio::time::timeout;

use super::remote_llm::RemoteConfig;
use super::{CANCEL_POLL, Message, Out};
use crate::modules::Context;
use crate::transport::{CAPACITY, End, Token, trace_received};
use crate::{Error, Result};

/// The server's tokens, on their way back to `Server::reply`.
pub const SERVER_TOKENS: &str = "pal.llm.tokens";
pub const SERVER_CANCEL: &str = "pal.llm.cancel";

/// A reply server behind mq-bridge: its tokens come back on `SERVER_TOKENS`.
pub struct Server {
    config: RemoteConfig,
    call: StreamCaller,
    runtime: Handle,
}

impl Server {
    pub async fn start(config: RemoteConfig) -> Result<Self> {
        let tokens = Endpoint::new_memory(SERVER_TOKENS, CAPACITY);
        let endpoint = config.endpoint(&tokens, &Endpoint::new_memory(SERVER_CANCEL, CAPACITY))?;
        let call = StreamCaller::new("pal_llm_server", endpoint).await.map_err(|e| Error::Llm(format!("{e:#}")))?;
        Ok(Self { call, config, runtime: Handle::current() })
    }

    /// Asks for a reply and passes its text on; returns the last token, which says how the reply ended.
    pub(super) fn reply(&mut self, turn: &str, messages: &[Message], cx: &Context<Out>) -> Result<Token> {
        let request = CanonicalMessage::from(self.config.payload(messages));
        let mut reply =
            self.runtime.block_on(self.call.start(turn, request)).map_err(|e| Error::Llm(format!("{e:#}")))?;
        let mut sent = 0;
        loop {
            let next = self.runtime.block_on(async { timeout(CANCEL_POLL, reply.next()).await });
            if cx.cancelled() {
                // Dropping the unfinished reply cancels it at the server.
                return Ok(Token::last(turn, sent, End::Cancelled, ""));
            }
            let token = match next {
                Err(_) => continue,
                Ok(None) => break,
                Ok(Some(token)) => token.into_message(),
            };
            trace_received("pal_llm_server", &token);
            let token = Token::from(StreamToken::from_message(token));
            if token.end.is_some() {
                return Ok(token);
            }
            cx.send(Out::Token(token))?;
            sent += 1;
        }
        Err(Error::Llm("the reply ended without its last token".into()))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use super::super::remote_llm::Provider;
    use super::super::{Brain, In};
    use super::*;
    use crate::conversation::tests::take_turn;
    use crate::modules::Module;

    /// A server that never answers is let go: it sees the connection close, so it can stop generating.
    #[test]
    fn a_cancelled_reply_ends_at_the_server_too() {
        let (_turn, rt) = take_turn();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let cancelled = std::sync::Arc::new(AtomicBool::new(false));
        let cancel = cancelled.clone();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
            let mut buf = [0; 4096];
            assert!(socket.read(&mut buf).unwrap() > 0, "a request");
            cancel.store(true, Ordering::Relaxed);
            while socket.read(&mut buf).expect("the client closes the connection") > 0 {}
        });
        let config = RemoteConfig {
            provider: Provider::Ollama,
            url,
            model: "none".into(),
            api_key: String::new(),
            effort: String::new(),
        };
        let mut brain = Brain::new(None, Some(rt.block_on(Server::start(config)).unwrap()));
        let out = std::cell::RefCell::new(Vec::new());
        let send = |token| {
            out.borrow_mut().push(token);
            Ok(())
        };
        let is_cancelled = || cancelled.load(Ordering::Relaxed);
        let cx = Context::new(Instant::now(), &send).with_cancelled(&is_cancelled);
        brain.handle(In::Reply { turn: "turn-1".into(), messages: Vec::new() }, &cx).unwrap();
        assert_eq!(*out.borrow(), [Out::Token(Token::last("turn-1", 0, End::Cancelled, ""))]);
        server.join().unwrap();
    }

    /// However the connection breaks, the reply ends with a failed last token, which lets the local model step in.
    #[test]
    fn a_connection_that_breaks_before_any_text_ends_with_a_failed_token() {
        let (_turn, rt) = take_turn();
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        // `None`: nobody listens.
        for answer in [None, Some(""), Some(head)] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let config = RemoteConfig {
                provider: Provider::Ollama,
                url: format!("http://{}/v1", listener.local_addr().unwrap()),
                model: "none".into(),
                api_key: String::new(),
                effort: String::new(),
            };
            let server = answer.map(|answer| {
                std::thread::spawn(move || {
                    let (mut socket, _) = listener.accept().unwrap();
                    assert!(socket.read(&mut [0; 65536]).unwrap() > 0, "a request");
                    socket.write_all(answer.as_bytes()).unwrap();
                })
            });
            let mut remote = rt.block_on(Server::start(config)).unwrap();
            let last = remote.reply("turn-1", &[], &Context::new(Instant::now(), &|out| panic!("{out:?}"))).unwrap();
            assert_eq!((last.end, last.index), (Some(End::Failed), 0), "{answer:?}: {last:?}");
            if let Some(server) = server {
                server.join().unwrap();
            }
        }
    }
}
