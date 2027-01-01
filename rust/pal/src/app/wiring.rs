//! How Pal's parts are connected; the only place that draws it, the module docs show their insides only.
//! `[name]` is an in-process mq-bridge topic, `route` a handler on its own thread, `fn()` a `Transport` method
//! the conversation calls.
//!
//! ```text
//!   route pal_audio_in (modules::audio_in) ──────────┐
//!     ▲ [pal.audio_in]: ticks 100/s, voice_active()  │
//!   static + limiter, 50/s ──────── route pal_tick ──┼──► [pal.inbox] ──► route pal_conversation
//!   reports of the routes below (Report) ────────────┤      Input         Conversation::handle, the main loop
//!   a typed line (Agent::type_line) ─────────────────┘
//!   transcribe() ──► [pal.stt] ──► route pal_stt (modules::stt) ── Transcribed ──► inbox
//!   prefill() read_ahead() reply()
//!        └──► [pal.llm] ──► route pal_llm (modules::llm) ── Prefilled, Failed ──► inbox
//!                           the local model thread, or a server's tokens on [pal.llm.tokens]
//!                                │ tokens
//!   say() hold() release()       ▼
//!   discard() interrupt() ─► [pal.speech]
//!        │                       ▼
//!        │          route pal_speak (modules::tts) ──────── FirstPiece, Said, Done, Failed, Unvoiced ──► inbox
//!        │          tokens → sentences, holds a reply until release(), then the voice makes its sound
//!        ▼                       │ Play
//!   pause() resume() ───► [pal.audio_out] ◄── static + limiter, 50/s (route pal_audio_out_tick)
//!                                ▼
//!                   route pal_audio_out (modules::audio_out) ─────────── Audible, Ended ──► inbox
//! ```
//!
//! `modules::memory`, `persona` and `party` have no route: the conversation calls them.
//!
//! - [`deploy`] starts all of it, route by route: input, the reply routes, then the conversation. The code to read
//!   next to the diagram. [`Running`] stops it again.
//! - `audio_out` ignores cancels: a turn that failed after its first sentence still plays it. Only `Stop` ends sound.
//! - What the messages mean: `transport.rs`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use mq_bridge::blocking_handler::{BlockingHandler, HandlerContext, ThreadedHandler};
use mq_bridge::models::{Endpoint, EndpointType, LimiterMiddleware, Middleware, StaticConfig};
use mq_bridge::{CanonicalMessage, DeployedTopology, Handled, Publisher, Route, Topology};
use tokio::runtime::Handle;

use super::binding;
use crate::conversation::input::{Input, Report, Spoken};
use crate::modules::audio_in::{self, AudioIn};
use crate::modules::audio_out::{self, AudioOut, Play};
use crate::modules::llm::{self, Llm, ModelThread};
use crate::modules::stt::{self, PARAKEET_ROUTE, Stt};
use crate::modules::tts::{self, Tts, Voice};
use crate::transport::{
    AUDIO_IN, AUDIO_OUT, CAPACITY, INBOX, LLM_IN, SPEECH, STT, Transport, Wire, clear_topics, failed, inbox, messages,
    publisher, routes_error, turn_id,
};
use crate::{Error, Result};

/// Routes: microphone, ticker, conversation; model, speaker.
const ROUTE_AUDIO_IN: &str = "pal_audio_in";
const ROUTE_AUDIO_IN_TICK: &str = "pal_audio_in_tick";
const ROUTE_TICK: &str = "pal_tick";
const ROUTE_CONVERSATION: &str = "pal_conversation";
/// The ticker's rate: a tick about every 20 ms.
const TICKS_PER_S: f64 = 50.0;
/// The microphone is read every 10 ms, so a pause is noticed without delay.
const AUDIO_IN_TICKS_PER_S: f64 = 100.0;
const ROUTE_STT: &str = "pal_stt";
const ROUTE_LLM: &str = "pal_llm";
const ROUTE_SPEAK: &str = "pal_speak";
const ROUTE_AUDIO_OUT: &str = "pal_audio_out";
const ROUTE_AUDIO_OUT_TICK: &str = "pal_audio_out_tick";

