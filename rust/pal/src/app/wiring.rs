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
//!     or, as the profile says: ► [pal.typed] ──► route pal_typed (modules::normalize_spaces) ── Typed ──► inbox
//!   transcribe() ──► [pal.stt] ──► route pal_stt (modules::stt) ── Transcribed ──► inbox
//!     in party mode: ► [pal.party] ──► route pal_party (modules::party) ── Transcribed, Overheard, Quiet ──► inbox
//!     party() ───────► [pal.party] ◄── static + limiter, 50/s (route pal_party_tick)
//!   prefill() read_ahead() reply() remember() cut()
//!        └──► [pal.memory] ──► route pal_memory (modules::memory)
//!                                │ the request with the last turns
//!                                ▼
//!   greet() ──► [pal.persona] ──► route pal_persona (modules::persona)
//!                                │ messages                  │ a fixed reply's tokens
//!                                ▼                           │
//!        [pal.llm] ──► route pal_llm (modules::llm) ─────────┼── Prefilled, Failed ──► inbox
//!                      the local model thread, or a server's  │
//!                      tokens on [pal.llm.tokens]            │
//!                                │ tokens                    │
//!   hold() release() discard()   ▼                           │
//!   interrupt() ─────────► [pal.speech] ◄────────────────────┘
//!        │                       ▼
//!        │          route pal_speak (modules::tts) ──────── FirstPiece, Said, Done, Failed, Unvoiced ──► inbox
//!        │          tokens → sentences, holds a reply until release(), then the voice makes its sound
//!        ▼                       │ Play
//!   pause() resume() ───► [pal.audio_out] ◄── static + limiter, 50/s (route pal_audio_out_tick)
//!                                ▼
//!                   route pal_audio_out (modules::audio_out) ─────────── Audible, Ended ──► inbox
//! ```
//!
//! - [`deploy`] starts all of it, route by route: input, the reply routes, then the conversation. The code to read
//!   next to the diagram. [`Running`] stops it again.
//! - `audio_out` ignores cancels: a turn that failed after its first sentence still plays it. Only `Stop` ends sound.
//! - What the messages mean: `transport.rs`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use mq_bridge::blocking_handler::{BlockingHandler, HandlerContext, ThreadedHandler};
use mq_bridge::models::{Endpoint, EndpointType, LimiterMiddleware, Middleware, StaticConfig};
use mq_bridge::{CanonicalMessage, Handled, Publisher, Route, Topology};
use tokio::runtime::Handle;

use super::binding;
use crate::modules::audio_in::{self, AudioIn};
use crate::modules::audio_out::{self, AudioOut, Play};
use crate::modules::llm::{self, Llm, ModelThread};
use crate::modules::memory::{self, Memory};
use crate::modules::normalize_spaces::{self, NormalizeSpaces};
use crate::modules::party::{self, Party};
use crate::modules::persona::{self, Persona};
use crate::modules::stt::{self, PARAKEET_ROUTE, Stt};
use crate::modules::tts::{self, Tts, Voice};
use crate::transport::{
    AUDIO_IN, AUDIO_OUT, CAPACITY, INBOX, Input, LLM_IN, MEMORY, PARTY, PERSONA, Report, SPEECH, STT, Spoken, TYPED,
    Transport, Wire, clear_topics, failed, inbox, messages, publisher, routes_error, turn_id,
};
use crate::{Error, Result};

/// Routes: microphone, ticker, conversation; model, speaker.
const ROUTE_AUDIO_IN: &str = "pal_audio_in";
const ROUTE_AUDIO_IN_TICK: &str = "pal_audio_in_tick";
const ROUTE_TYPED: &str = "pal_typed";
const ROUTE_TICK: &str = "pal_tick";
const ROUTE_CONVERSATION: &str = "pal_conversation";
/// The ticker's rate: a tick about every 20 ms.
const TICKS_PER_S: f64 = 50.0;
/// The microphone is read every 10 ms, so a pause is noticed without delay.
const AUDIO_IN_TICKS_PER_S: f64 = 100.0;
const ROUTE_STT: &str = "pal_stt";
const ROUTE_PARTY: &str = "pal_party";
const ROUTE_PARTY_TICK: &str = "pal_party_tick";
const ROUTE_MEMORY: &str = "pal_memory";
const ROUTE_PERSONA: &str = "pal_persona";
const ROUTE_LLM: &str = "pal_llm";
const ROUTE_SPEAK: &str = "pal_speak";
const ROUTE_AUDIO_OUT: &str = "pal_audio_out";
const ROUTE_AUDIO_OUT_TICK: &str = "pal_audio_out_tick";

