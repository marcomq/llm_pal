//! The phases over the topics: inputs go to `handle` as they would from `[pal.inbox]`, the tests read what reaches
//! `[pal.llm]` and `[pal.speech]`. STT is a route that answers with the transcript the test sets.
//! No models, no sound.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use mq_bridge::blocking_handler::{CancelHandle, HandlerContext, ThreadedHandler};
use mq_bridge::models::Endpoint;
use mq_bridge::{Caller, CanonicalMessage, Handled, Route};
use tokio::runtime::Runtime;

use super::barge_in::RESUME_AFTER;
use super::unfinished::UNFINISHED_WAIT;
use super::*;
use crate::hear::event::Features;
use crate::think::persona::DEFAULT_NAME;
use crate::transport::{End, LLM_IN, LlmRequest, SPEECH, ToSpeaker, Token};

/// The topics are process-wide, so the tests take turns, `perf.rs` too: each turn starts on empty topics.
pub(super) fn take_turn() -> (MutexGuard<'static, ()>, &'static Runtime) {
    static TURN: Mutex<()> = Mutex::new(());
    static RT: OnceLock<Runtime> = OnceLock::new();
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    transport::clear_topics();
    (turn, RT.get_or_init(|| Runtime::new().unwrap()))
}

/// What the conversation sends, collected per topic until it is dropped.
struct Topics {
    rt: &'static Runtime,
    llm: Receiver<CanonicalMessage>,
    speech: Receiver<CanonicalMessage>,
    transcript: Arc<Mutex<String>>,
    /// What the conversation cancelled.
    cancelled: CancelHandle,
    _turn: MutexGuard<'static, ()>,
}

fn topics() -> Topics {
    let (turn, rt) = take_turn();
    let (llm, speech) = (collect(rt, LLM_IN), collect(rt, SPEECH));
    let cancelled = ThreadedHandler::new(|_: CanonicalMessage, _: &HandlerContext| Ok(Handled::Ack)).cancel_handle();
    Topics { rt, llm, speech, transcript: Arc::default(), cancelled, _turn: turn }
}

impl Drop for Topics {
    fn drop(&mut self) {
        self.rt.block_on(async {
            for topic in [LLM_IN, SPEECH] {
                Route::stop(&format!("test_{topic}")).await;
            }
        });
    }
}

fn collect(rt: &Runtime, topic: &str) -> Receiver<CanonicalMessage> {
    let (tx, rx) = channel();
    let handler = ThreadedHandler::new(move |msg: CanonicalMessage, _: &HandlerContext| {
        let _ = tx.send(msg);
        Ok(Handled::Ack)
    });
    let route = Route::new(Endpoint::new_memory(topic, 1024), Endpoint::null()).with_handler(handler);
    rt.block_on(route.with_batch_size(1).deploy(&format!("test_{topic}"))).unwrap();
    rx
}

/// A listening conversation; its STT answers with `t.transcript`.
fn pal(t: &Topics, barge_in: bool) -> (Conversation, Receiver<AgentEvent>) {
    let transcript = t.transcript.clone();
    let stt = Route::new(Endpoint::new_memory("test.stt", 16), Endpoint::new_response()).with_handler(
        move |_: CanonicalMessage| {
            let heard = serde_json::json!({ "text": *transcript.lock().unwrap() }).to_string();
            async move { Ok(Handled::Publish(CanonicalMessage::from(heard.as_str()))) }
        },
    );
    let stt = t.rt.block_on(Caller::deploy("test_stt", stt)).unwrap();
    let cfg = AgentConfig {
        model_dir: PathBuf::new(),
        smart_turn: false,
        stt_model: String::new(),
        llm_model: String::new(),
        voice: String::new(),
        fish: None,
        barge_in,
        language: Language::German,
        user_name: DEFAULT_NAME.into(),
        remote: None,
        fallback: false,
        party: false,
        demo: false,
        persona: None,
    };
    let persona = Persona::kitt(cfg.language, &cfg.user_name);
    let (tx, events) = channel();
    let transport = Transport::without_routes(t.rt.handle().clone(), stt, vec![t.cancelled.clone()]);
    let mut c = Conversation::new(cfg, Arc::default(), tx, transport, MicLink::new(None), persona, Instant::now());
    c.phase = Phase::Listening;
    (c, events)
}

