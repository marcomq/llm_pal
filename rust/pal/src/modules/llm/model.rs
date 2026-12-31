//! The local model on a thread of its own.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;

use super::local_llm::{LlmConfig, LocalLlm};
use super::{CANCEL_POLL, Message, Out};
use crate::modules::Context;
use crate::transport::{End, Token};
use crate::{Error, Result};

enum Job {
    Close,
    Prefill { messages: Vec<Message>, mark: Option<usize>, stop: Arc<AtomicBool>, done: Sender<()> },
    Reply { messages: Vec<Message>, stop: Arc<AtomicBool>, pieces: Sender<Piece> },
}

enum Piece {
    Text(String),
    Done(Result<String>),
}

/// Sends work to the local model's thread.
#[derive(Clone)]
pub struct Model {
    jobs: Sender<Job>,
}

/// The local model and its session live on one thread: the session borrows the model and isn't `Send`.
/// Dropping this ends the thread and waits for it, so the model's memory is free before a new one loads.
pub struct ModelThread {
    jobs: Sender<Job>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for ModelThread {
    fn drop(&mut self) {
        let _ = self.jobs.send(Job::Close);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Model {
    /// Returns once the model is loaded. `fixed` is the number of leading messages that stay the same across
    /// turns (`Persona::fixed_messages`).
    pub fn start(path: &Path, fixed: usize) -> Result<(Self, ModelThread)> {
        let (jobs, rx) = channel::<Job>();
        let (ready_tx, ready) = channel();
        let path = path.to_path_buf();
        let thread = std::thread::Builder::new()
            .name("pal-llm".into())
            .spawn(move || {
                let llm = match LocalLlm::new(&path, LlmConfig::default()) {
                    Ok(llm) => llm,
                    Err(e) => return drop(ready_tx.send(Err(e))),
                };
                // The LLM is ahead of speech anyway; at normal priority it starves speech synthesis on phones.
                crate::platform::background_thread();
                let mut session = match llm.session() {
                    Ok(session) => session,
                    Err(e) => return drop(ready_tx.send(Err(e))),
                };
                session.set_fixed_messages(fixed);
                let _ = ready_tx.send(Ok(()));
                for job in rx {
                    match job {
                        Job::Close => break,
                        Job::Prefill { messages, mark, stop, done } => {
                            let read = match mark {
                                Some(mark) => session.read_ahead(&messages, mark, &stop),
                                None => session.prefill(&messages),
                            };
                            if let Err(e) = read {
                                eprintln!("llm_pal: {e}");
                            }
                            let _ = done.send(());
                        }
                        Job::Reply { messages, stop, pieces } => {
                            let reply = session.reply(&messages, &stop, &mut |piece| {
                                let _ = pieces.send(Piece::Text(piece.to_string()));
                            });
                            let _ = pieces.send(Piece::Done(reply));
                        }
                    }
                }
            })
            .map_err(|e| Error::Llm(e.to_string()))?;
        let thread = ModelThread { jobs: jobs.clone(), thread: Some(thread) };
        ready.recv().map_err(|_| Error::Llm("the model thread died".into()))??;
        Ok((Self { jobs }, thread))
    }

    fn send(&self, job: Job) -> Result<()> {
        self.jobs.send(job).map_err(|_| Error::Llm("the model thread ended".into()))
    }

    /// Returns once the model has read `messages`, the last one only up to byte `mark` if given; a later reply
    /// starting with them skips that part. With a `mark`, it ends early once `cancelled`.
    pub(crate) fn prefill(
        &self,
        messages: Vec<Message>,
        mark: Option<usize>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let (done, wait) = channel();
        self.send(Job::Prefill { messages, mark, stop: stop.clone(), done })?;
        loop {
            match wait.recv_timeout(CANCEL_POLL) {
                Ok(()) => return Ok(()),
                Err(RecvTimeoutError::Timeout) if cancelled() => stop.store(true, Ordering::Relaxed),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(Error::Llm("the model thread ended".into())),
            }
        }
    }

    /// Streams the reply as tokens; a cancel stops it within `CANCEL_POLL`.
    pub(super) fn reply(&self, turn: &str, messages: Vec<Message>, cx: &Context<Out>) -> Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, pieces) = channel();
        self.send(Job::Reply { messages, stop: stop.clone(), pieces: tx })?;
        let (mut sent, mut index) = (Ok(()), 0);
        let replied = loop {
            match pieces.recv_timeout(CANCEL_POLL) {
                Ok(Piece::Text(_)) | Err(RecvTimeoutError::Timeout) if cx.cancelled() || sent.is_err() => {
                    stop.store(true, Ordering::Relaxed);
                }
                Ok(Piece::Text(piece)) => {
                    sent = cx.send(Out::Token(Token::piece(turn, index, &piece)));
                    index += 1;
                }
                Ok(Piece::Done(replied)) => break replied,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Err(Error::Llm("the model thread ended".into())),
            }
        };
        sent?;
        let last = match replied {
            _ if cx.cancelled() => Token::last(turn, index, End::Cancelled, ""),
            Ok(_) => Token::last(turn, index, End::Complete, ""),
            Err(e) => Token::last(turn, index, End::Failed, &e.to_string()),
        };
        cx.send(Out::Token(last))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_cancelled_read_ahead_stops_the_model() {
        let (jobs, rx) = channel();
        let model = Model { jobs };
        let thread = std::thread::spawn(move || {
            let Ok(Job::Prefill { stop, done, .. }) = rx.recv() else { panic!("a prefill") };
            let since = std::time::Instant::now();
            while !stop.load(Ordering::Relaxed) && since.elapsed() < Duration::from_secs(5) {
                std::thread::yield_now();
            }
            let _ = done.send(());
            stop.load(Ordering::Relaxed)
        });
        model.prefill(Vec::new(), Some(0), &|| true).unwrap();
        assert!(thread.join().unwrap());
    }

    #[test]
    fn a_model_that_dies_while_reading_has_not_read() {
        let (jobs, rx) = channel();
        let model = Model { jobs };
        let thread = std::thread::spawn(move || drop(rx.recv()));
        assert!(matches!(model.prefill(Vec::new(), None, &|| false), Err(Error::Llm(_))));
        thread.join().unwrap();
    }
}