/// The input side first, so nothing new starts, then the reply routes.
const STOP_ORDER: [&str; 14] = [
    ROUTE_TYPED,
    ROUTE_AUDIO_IN_TICK,
    ROUTE_AUDIO_IN,
    ROUTE_TICK,
    ROUTE_CONVERSATION,
    ROUTE_STT,
    ROUTE_PARTY_TICK,
    ROUTE_PARTY,
    ROUTE_MEMORY,
    ROUTE_PERSONA,
    ROUTE_LLM,
    ROUTE_SPEAK,
    ROUTE_AUDIO_OUT_TICK,
    ROUTE_AUDIO_OUT,
];

/// What Pal is made of, loaded; [`deploy`] connects it.
pub struct Parts {
    /// On the way of typed lines, if the profile wants it.
    pub normalize_spaces: Option<NormalizeSpaces>,
    pub audio_in: AudioIn,
    pub stt: Stt,
    /// Only in party mode.
    pub party: Option<Party>,
    pub memory: Memory,
    pub persona: Persona,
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
}

impl Drop for Running {
    fn drop(&mut self) {
        self.rt.block_on(async {
            for route in STOP_ORDER.into_iter().chain([PARAKEET_ROUTE]) {
                Route::stop(route).await;
            }
        });
        self.model = None;
    }
}