/// The input side first, so nothing new starts, then the reply routes.
const STOP_ORDER: [&str; 9] = [
    ROUTE_AUDIO_IN_TICK,
    ROUTE_AUDIO_IN,
    ROUTE_TICK,
    ROUTE_CONVERSATION,
    ROUTE_STT,
    ROUTE_LLM,
    ROUTE_SPEAK,
    ROUTE_AUDIO_OUT_TICK,
    ROUTE_AUDIO_OUT,
];

/// The modules with a route, loaded; [`deploy`] connects them.
pub struct Parts {
    pub audio_in: AudioIn,
    pub stt: Stt,
    pub llm: Llm,
    /// The local model's thread, which ends last.
    pub model: Option<ModelThread>,
    pub tts: Tts,
    /// The voice of `tts`, to cut it off at the end.
    pub voice: Voice,
    pub audio_out: AudioOut,
}

/// The connected parts. Dropping it stops the routes, then the model.
pub struct Running {
    rt: Handle,
    model: Option<ModelThread>,
    routes: Option<DeployedTopology>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.rt.block_on(async {
            if let Some(routes) = &self.routes {
                routes.stop().await;
            }
            Route::stop(PARAKEET_ROUTE).await;
        });
        self.model = None;
    }
}

/// Every route, in the order the data flows (the diagram above). `conversation` gets the [`Transport`], its way to the
/// modules, and returns the handler of `[pal.inbox]`.
pub fn deploy<H: BlockingHandler>(
    rt: &Handle,
    parts: Parts,
    conversation: impl FnOnce(Transport) -> Result<H>,
) -> Result<Running> {
    clear_topics();
    let Parts { audio_in, stt, llm, model, tts, audio_out, .. } = parts;
    // From here on, an error stops what already runs.
    let mut running = Running { rt: rt.clone(), model, routes: None };
    let said = from_tts(rt)?;
    let to = |topic| rt.block_on(publisher(topic)).map_err(routes_error);

    // Each handler reports to [pal.inbox]: pal_llm `Prefilled`, `Failed`, pal_speak `FirstPiece`, `Said`, `Done`,
    // `Failed`, pal_audio_out `Audible`, `Ended`.
    let to_inbox = Arc::new(to(INBOX)?);
    let (events, transcripts) = (to_inbox.clone(), to_inbox.clone());
    let report: Report = Arc::new(move |s: Spoken| {
        if let Err(e) = to_inbox.blocking_send(Input::Spoken(s).to_message()) {
            eprintln!("llm_pal: report: {e:#}");
        }
    });
    let audio_in = binding::handler(ROUTE_AUDIO_IN, audio_in, move |event: audio_in::Out| {
        events.blocking_send(Input::Event(event).to_message()).map(|_| ()).map_err(routes_error)
    });
    let audio_in = ThreadedHandler::new(failure_ends_audio(audio_in, report.clone()));
    let stt = ThreadedHandler::new(transcriber(stt, transcripts));
    let llm = ThreadedHandler::new(replier(llm, to(SPEECH)?, report.clone()));
    let speak = binding::handler(ROUTE_SPEAK, tts, said);
    let speak = ThreadedHandler::new(failure_ends_turn(speak, report.clone()));
    let heard = report.clone();
    let audio_out = binding::handler(ROUTE_AUDIO_OUT, audio_out, move |out| {
        from_audio_out(out, &heard);
        Ok(())
    });
    let audio_out = ThreadedHandler::new(failure_ends_audio(audio_out, report));
    let cancels = vec![llm.cancel_handle(), speak.cancel_handle()];
    let transport = rt.block_on(Transport::connect(rt.clone(), cancels)).map_err(routes_error)?;
    let conversation = ThreadedHandler::new(conversation(transport)?);

    let topic = |name: &str| Endpoint::new_memory(name, CAPACITY);
    // Input starts first, so nothing is lost. A handler may send several messages per input, so it sends them itself.
    let topology = Topology::new("pal")
        .route(ROUTE_AUDIO_IN, Route::handled_by(topic(AUDIO_IN), audio_in))
        .route(ROUTE_AUDIO_IN_TICK, ticker(AUDIO_IN_TICKS_PER_S, topic(AUDIO_IN)))
        .route(ROUTE_TICK, ticker(TICKS_PER_S, inbox()))
        .route(ROUTE_AUDIO_OUT, Route::handled_by(topic(AUDIO_OUT), audio_out))
        .route(ROUTE_AUDIO_OUT_TICK, ticker(TICKS_PER_S, topic(AUDIO_OUT)))
        .route(ROUTE_STT, Route::handled_by(topic(STT), stt))
        .route(ROUTE_LLM, Route::handled_by(topic(LLM_IN), llm))
        .route(ROUTE_SPEAK, Route::handled_by(topic(SPEECH), speak))
        .route(ROUTE_CONVERSATION, Route::handled_by(inbox(), conversation))
        .stop_order(STOP_ORDER);
    running.routes = Some(rt.block_on(topology.deploy()).map_err(|e| Error::Routes(format!("{:#}", e.source)))?);
    Ok(running)
}