fn say(t: &Topics, c: &mut Conversation, text: &str, event: fn(Segment) -> Event, complete: bool) {
    *t.transcript.lock().unwrap() = text.into();
    let seg = Segment {
        id: 1,
        start_ms: 0,
        end_ms: 1000,
        forced_split: false,
        during_output: false,
        turn_complete: complete,
        silence_ms: 400,
        features: Features::default(),
        pcm: vec![0.0; 1600],
    };
    c.handle(Some(Input::Event(event(seg)))).unwrap();
}

fn report(c: &mut Conversation, spoken: Spoken) {
    c.handle(Some(Input::Spoken(spoken))).unwrap();
}

fn next(rx: &Receiver<CanonicalMessage>) -> CanonicalMessage {
    rx.recv_timeout(Duration::from_secs(2)).expect("a message")
}

fn nothing(rx: &Receiver<CanonicalMessage>) {
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "no message");
}

fn reply_of(msg: CanonicalMessage) -> String {
    match LlmRequest::from_message(&msg).unwrap() {
        LlmRequest::Reply { turn, .. } => turn,
        LlmRequest::Prefill { .. } => panic!("a prefill, not a reply"),
    }
}

fn to_speaker(rx: &Receiver<CanonicalMessage>) -> (String, ToSpeaker) {
    ToSpeaker::from_message(&next(rx)).expect("a speaker message")
}

const QUESTION: &str = "Erzähl mir etwas über Vulkane in Island.";

#[test]
fn a_segment_is_answered_and_its_reply_followed_until_done() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    assert!(matches!(c.phase, Phase::Replying(_)));
    assert_eq!(c.shared.state.load(Ordering::Relaxed), State::Thinking as u8);

    report(&mut c, Spoken::Said { turn: "turn-1".into(), text: "Feuer und Eis.".into(), at: Instant::now() });
    assert_eq!(c.shared.state.load(Ordering::Relaxed), State::Speaking as u8);
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), at: Instant::now() });
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(c.phase, Phase::Listening));
    assert!(matches!(LlmRequest::from_message(&next(&t.llm)).unwrap(), LlmRequest::Prefill { .. }));
    report(&mut c, Spoken::Quiet);
    assert_eq!(c.shared.state.load(Ordering::Relaxed), State::Listening as u8);

    let events: Vec<_> = events.try_iter().collect();
    assert!(
        matches!(&events[..], [AgentEvent::Heard(_), AgentEvent::Said(_), AgentEvent::TurnDone { .. }]),
        "{events:?}"
    );
    let AgentEvent::TurnDone { first_sentence_ms, .. } = &events[2] else { unreachable!() };
    assert!(first_sentence_ms.is_some(), "the audible sentence ends the timing");
    nothing(&t.speech);
}

#[test]
fn a_typed_line_is_answered_without_speech_recognition() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    *t.transcript.lock().unwrap() = "must not be used".into();
    c.handle(Some(Input::from_message(&Input::typed(QUESTION)).unwrap())).unwrap();
    let LlmRequest::Reply { turn, messages } = LlmRequest::from_message(&next(&t.llm)).unwrap() else {
        panic!("a reply")
    };
    assert_eq!(turn, "turn-1");
    assert!(messages.last().unwrap().content.starts_with(QUESTION));
    assert!(matches!(c.phase, Phase::Replying(_)));
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Heard(line)) if line == QUESTION));
}

#[test]
fn a_typed_line_stops_the_running_reply_and_is_answered() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    report(&mut c, Spoken::Said { turn: "turn-1".into(), text: "Feuer und Eis.".into(), at: Instant::now() });
    c.handle(Some(Input::Typed("Und in Italien?".into()))).unwrap();
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Stop));
    assert!(matches!(LlmRequest::from_message(&next(&t.llm)).unwrap(), LlmRequest::Prefill { .. }));
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
}

#[test]
fn a_reply_to_a_pause_is_held_until_the_segment_ends() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Hold));
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Release));
    nothing(&t.llm);
}

#[test]
fn a_held_reply_is_dropped_when_the_user_goes_on() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Hold));
    c.handle(Some(Input::Event(Event::Resume))).unwrap();
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Discard));
    assert!(matches!(c.phase, Phase::Listening));

    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    let LlmRequest::Prefill { messages, mark: Some(mark) } = LlmRequest::from_message(&next(&t.llm)).unwrap() else {
        panic!("a read-ahead");
    };
    let line = &messages.last().expect("the user's line").content;
    assert_eq!(&line[..mark], "Erzähl mir etwas über Vulkane in", "up to the last word, which may still change");
}