/// Pal as a whole: every route, in the order the data flows (the diagram above). `conversation` gets the
/// [`Transport`], its way into the reply routes, and returns the handler of `[pal.inbox]`.
pub fn deploy<H: BlockingHandler>(
    rt: &Handle,
    parts: Parts,
    conversation: impl FnOnce(Transport) -> Result<H>,
) -> Result<Running> {
    clear_topics();
    let Parts { normalize_spaces, audio_in, stt, party, memory, persona, llm, model, tts, audio_out, .. } = parts;
    // From here on, an error stops what already runs.
    let running = Running { rt: rt.clone(), model };
    let said = from_tts(rt)?;

    // The reply side's handlers come first: the conversation needs their cancel handles. Each reports to
    // [pal.inbox]: pal_llm `Prefilled`, `Failed`, pal_speak `FirstPiece`, `Said`, `Done`, `Failed`,
    // pal_audio_out `Audible`, `Ended`.
    let reply = rt.block_on(async {
        let to_inbox = Arc::new(publisher(INBOX).await?);
        let (events, to_transcripts) = (to_inbox.clone(), to_inbox.clone());
        let report: Report = Arc::new(move |s: Spoken| {
            if let Err(e) = to_inbox.blocking_send(s.to_message()) {
                eprintln!("llm_pal: report: {e:#}");
            }
        });
        let llm_handler = ThreadedHandler::new(replier(llm, publisher(SPEECH).await?, report.clone()));
        let tts = binding::handler(ROUTE_SPEAK, tts, said);
        let speak_handler = ThreadedHandler::new(failure_ends_turn(tts, report.clone()));
        let to_party = if party.is_some() { Some(publisher(PARTY).await?) } else { None };
        let party_handler = party.map(|party| ThreadedHandler::new(overhearer(party, to_transcripts.clone())));
        let stt_handler = ThreadedHandler::new(transcriber(stt, to_transcripts, to_party));
        let memory_handler = ThreadedHandler::new(rememberer(memory, publisher(PERSONA).await?, report.clone()));
        let to_model = (publisher(LLM_IN).await?, publisher(SPEECH).await?);
        let persona_handler = ThreadedHandler::new(impersonator(persona, to_model.0, to_model.1, report.clone()));
        let heard = report.clone();
        let audio_in = binding::handler(ROUTE_AUDIO_IN, audio_in, move |event: audio_in::Out| {
            events.blocking_send(event.to_message()).map(|_| ()).map_err(routes_error)
        });
        let audio_in_handler = ThreadedHandler::new(failure_ends_audio(audio_in, report.clone()));
        let audio_out = binding::handler(ROUTE_AUDIO_OUT, audio_out, move |out| {
            from_audio_out(out, &heard);
            Ok(())
        });
        let audio_out_handler = ThreadedHandler::new(failure_ends_audio(audio_out, report));
        let cancels = vec![
            memory_handler.cancel_handle(),
            persona_handler.cancel_handle(),
            llm_handler.cancel_handle(),
            speak_handler.cancel_handle(),
        ];
        let transport = Transport::connect(rt.clone(), cancels, party_handler.is_some()).await?;
        Ok::<_, mq_bridge::anyhow::Error>((
            transport,
            stt_handler,
            party_handler,
            memory_handler,
            persona_handler,
            llm_handler,
            speak_handler,
            audio_in_handler,
            audio_out_handler,
        ))
    });
    let (
        transport,
        stt_handler,
        party_handler,
        memory_handler,
        persona_handler,
        llm_handler,
        speak_handler,
        audio_in_handler,
        audio_out_handler,
    ) = reply.map_err(routes_error)?;
    let conversation_handler = ThreadedHandler::new(conversation(transport)?);

    let topic = |name| Endpoint::new_memory(name, CAPACITY);
    let (normalizes, parties) = (normalize_spaces.is_some(), party_handler.is_some());
    let stops = STOP_ORDER.into_iter().filter(move |route| match *route {
        ROUTE_TYPED => normalizes,
        ROUTE_PARTY | ROUTE_PARTY_TICK => parties,
        _ => true,
    });
    // Input starts first, so nothing is lost. A handler may send several messages per input, so it sends them itself.
    let mut topology = Topology::new("pal")
        .route(ROUTE_AUDIO_IN, Route::handled_by(topic(AUDIO_IN), audio_in_handler))
        .route(ROUTE_AUDIO_IN_TICK, ticker(AUDIO_IN_TICKS_PER_S, topic(AUDIO_IN)))
        .route(ROUTE_TICK, ticker(TICKS_PER_S, inbox()))
        .route(ROUTE_AUDIO_OUT, Route::handled_by(topic(AUDIO_OUT), audio_out_handler))
        .route(ROUTE_AUDIO_OUT_TICK, ticker(TICKS_PER_S, topic(AUDIO_OUT)))
        .route(ROUTE_STT, Route::handled_by(topic(STT), stt_handler))
        .route(ROUTE_MEMORY, Route::handled_by(topic(MEMORY), memory_handler))
        .route(ROUTE_PERSONA, Route::handled_by(topic(PERSONA), persona_handler))
        .route(ROUTE_LLM, Route::handled_by(topic(LLM_IN), llm_handler))
        .route(ROUTE_SPEAK, Route::handled_by(topic(SPEECH), speak_handler));
    if let Some(module) = normalize_spaces {
        let handler = ThreadedHandler::new(normalizer(module, rt.block_on(publisher(INBOX)).map_err(routes_error)?));
        topology = topology.route(ROUTE_TYPED, Route::handled_by(topic(TYPED), handler));
    }
    if let Some(handler) = party_handler {
        topology = topology
            .route(ROUTE_PARTY, Route::handled_by(topic(PARTY), handler))
            .route(ROUTE_PARTY_TICK, ticker(TICKS_PER_S, topic(PARTY)));
    }
    let topology =
        topology.route(ROUTE_CONVERSATION, Route::handled_by(inbox(), conversation_handler)).stop_order(stops);
    rt.block_on(topology.deploy()).map_err(|e| Error::Routes(format!("{:#}", e.source)))?;
    Ok(running)
}

/// Where typed lines go: to the conversation, or through `normalize_spaces` first.
pub(super) fn typed_lines(rt: &Handle, normalized: bool) -> Result<Publisher> {
    rt.block_on(publisher(if normalized { TYPED } else { INBOX })).map_err(routes_error)
}