/// The wiring of `audio_out`: everything it reports goes to the conversation.
pub(super) fn from_audio_out(out: audio_out::Out, to_inbox: &Report) {
    to_inbox(match out {
        audio_out::Out::SentenceStarted { turn, sentence, audible_at } => {
            Spoken::Audible { turn: turn_id(turn), sentence, at: audible_at }
        }
        audio_out::Out::SentenceEnded { turn, sentence } => Spoken::Ended { turn: turn_id(turn), sentence },
    });
}

/// The handler of `[pal.llm]`: tokens go on to the voice, everything else to the conversation.
pub(crate) fn replier(llm: Llm, to_speech: Publisher, report: Report) -> impl BlockingHandler {
    let to_inbox = report.clone();
    let llm = binding::handler(ROUTE_LLM, llm, move |out| {
        match out {
            llm::Out::Token(token) => {
                to_speech.blocking_send(tts::In::Token(token).to_message()).map(|_| ()).map_err(routes_error)?
            }
            llm::Out::Prefilled => to_inbox(Spoken::Prefilled),
        }
        Ok(())
    });
    failure_ends_turn(llm, report)
}

/// The handler of `[pal.stt]`: each request gets its text, or on an error why there is none.
pub(crate) fn transcriber(stt: Stt, to_inbox: Arc<Publisher>) -> impl BlockingHandler {
    let failures = to_inbox.clone();
    let stt = binding::handler(ROUTE_STT, stt, move |stt::Out::Transcribed { id, text }| {
        let text = Input::Transcribed { id, text: Ok(text) };
        to_inbox.blocking_send(text.to_message()).map(|_| ()).map_err(routes_error)
    });
    reporting(stt, move |id, error| {
        // An unreadable request has no id: the conversation notices that no text comes (`TRANSCRIPT_WAIT`).
        let Ok(id) = id.parse() else { return };
        if let Err(e) = failures.blocking_send(Input::Transcribed { id, text: Err(error) }.to_message()) {
            eprintln!("llm_pal: report: {e:#}");
        }
    })
}

/// The wiring of `tts`: sound goes to `audio_out`, everything else to the conversation. Its voice sends from a thread of
/// its own, so it gets this when it is loaded.
pub fn from_tts(rt: &Handle) -> Result<impl Fn(tts::Out) -> Result<()> + Send + Sync + 'static> {
    let (sound, inbox) = rt
        .block_on(async { Ok((publisher(AUDIO_OUT).await?, publisher(INBOX).await?)) })
        .map_err(|e: mq_bridge::anyhow::Error| routes_error(e))?;
    let report = move |spoken: Spoken| {
        if let Err(e) = inbox.blocking_send(Input::Spoken(spoken).to_message()) {
            eprintln!("llm_pal: report: {e:#}");
        }
    };
    Ok(move |out| {
        report(match out {
            tts::Out::Sound { turn, sentence, pcm, rate, end } => {
                let play = audio_out::In::Play(Play { turn, sentence, pcm, rate, end });
                return sound.blocking_send(play.to_message()).map(|_| ()).map_err(|e| {
                    report(Spoken::AudioLost { error: format!("sound was lost: {e:#}") });
                    routes_error(e)
                });
            }
            tts::Out::Begun { turn, at } => Spoken::FirstPiece { turn, at },
            tts::Out::Said { turn, sentence, text, at } => Spoken::Said { turn, sentence, text, at },
            tts::Out::Done { turn } => Spoken::Done { turn },
            tts::Out::Failed { turn, error } => Spoken::Failed { turn, error },
            tts::Out::Unvoiced { turn, sentence, error } => Spoken::Unvoiced { turn: turn_id(turn), sentence, error },
            tts::Out::Unspoken { turn, sentence } => Spoken::Ended { turn, sentence },
        });
        Ok(())
    })
}