#[test]
fn an_unfinished_sentence_waits_and_its_audio_goes_before_the_next() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, "Ich wollte fragen, ob", Event::Segment, false);
    assert!(matches!(c.phase, Phase::Unfinished { .. }));
    c.handle(Some(Input::Event(Event::SpeechStart { at_ms: 0 }))).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    assert_eq!(c.carry.as_ref().map(Vec::len), Some(1600));
    nothing(&t.llm);

    say(&t, &mut c, "Ich wollte fragen, ob Vulkane in Island wachsen und", Event::Segment, false);
    assert!(matches!(c.phase, Phase::Unfinished { .. }));
    std::thread::sleep(UNFINISHED_WAIT);
    c.handle(None).unwrap();
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    assert!(c.carry.is_none());
}

#[test]
fn a_barge_in_pauses_the_voice_until_quiet() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    c.handle(Some(Input::Event(Event::BargeIn { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);
    c.handle(None).unwrap();
    std::thread::sleep(RESUME_AFTER);
    c.handle(None).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Resume);
}

#[test]
fn words_after_a_barge_in_stop_the_last_reply() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    for text in ["Feuer und Eis.", "Und viel Wind."] {
        report(&mut c, Spoken::Said { turn: "turn-1".into(), text: text.into(), at: Instant::now() });
    }
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), at: Instant::now() });
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    next(&t.llm);

    c.handle(Some(Input::Event(Event::BargeIn { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);
    say(&t, &mut c, "Moment, warte mal.", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Stop));
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)));
}

#[test]
fn a_barge_in_while_the_reply_is_generated_keeps_it_until_words_are_heard() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    report(&mut c, Spoken::Said { turn: "turn-1".into(), text: "Feuer und Eis.".into(), at: Instant::now() });
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), at: Instant::now() });

    c.handle(Some(Input::Event(Event::BargeIn { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);
    say(&t, &mut c, "", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Resume, "a cough: the reply goes on");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));
    nothing(&t.llm);

    report(&mut c, Spoken::Said { turn: "turn-1".into(), text: "Und viel Wind.".into(), at: Instant::now() });
    c.handle(Some(Input::Event(Event::BargeIn { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);
    say(&t, &mut c, "Moment, warte mal.", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Stop));
    assert!(matches!(LlmRequest::from_message(&next(&t.llm)).unwrap(), LlmRequest::Prefill { .. }));
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)));
}

#[test]
fn after_a_forced_split_an_unfinished_sentence_takes_the_rest() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    let forced = |seg: Segment| Event::Segment(Segment { forced_split: true, ..seg });
    say(&t, &mut c, "Ich wollte fragen, ob", forced, false);
    assert!(matches!(c.phase, Phase::Unfinished { .. }));
    say(&t, &mut c, "Ich wollte fragen, ob Vulkane wachsen.", Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.p.pcm.len() == 2 * 1600), "both parts in one");
}

#[test]
fn waiting_for_the_microphone_lets_stop_through() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: Instant::now(), live_by: None };
    report(&mut c, Spoken::Prefilled);
    assert!(matches!(c.phase, Phase::Prefilling { live_by: Some(_), .. }), "the microphone isn't live yet");
    c.shared.quit.store(true, Ordering::SeqCst);
    assert!(matches!(c.handle(None), Err(Error::Stopped)));
    assert!(events.try_iter().next().is_none(), "no Ready after stop");
}

#[test]
fn going_on_before_the_reply_is_heard_answers_both_at_once() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    c.handle(Some(Input::Event(Event::SpeechStart { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);

    say(&t, &mut c, "", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Resume, "no words: the reply plays");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));

    c.handle(Some(Input::Event(Event::SpeechStart { at_ms: 0 }))).unwrap();
    assert_eq!(to_speaker(&t.speech).1, ToSpeaker::Pause);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), ("turn-1".into(), ToSpeaker::Stop));
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.p.pcm.len() == 2 * 1600), "both speeches in one");
    assert!(c.carry.is_none());
}

#[test]
fn speech_over_the_voice_does_not_spoil_a_pending_question() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    let echo = |seg: Segment| Event::Segment(Segment { during_output: true, ..seg });
    say(&t, &mut c, "Feuer und Eis.", echo, true);
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Ignored)));

    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(LlmRequest::from_message(&next(&t.llm)).unwrap(), LlmRequest::Prefill { .. }));
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
}

#[test]
fn in_demo_mode_talk_does_not_stop_or_follow_a_running_reply() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.cfg.demo = true;
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    c.handle(Some(Input::Event(Event::SpeechStart { at_ms: 0 }))).unwrap();
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Pause, false);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Ignored)));
    nothing(&t.speech);
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));

    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(LlmRequest::from_message(&next(&t.llm)).unwrap(), LlmRequest::Prefill { .. }));
    nothing(&t.llm);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-2", "the next question after it is answered");
}