/// The handler of `[pal.typed]`: the line goes on to the conversation as if it had come directly.
fn normalizer(module: NormalizeSpaces, to_inbox: Publisher) -> impl BlockingHandler {
    let normalize = binding::handler(ROUTE_TYPED, module, move |normalize_spaces::Out::Line { text }| {
        to_inbox.blocking_send(Input::typed(&text)).map(|_| ()).map_err(routes_error)
    });
    // No turn has begun yet, so a lost line is only logged.
    reporting(normalize, |_, _| {})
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
            llm::Out::Token(token) => to_speech.blocking_send(token.to_message()).map(|_| ()).map_err(routes_error)?,
            llm::Out::Prefilled => to_inbox(Spoken::Prefilled),
        }
        Ok(())
    });
    failure_ends_turn(llm, report)
}

/// The handler of `[pal.memory]`: a request goes on to the persona with the turns before it.
pub(crate) fn rememberer(memory: Memory, to_persona: Publisher, report: Report) -> impl BlockingHandler {
    let memory = binding::handler(ROUTE_MEMORY, memory, move |memory::Out::Request { request, history }| {
        let request = persona::In::Request { request, history };
        to_persona.blocking_send(request.to_message()).map(|_| ()).map_err(routes_error)
    });
    failure_ends_turn(memory, report)
}

/// The handler of `[pal.persona]`: a fixed reply goes to the voice, everything else to the model.
pub(crate) fn impersonator(
    persona: Persona,
    to_llm: Publisher,
    to_speech: Publisher,
    report: Report,
) -> impl BlockingHandler {
    let persona = binding::handler(ROUTE_PERSONA, persona, move |out| {
        let request = match out {
            persona::Out::Token(token) => {
                return to_speech.blocking_send(token.to_message()).map(|_| ()).map_err(routes_error);
            }
            persona::Out::Prefill { messages } => llm::In::Prefill { messages },
            persona::Out::ReadAhead { id, messages, mark } => llm::In::ReadAhead { id, messages, mark },
            persona::Out::Reply { turn, messages } => llm::In::Reply { turn, messages },
        };
        to_llm.blocking_send(request.to_message()).map(|_| ()).map_err(routes_error)
    });
    failure_ends_turn(persona, report)
}

/// The handler of `[pal.party]`: transcripts go on to the conversation, marked if they weren't for Pal.
fn overhearer(party: Party, to_inbox: Arc<Publisher>) -> impl BlockingHandler {
    let party = binding::handler(ROUTE_PARTY, party, move |out| {
        let input = match out {
            party::Out::ForPal { id, text } => Input::transcribed(&id.to_string(), Ok(&text)),
            party::Out::Overheard { id, text } => Input::overheard(id, &text),
            party::Out::Quiet { talk, prompt } => Input::quiet(&talk, &prompt),
        };
        to_inbox.blocking_send(input).map(|_| ()).map_err(routes_error)
    });
    // The conversation notices a transcript that never comes (`TRANSCRIPT_WAIT`).
    reporting(party, |_, _| {})
}

/// The handler of `[pal.stt]`: each request gets its text, in party mode through `party`, or on an error why there is
/// none.
pub(crate) fn transcriber(stt: Stt, to_inbox: Arc<Publisher>, to_party: Option<Publisher>) -> impl BlockingHandler {
    let failures = to_inbox.clone();
    let stt = binding::handler(ROUTE_STT, stt, move |stt::Out::Transcribed { id, text }| {
        let sent = match &to_party {
            Some(party) => party.blocking_send(party::In::Heard { id, text }.to_message()),
            None => to_inbox.blocking_send(Input::transcribed(&id.to_string(), Ok(&text))),
        };
        sent.map(|_| ()).map_err(routes_error)
    });
    reporting(stt, move |id, error| {
        if let Err(e) = failures.blocking_send(Input::transcribed(&id, Err(&error))) {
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
        if let Err(e) = inbox.blocking_send(spoken.to_message()) {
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
    let mut ticker = Endpoint::from(EndpointType::Static(StaticConfig {
        metadata: [(messages::TICK.0.to_string(), messages::TICK.1.to_string())].into(),
        ..StaticConfig::default()
    }));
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
        let token = || Token::piece("turn-1", 0, "x").to_message();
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
        assert!(failures_of(fine, Token::piece("turn-1", 0, "x").to_message()).is_empty());
    }
}