/// Reports a handler's error or panic as `Spoken::Failed`: the route would only drop the message, and the
/// conversation would wait for the turn's end forever.
fn failure_ends_turn(handler: impl BlockingHandler, report: Report) -> impl BlockingHandler {
    reporting(handler, move |turn, error| report(Spoken::Failed { turn, error }))
}

/// The same for the audio modules: without them Pal no longer hears, or nobody knows what still plays.
pub(super) fn failure_ends_audio(handler: impl BlockingHandler, report: Report) -> impl BlockingHandler {
    reporting(handler, move |_, error| report(Spoken::AudioLost { error }))
}

fn reporting(
    mut handler: impl BlockingHandler,
    failure: impl Fn(String, String) + Send + 'static,
) -> impl BlockingHandler {
    move |msg: CanonicalMessage, ctx: &HandlerContext| {
        let turn = messages::turn_of(&msg);
        let handled = catch_unwind(AssertUnwindSafe(|| handler.handle(msg, ctx)))
            .unwrap_or_else(|_| Err(failed("the handler panicked")));
        Ok(handled.unwrap_or_else(|e| {
            eprintln!("llm_pal: {e}");
            failure(turn, e.to_string());
            Handled::Ack
        }))
    }
}

/// Ticks for the topic `to`; one per batch, as a static source fills the whole batch at once.
fn ticker(per_s: f64, to: Endpoint) -> Route {
    let mut ticker =
        Endpoint::from(EndpointType::Static(StaticConfig { body: messages::TICK.into(), ..StaticConfig::default() }));
    ticker.middlewares.push(Middleware::Limiter(LimiterMiddleware { messages_per_second: per_s }));
    Route::new(ticker, to).with_batch_size(1)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use mq_bridge::HandlerError;
    use mq_bridge::traits::Handler;

    use super::*;
    use crate::transport::Token;

    fn failures_of(handler: impl BlockingHandler, msg: CanonicalMessage) -> Vec<String> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let report: Report = Arc::new(move |s| {
            if let Spoken::Failed { turn, .. } = s {
                log.lock().unwrap().push(turn);
            }
        });
        let handler = ThreadedHandler::new(failure_ends_turn(handler, report));
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(matches!(rt.block_on(handler.handle(msg)), Ok(Handled::Ack)));
        seen.lock().unwrap().clone()
    }

    #[test]
    fn a_handler_error_or_panic_fails_its_turn() {
        let token = || tts::In::Token(Token::piece("turn-1", 0, "x")).to_message();
        let error = |_: CanonicalMessage, _: &HandlerContext| Err(failed("gone"));
        let panic =
            |_: CanonicalMessage, _: &HandlerContext| -> std::result::Result<Handled, HandlerError> { panic!("boom") };
        assert_eq!(failures_of(error, token()), ["turn-1"]);
        assert_eq!(failures_of(panic, token()), ["turn-1"]);
        assert_eq!(failures_of(error, tts::In::Release { turn: "turn-2".into() }.to_message()), ["turn-2"]);
    }

    #[test]
    fn a_handler_that_succeeds_reports_nothing() {
        let fine = |_: CanonicalMessage, _: &HandlerContext| Ok(Handled::Ack);
        assert!(failures_of(fine, tts::In::Token(Token::piece("turn-1", 0, "x")).to_message()).is_empty());
    }
}