#[test]
fn in_demo_mode_late_or_endless_talk_is_dropped() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    let late = Instant::now().checked_sub(MAX_LAG + Duration::from_millis(100)).unwrap();
    c.cfg.demo = true;
    c.sent_at = late;
    c.carry = Some(vec![0.0; 1600]);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert!(c.carry.is_none());
    c.sent_at = Instant::now();
    say(&t, &mut c, QUESTION, |seg| Event::Segment(Segment { forced_split: true, ..seg }), false);
    assert_eq!(events.try_iter().filter(|e| matches!(e, AgentEvent::Ignored)).count(), 2);
    nothing(&t.llm);

    c.cfg.demo = false;
    c.sent_at = late;
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(next(&t.llm)), "turn-1", "other modes answer it");
}

#[test]
fn the_next_request_to_the_model_cancels_a_read_ahead() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    c.handle(Some(Input::Event(Event::Resume))).unwrap();
    assert_eq!(next(&t.llm).get_correlation_id(), Some("read-1"));
    assert!(!t.cancelled.is_cancelled("read-1"));
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(reply_of(next(&t.llm)), "turn-2");
    assert!(t.cancelled.is_cancelled("read-1"));
    c.handle(Some(Input::Event(Event::Resume))).unwrap();
    assert_eq!(next(&t.llm).get_correlation_id(), Some("read-2"));
    assert!(!t.cancelled.is_cancelled("read-2"));
}

#[test]
fn a_lost_microphone_or_stop_ends_the_conversation() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    assert!(matches!(c.handle(Some(Input::Event(Event::Lost))), Err(Error::Audio(_))));
    c.shared.quit.store(true, Ordering::SeqCst);
    assert!(matches!(c.handle(None), Err(Error::Stopped)));
}

#[test]
fn while_prefilling_speech_is_dropped_and_a_failure_ends_it() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: Instant::now(), live_by: None };
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert!(matches!(c.phase, Phase::Prefilling { .. }));
    nothing(&t.llm);
    let failed = Spoken::Failed { turn: String::new(), error: "no model".into() };
    assert!(matches!(c.handle(Some(Input::Spoken(failed))), Err(Error::Llm(_))));
}

#[test]
fn pal_greets_once_it_listens_without_keeping_it_in_the_history() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    let context = c.persona.context().len();
    c.phase = Phase::Prefilling { since: Instant::now(), live_by: Some(Instant::now()) };
    c.handle(None).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    let greeting = Token::from_message(&next(&t.speech));
    assert_eq!((greeting.turn.as_str(), greeting.text.as_str()), ("turn-0", "Hallo Michael."));
    assert_eq!(Token::from_message(&next(&t.speech)).end, Some(End::Complete));
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Ready { .. })));
    assert!(events.try_recv().is_err(), "not said before the speech route took it");
    report(&mut c, Spoken::Said { turn: "turn-0".into(), text: greeting.text.clone(), at: Instant::now() });
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Said(s)) if s == greeting.text));
    report(&mut c, Spoken::Quiet);
    assert!(!c.greeting);
    assert_eq!(c.persona.context().len(), context);
    nothing(&t.llm);
}

#[test]
fn a_typed_line_stops_a_greeting_that_is_not_audible_yet() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.greet();
    next(&t.speech);
    next(&t.speech);
    c.handle(Some(Input::Typed(QUESTION.into()))).unwrap();
    assert_eq!(to_speaker(&t.speech), ("turn-0".into(), ToSpeaker::Stop));
    assert_eq!(reply_of(next(&t.llm)), "turn-1");
    assert!(!c.greeting);
    report(&mut c, Spoken::Said { turn: "turn-0".into(), text: "Hallo Michael.".into(), at: Instant::now() });
    assert!(!events.try_iter().any(|e| matches!(e, AgentEvent::Said(_))), "a late report of the stopped greeting");
}

#[test]
fn a_failed_greeting_is_reported_and_pal_keeps_listening() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.greet();
    report(&mut c, Spoken::Failed { turn: "turn-0".into(), error: "no voice".into() });
    assert!(matches!(events.try_recv(), Ok(AgentEvent::ReplyFailed(e)) if e == "no voice"));
    assert!(!c.greeting);
    assert!(matches!(c.phase, Phase::Listening));
}
