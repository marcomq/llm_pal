//! The phases over the topics: inputs go to `handle` as they would from `[pal.inbox]`, the tests read what reaches
//! `[pal.pipeline]` and `[pal.speech]`. `say` answers `[pal.stt]` with its text.
//! No models, no sound.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use mq_bridge::blocking_handler::{CancelHandle, HandlerContext, ThreadedHandler};
use mq_bridge::models::MemoryConfig;
use mq_bridge::{CanonicalMessage, Handled, get_or_create_channel};
use tokio::runtime::Runtime;

use super::barge_in::RESUME_AFTER;
use super::transcript::{MAX_WAITING, TRANSCRIPT_WAIT};
use super::unfinished::UNFINISHED_WAIT;
use super::*;
use crate::modules::audio_in::event::Features;
use crate::modules::{audio_in, audio_out, party, pipeline, stt, tts};
use crate::transport::{AUDIO_IN, AUDIO_OUT, Fact, Observers, PARTY, PIPELINE, ReplyEnd, Request, SPEECH, STT, Wire};

/// The topics are process-wide, so the tests take turns, `perf.rs` too: each turn starts on empty topics.
pub(crate) fn take_turn() -> (MutexGuard<'static, ()>, &'static Runtime) {
    static TURN: Mutex<()> = Mutex::new(());
    static RT: OnceLock<Runtime> = OnceLock::new();
    let turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    crate::transport::clear_topics();
    (turn, RT.get_or_init(|| Runtime::new().unwrap()))
}

/// What the conversation sends on a topic, in order. A send returns once the message is there, so nothing waits.
pub(super) struct Sent {
    topic: &'static str,
    read: RefCell<VecDeque<CanonicalMessage>>,
}

impl Sent {
    pub(super) fn next(&self) -> Option<CanonicalMessage> {
        let mut read = self.read.borrow_mut();
        read.extend(get_or_create_channel(&MemoryConfig::new(self.topic, None)).drain_messages());
        read.pop_front()
    }
}

/// What surrounds the conversation: its topics and the time.
pub(super) struct Topics {
    rt: &'static Runtime,
    pub(super) pipeline: Sent,
    pub(super) party: Sent,
    pub(super) speech: Sent,
    pub(super) audio_in: Sent,
    pub(super) audio_out: Sent,
    pub(super) stt: Sent,
    facts: Sent,
    /// What the conversation cancelled.
    pub(super) cancelled: CancelHandle,
    now: Arc<Mutex<Instant>>,
    _turn: MutexGuard<'static, ()>,
}

impl Topics {
    pub(super) fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    pub(super) fn wait(&self, time: Duration) {
        *self.now.lock().unwrap() += time;
    }

    /// What an observer has learned since the last call.
    pub(super) fn facts(&self) -> Vec<Fact> {
        std::iter::from_fn(|| self.facts.next()).map(|msg| Fact::from_message(&msg).unwrap()).collect()
    }
}

pub(super) fn topics() -> Topics {
    let (turn, rt) = take_turn();
    let sent = |topic| Sent { topic, read: RefCell::default() };
    let cancelled = ThreadedHandler::new(|_: CanonicalMessage, _: &HandlerContext| Ok(Handled::Ack)).cancel_handle();
    Topics {
        rt,
        pipeline: sent(PIPELINE),
        party: sent(PARTY),
        speech: sent(SPEECH),
        audio_in: sent(AUDIO_IN),
        audio_out: sent(AUDIO_OUT),
        stt: sent(STT),
        facts: sent("pal.events.test"),
        cancelled,
        now: Arc::new(Mutex::new(Instant::now())),
        _turn: turn,
    }
}

/// A listening conversation.
pub(super) fn pal(t: &Topics, barge_in: bool) -> (Conversation, Receiver<AgentEvent>) {
    pal_in(t, barge_in, false)
}

pub(super) fn pal_in(t: &Topics, barge_in: bool, party: bool) -> (Conversation, Receiver<AgentEvent>) {
    let cfg = Config { language: Language::German, barge_in, demo: false };
    let (tx, events) = channel();
    let transport = t
        .rt
        .block_on(Transport::connect(t.rt.handle().clone(), vec![t.cancelled.clone()], party, Observers::new(["test"])))
        .unwrap();
    let mut c = Conversation::new(cfg, Arc::default(), tx, transport, t.now());
    let now = t.now.clone();
    c.clock = Arc::new(move || *now.lock().unwrap());
    c.sent_at = t.now();
    c.phase = Phase::Listening;
    (c, events)
}

fn say(t: &Topics, c: &mut Conversation, text: &str, event: fn(Segment) -> Event, complete: bool) {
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
    c.handle(Input::Event(event(seg))).unwrap();
    transcribed(t, c, text);
}

/// Every transcript the conversation asks for is `text`.
fn transcribed(t: &Topics, c: &mut Conversation, text: &str) {
    while let Some(id) = asked(t) {
        c.handle(Input::Transcribed { id, text: Ok(text.into()) }).unwrap();
    }
}

/// The transcript the conversation waits for.
fn asked(t: &Topics) -> Option<u64> {
    let stt::In::Transcribe { id, .. } = stt::In::from_message(&t.stt.next()?).unwrap();
    Some(id)
}

fn report(c: &mut Conversation, spoken: Spoken) {
    c.handle(Input::Spoken(spoken)).unwrap();
}

fn next(sent: &Sent) -> CanonicalMessage {
    sent.next().expect("a message")
}

fn nothing(sent: &Sent) {
    assert!(sent.next().is_none(), "no message");
}

/// The next request for a reply; what is to be remembered or cut is left out.
fn request(sent: &Sent) -> Request {
    loop {
        if let pipeline::In::Request(request) = pipeline::In::from_message(&next(sent)).unwrap() {
            return request;
        }
    }
}

fn reply_of(sent: &Sent) -> String {
    match request(sent) {
        Request::Reply { turn, .. } => turn,
        other => panic!("not a reply: {other:?}"),
    }
}

fn to_speaker(sent: &Sent) -> tts::In {
    tts::In::from_message(&next(sent)).expect("a speaker message")
}

fn to_audio_out(sent: &Sent) -> audio_out::In {
    audio_out::In::from_message(&next(sent)).expect("an input of audio_out")
}

const QUESTION: &str = "Erzähl mir etwas über Vulkane in Island.";

#[test]
fn a_segment_is_answered_and_its_reply_followed_until_done() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    assert!(matches!(c.phase, Phase::Replying(_)));
    assert_eq!(c.shared.state.load(Ordering::Relaxed), State::Thinking as u8);

    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at: t.now() });
    assert_eq!(c.shared.state.load(Ordering::Relaxed), State::Speaking as u8);
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(c.phase, Phase::Listening));
    assert!(matches!(request(&t.pipeline), Request::Prefill));
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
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
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    let Request::Reply { turn, said, line } = request(&t.pipeline) else { panic!("a reply") };
    assert_eq!((turn.as_str(), &said[..], line.as_str()), ("turn-1", &[QUESTION.to_string()][..], QUESTION));
    assert!(matches!(c.phase, Phase::Replying(_)));
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Heard(line)) if line == QUESTION));
}

#[test]
fn a_typed_line_stops_the_running_reply_and_is_answered() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at: t.now() });
    c.handle(Input::Typed("Und in Italien?".into())).unwrap();
    assert_eq!(to_speaker(&t.speech), tts::In::Stop { turn: "turn-1".into() });
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 1 });
    assert!(matches!(request(&t.pipeline), Request::Prefill));
    assert_eq!(reply_of(&t.pipeline), "turn-2");
}

#[test]
fn a_reply_to_a_pause_is_held_until_the_segment_ends() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(to_speaker(&t.speech), tts::In::Hold { turn: "turn-1".into() });
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), tts::In::Release { turn: "turn-1".into() });
    nothing(&t.pipeline);
}

#[test]
fn a_held_reply_is_dropped_when_the_user_goes_on() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(to_speaker(&t.speech), tts::In::Hold { turn: "turn-1".into() });
    c.handle(Input::Event(Event::Resume)).unwrap();
    assert_eq!(to_speaker(&t.speech), tts::In::Discard { turn: "turn-1".into() });
    assert!(matches!(c.phase, Phase::Listening));

    assert_eq!(reply_of(&t.pipeline), "turn-1");
    let Request::ReadAhead { turn, text, .. } = request(&t.pipeline) else { panic!("a read-ahead") };
    assert_eq!((turn.as_str(), text.as_str()), ("turn-1", QUESTION));
}

#[test]
fn an_unfinished_sentence_waits_and_its_audio_goes_before_the_next() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, "Ich wollte fragen, ob", Event::Segment, false);
    assert!(matches!(c.phase, Phase::Unfinished { .. }));
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    assert_eq!(c.carry.as_ref().map(Vec::len), Some(1600));
    nothing(&t.pipeline);

    say(&t, &mut c, "Ich wollte fragen, ob Vulkane in Island wachsen und", Event::Segment, false);
    assert!(matches!(c.phase, Phase::Unfinished { .. }));
    t.wait(UNFINISHED_WAIT);
    c.handle(Input::Tick).unwrap();
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    assert!(c.carry.is_none());
}

#[test]
fn a_barge_in_pauses_the_voice_until_quiet() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    c.handle(Input::Tick).unwrap();
    t.wait(RESUME_AFTER);
    c.handle(Input::Tick).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume);
}

#[test]
fn words_after_a_barge_in_stop_the_last_reply() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    for (sentence, text) in [(1, "Feuer und Eis."), (2, "Und viel Wind.")] {
        report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence, text: text.into(), at: t.now() });
    }
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    request(&t.pipeline);

    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    say(&t, &mut c, "Moment, warte mal.", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), tts::In::Stop { turn: "turn-1".into() });
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 1 });
    assert_eq!(reply_of(&t.pipeline), "turn-2");
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)));
}

#[test]
fn a_barge_in_while_the_reply_is_generated_keeps_it_until_words_are_heard() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at: t.now() });
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });

    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    say(&t, &mut c, "", Event::Segment, true);
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume, "a cough: the reply goes on");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));
    nothing(&t.pipeline);

    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 2, text: "Und viel Wind.".into(), at: t.now() });
    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    say(&t, &mut c, "Moment, warte mal.", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), tts::In::Stop { turn: "turn-1".into() });
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 1 });
    assert!(matches!(request(&t.pipeline), Request::Prefill));
    assert_eq!(reply_of(&t.pipeline), "turn-2");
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
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.p.pcm.len() == 2 * 1600), "both parts in one");
}

#[test]
fn waiting_for_the_microphone_lets_stop_through() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: t.now(), live_by: None };
    report(&mut c, Spoken::Prefilled);
    assert!(matches!(c.phase, Phase::Prefilling { live_by: Some(_), .. }), "the microphone isn't live yet");
    c.shared.quit.store(true, Ordering::SeqCst);
    assert!(matches!(c.handle(Input::Tick), Err(Error::Stopped)));
    assert!(events.try_iter().next().is_none(), "no Ready after stop");
}

#[test]
fn going_on_before_the_reply_is_heard_answers_both_at_once() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);

    say(&t, &mut c, "", Event::Segment, true);
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume, "no words: the reply plays");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));

    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert_eq!(to_speaker(&t.speech), tts::In::Stop { turn: "turn-1".into() });
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 1 });
    assert_eq!(reply_of(&t.pipeline), "turn-2");
    assert!(matches!(&c.phase, Phase::Replying(r) if r.p.pcm.len() == 2 * 1600), "both speeches in one");
    assert!(c.carry.is_none());
}

#[test]
fn speech_over_the_voice_does_not_spoil_a_pending_question() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    let echo = |seg: Segment| Event::Segment(Segment { during_output: true, ..seg });
    say(&t, &mut c, "Feuer und Eis.", echo, true);
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Ignored)));

    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(request(&t.pipeline), Request::Prefill));
    transcribed(&t, &mut c, "Und was ist mit Hekla?");
    assert_eq!(reply_of(&t.pipeline), "turn-2");
}

#[test]
fn in_demo_mode_talk_does_not_stop_or_follow_a_running_reply() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.cfg.demo = true;
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Pause, false);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Ignored)));
    nothing(&t.speech);
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));

    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    assert!(matches!(request(&t.pipeline), Request::Prefill));
    nothing(&t.pipeline);
    say(&t, &mut c, "Und was ist mit Hekla?", Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-2", "the next question after it is answered");
}

#[test]
fn in_demo_mode_late_or_endless_talk_is_dropped() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    let late = t.now().checked_sub(MAX_LAG + Duration::from_millis(100)).unwrap();
    c.cfg.demo = true;
    c.sent_at = late;
    c.carry = Some(vec![0.0; 1600]);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert!(c.carry.is_none());
    c.sent_at = t.now();
    say(&t, &mut c, QUESTION, |seg| Event::Segment(Segment { forced_split: true, ..seg }), false);
    assert_eq!(events.try_iter().filter(|e| matches!(e, AgentEvent::Ignored)).count(), 2);
    nothing(&t.pipeline);

    c.cfg.demo = false;
    c.sent_at = late;
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1", "other modes answer it");
}

#[test]
fn the_next_request_to_the_model_cancels_a_read_ahead() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    c.handle(Input::Event(Event::Resume)).unwrap();
    assert_eq!(next(&t.pipeline).get_correlation_id(), Some("read-1"));
    assert!(!t.cancelled.is_cancelled("read-1"));
    say(&t, &mut c, QUESTION, Event::Pause, false);
    assert_eq!(reply_of(&t.pipeline), "turn-2");
    assert!(t.cancelled.is_cancelled("read-1"));
    c.handle(Input::Event(Event::Resume)).unwrap();
    assert_eq!(next(&t.pipeline).get_correlation_id(), Some("read-2"));
    assert!(!t.cancelled.is_cancelled("read-2"));
}

#[test]
fn a_lost_microphone_or_stop_ends_the_conversation() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    assert!(matches!(c.handle(Input::Event(Event::Lost)), Err(Error::Audio(_))));
    c.shared.quit.store(true, Ordering::SeqCst);
    assert!(matches!(c.handle(Input::Tick), Err(Error::Stopped)));
}

#[test]
fn while_prefilling_speech_is_dropped_and_a_failure_ends_it() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: t.now(), live_by: None };
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert!(matches!(c.phase, Phase::Prefilling { .. }));
    nothing(&t.pipeline);
    let failed = Spoken::Failed { turn: String::new(), error: "no model".into() };
    assert!(matches!(c.handle(Input::Spoken(failed)), Err(Error::Llm(_))));
}

#[test]
fn pal_greets_once_it_listens_without_keeping_it_in_the_history() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: t.now(), live_by: Some(t.now()) };
    c.handle(Input::Tick).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    let greet = pipeline::In::from_message(&next(&t.pipeline)).unwrap();
    assert_eq!(greet, pipeline::In::Greet { turn: "turn-0".into() });
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Ready { .. })));
    assert!(events.try_recv().is_err(), "not said before the speech route took it");
    report(&mut c, Spoken::Said { turn: "turn-0".into(), sentence: 1, text: "Hallo.".into(), at: t.now() });
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Said(s)) if s == "Hallo."));
    report(&mut c, Spoken::Ended { turn: "turn-0".into(), sentence: 1 });
    assert!(!c.greeting);
    nothing(&t.pipeline);
}

#[test]
fn a_typed_line_stops_a_greeting_that_is_not_audible_yet() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.greet();
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    assert_eq!(to_speaker(&t.speech), tts::In::Stop { turn: "turn-0".into() });
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 0 });
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    assert!(!c.greeting);
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Heard(_))), "nothing was said that could be interrupted");
    report(&mut c, Spoken::Said { turn: "turn-0".into(), sentence: 1, text: "Hallo Michael.".into(), at: t.now() });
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

#[test]
fn a_failed_reply_lets_the_sentence_that_already_plays_end() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at: t.now() });
    report(&mut c, Spoken::Failed { turn: "turn-1".into(), error: "gone".into() });
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::ReplyFailed(_))));
    assert!(c.speaking(), "its sentence is still to be heard");
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
    assert!(!c.speaking());
    assert!(t.audio_out.next().is_none(), "nothing stops the voice");
}

#[test]
fn a_stopped_sentence_reported_late_does_not_make_pal_speak_again() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at: t.now() });
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    assert!(!c.speaking());
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 2, text: "Und Wind.".into(), at: t.now() });
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    assert!(!c.speaking());
}

fn said(c: &mut Conversation, at: Instant) {
    report(c, Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Feuer und Eis.".into(), at });
}

fn outcomes(events: &Receiver<AgentEvent>) -> Vec<Option<u128>> {
    let done = events.try_iter().filter_map(|e| match e {
        AgentEvent::TurnDone { first_sentence_ms, .. } => Some(first_sentence_ms),
        _ => None,
    });
    done.collect()
}

#[test]
fn a_reply_is_reported_once_whether_its_voice_or_its_text_ends_first() {
    let turn = || "turn-1".to_string();
    for voice_first in [false, true] {
        for heard in [false, true] {
            let t = topics();
            let (mut c, events) = pal(&t, false);
            say(&t, &mut c, QUESTION, Event::Segment, true);
            said(&mut c, t.now());
            let mut order = vec![
                Spoken::Done { turn: turn() },
                Spoken::Audible { turn: turn(), sentence: 1, at: heard.then(|| t.now()) },
                Spoken::Ended { turn: turn(), sentence: 1 },
            ];
            if voice_first {
                order.rotate_left(1);
            }
            order.into_iter().for_each(|spoken| report(&mut c, spoken));
            let outcomes = outcomes(&events);
            assert_eq!(outcomes.len(), 1, "voice first: {voice_first}, heard: {heard}");
            assert_eq!(outcomes[0].is_some(), heard, "no time is made up");
            assert!(!c.speaking() && matches!(c.phase, Phase::Listening));
        }
    }
}

#[test]
fn a_reply_that_fails_while_its_voice_is_paused_goes_on_to_its_queued_end() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    said(&mut c, t.now());
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    report(&mut c, Spoken::Failed { turn: "turn-1".into(), error: "gone".into() });
    c.handle(Input::Tick).unwrap();
    t.wait(RESUME_AFTER);
    c.handle(Input::Tick).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume);
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
    assert!(!c.speaking());
}

#[test]
fn a_sentence_the_voice_failed_on_is_reported_and_the_reply_goes_on() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    said(&mut c, t.now());
    let unvoiced = |sentence| Spoken::Unvoiced { turn: "turn-1".into(), sentence, error: "no voice".into() };
    let failures = || events.try_iter().filter(|e| matches!(e, AgentEvent::ReplyFailed(e) if e == "no voice")).count();
    report(&mut c, unvoiced(1));
    assert_eq!(failures(), 1);
    assert!(matches!(c.phase, Phase::Replying(_)) && c.speaking());
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
    assert!(!c.speaking());
    report(&mut c, unvoiced(1));
    assert_eq!(failures(), 0, "of a sentence that is over");
}

#[test]
fn a_lost_voice_ends_the_conversation() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    let lost = c.handle(Input::Spoken(Spoken::AudioLost { error: "sound was lost".into() }));
    assert!(matches!(lost, Err(Error::Audio(_))));
}

#[test]
fn the_microphone_learns_once_when_the_voice_starts_and_when_it_falls_silent() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    let told = || t.audio_in.next().map(|msg| audio_in::In::from_message(&msg).unwrap());
    assert_eq!(told(), None);
    for sentence in [1, 2] {
        report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence, text: "Feuer.".into(), at: t.now() });
    }
    assert_eq!((told(), told()), (Some(audio_in::In::SetVoiceActive { active: true }), None));
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
    assert_eq!(told(), None, "the second sentence is still to come");
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 2 });
    assert_eq!((told(), told()), (Some(audio_in::In::SetVoiceActive { active: false }), None));
}

#[test]
fn pal_listens_once_the_microphone_delivers_sound() {
    let t = topics();
    let (mut c, events) = pal(&t, false);
    c.phase = Phase::Prefilling { since: t.now(), live_by: None };
    c.handle(Input::Event(Event::Opened { device: "Mikrofon".into() })).unwrap();
    report(&mut c, Spoken::Prefilled);
    c.handle(Input::Tick).unwrap();
    assert!(events.try_recv().is_err(), "no sound yet");
    c.handle(Input::Event(Event::Live)).unwrap();
    c.handle(Input::Tick).unwrap();
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Ready { device }) if device == "Mikrofon"));
}

/// Pal's first sentence is heard; `done`: the reply is complete, too.
fn speaking_pal(t: &Topics, done: bool) -> (Conversation, Receiver<AgentEvent>) {
    let (mut c, events) = pal(t, true);
    say(t, &mut c, QUESTION, Event::Segment, true);
    request(&t.pipeline);
    said(&mut c, t.now());
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    if done {
        report(&mut c, Spoken::Done { turn: "turn-1".into() });
        request(&t.pipeline);
    }
    (c, events)
}

/// The microphone lagged behind: it heard a whole utterance before it learned that Pal speaks.
#[test]
fn speech_over_the_voice_interrupts_it_even_if_the_microphone_did_not_know() {
    for done in [false, true] {
        let t = topics();
        let (mut c, events) = speaking_pal(&t, done);
        c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
        assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause, "reply done: {done}");
        say(&t, &mut c, "Moment, warte mal.", Event::Segment, true);
        assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Stop { turn: 1 });
        assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)));
    }
}

#[test]
fn a_barge_in_after_the_start_of_the_speech_pauses_only_once() {
    let t = topics();
    let (mut c, _events) = speaking_pal(&t, false);
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    nothing(&t.audio_out);
}

fn segment() -> Input {
    let features = Features::default();
    Input::Event(Event::Segment(Segment {
        id: 1,
        start_ms: 0,
        end_ms: 1000,
        forced_split: false,
        during_output: false,
        turn_complete: true,
        silence_ms: 400,
        features,
        pcm: vec![0.0; 1600],
    }))
}

#[test]
fn what_comes_during_a_transcription_is_handled_after_it_in_order() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    let id = asked(&t).expect("a request");
    for line in ["Und in Italien?", "Und in Japan?"] {
        c.handle(Input::Typed(line.into())).unwrap();
    }
    c.handle(Input::Transcribed { id: id + 1, text: Ok("an answer nobody waits for".into()) }).unwrap();
    nothing(&t.pipeline);

    c.handle(Input::Transcribed { id, text: Ok(QUESTION.into()) }).unwrap();
    let asked: Vec<String> = std::iter::from_fn(|| t.pipeline.next())
        .filter_map(|msg| match pipeline::In::from_message(&msg).unwrap() {
            pipeline::In::Request(Request::Reply { line, .. }) => Some(line),
            _ => None,
        })
        .collect();
    let lines = [QUESTION, "Und in Italien?", "Und in Japan?"];
    assert!(asked.len() == 3 && asked.iter().zip(lines).all(|(a, l)| a.contains(l)), "{asked:?}");
}

#[test]
fn a_transcription_that_failed_leaves_pal_listening() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    let id = asked(&t).expect("a request");
    c.handle(Input::Transcribed { id, text: Err("no model".into()) }).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    say(&t, &mut c, QUESTION, Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
}

#[test]
fn a_stop_and_a_lost_microphone_do_not_wait_for_the_transcript() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    assert!(matches!(c.handle(Input::Event(Event::Lost)), Err(Error::Audio(_))));
    c.shared.quit.store(true, Ordering::SeqCst);
    assert!(matches!(c.handle(Input::Tick), Err(Error::Stopped)));
}

#[test]
fn a_transcript_that_never_comes_ends_the_conversation() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    t.wait(TRANSCRIPT_WAIT - Duration::from_millis(1));
    c.handle(Input::Tick).unwrap();
    t.wait(Duration::from_millis(1));
    assert!(matches!(c.handle(Input::Tick), Err(Error::Stt(_))));
}

/// Each transcript comes in time, but the speech comes faster.
#[test]
fn speech_that_piles_up_ends_the_conversation() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    let mut most = 0;
    let error = (0..10 * MAX_WAITING).find_map(|_| {
        let id = asked(&t).expect("a request");
        let inputs = [segment(), segment(), Input::Transcribed { id, text: Ok(String::new()) }];
        let end = inputs.into_iter().find_map(|input| c.handle(input).err());
        most = most.max(c.waiting.len());
        end
    });
    assert!(matches!(error, Some(Error::Stt(_))) && most <= MAX_WAITING, "{most} inputs waited");
}

#[test]
fn a_late_or_repeated_transcript_is_ignored() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    c.handle(segment()).unwrap();
    let first = asked(&t).expect("a request");
    c.handle(segment()).unwrap();
    assert!(asked(&t).is_none(), "the second one waits");
    c.handle(Input::Transcribed { id: first, text: Ok(String::new()) }).unwrap();
    let second = asked(&t).expect("the second one's request");
    c.handle(Input::Transcribed { id: first, text: Ok("noch einmal".into()) }).unwrap();
    nothing(&t.pipeline);
    for _ in 0..2 {
        c.handle(Input::Transcribed { id: second, text: Ok(QUESTION.into()) }).unwrap();
    }
    assert_eq!(reply_of(&t.pipeline), "turn-1");
    nothing(&t.pipeline);
}

#[test]
fn a_reply_to_a_pause_is_dropped_if_the_user_went_on_during_its_transcription() {
    let t = topics();
    let (mut c, _events) = pal(&t, false);
    let Input::Event(Event::Segment(pause)) = segment() else { unreachable!() };
    c.handle(Input::Event(Event::Pause(Segment { turn_complete: false, ..pause }))).unwrap();
    c.handle(Input::Event(Event::Resume)).unwrap();
    transcribed(&t, &mut c, QUESTION);
    assert_eq!(to_speaker(&t.speech), tts::In::Hold { turn: "turn-1".into() });
    assert_eq!(to_speaker(&t.speech), tts::In::Discard { turn: "turn-1".into() });
    nothing(&t.speech);
    assert!(matches!(c.phase, Phase::Listening));
}

#[test]
fn a_sentence_reported_during_the_transcription_that_ends_its_turn_is_not_shown() {
    let t = topics();
    let (mut c, events) = speaking_pal(&t, false);
    c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
    c.handle(segment()).unwrap();
    report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence: 2, text: "Zu spät.".into(), at: t.now() });
    transcribed(&t, &mut c, "Moment, warte mal.");
    assert!(events.try_iter().all(|e| !matches!(e, AgentEvent::Said(text) if text == "Zu spät.")));
    assert!(!c.speaking());
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-2"));
}

/// What the memory is told about turns, without the requests.
fn told(t: &Topics) -> Vec<pipeline::In> {
    std::iter::from_fn(|| t.pipeline.next())
        .map(|msg| pipeline::In::from_message(&msg).unwrap())
        .filter(|input| !matches!(input, pipeline::In::Request(_)))
        .collect()
}

#[test]
fn the_memory_gets_each_finished_turn_and_what_was_heard_of_an_interrupted_one() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    for (sentence, text) in [(1, "Feuer und Eis."), (2, "Und viel Wind.")] {
        report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence, text: text.into(), at: t.now() });
    }
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    assert!(told(&t).is_empty());
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    let [pipeline::In::Remember { turn, line, reply }] = &told(&t)[..] else { panic!("one turn") };
    assert!(line.starts_with(QUESTION));
    assert_eq!((turn.as_str(), reply.as_str()), ("turn-1", "Feuer und Eis. Und viel Wind."));
    c.handle(Input::Typed("Und in Italien?".into())).unwrap();
    assert_eq!(told(&t), [pipeline::In::Cut { turn: "turn-1".into(), heard: "Feuer und Eis.".into() }]);
}

#[test]
fn a_typed_line_over_a_running_reply_leaves_only_what_was_heard_in_the_memory() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    for (sentence, text) in [(1, "Feuer und Eis."), (2, "Und viel Wind.")] {
        report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence, text: text.into(), at: t.now() });
    }
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    c.handle(Input::Typed("Und in Italien?".into())).unwrap();
    let (turn, line, reply) = ("turn-1".into(), QUESTION.into(), "Feuer und Eis. Und viel Wind.".into());
    let cut = pipeline::In::Cut { turn: "turn-1".into(), heard: "Feuer und Eis.".into() };
    assert_eq!(told(&t), [pipeline::In::Remember { turn, line, reply }, cut]);
    assert!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)));
}

fn told_party(t: &Topics) -> Vec<party::In> {
    std::iter::from_fn(|| t.party.next()).map(|msg| party::In::from_message(&msg).unwrap()).collect()
}

#[test]
fn talk_that_is_not_for_pal_is_shown_but_not_answered() {
    let t = topics();
    let (mut c, events) = pal_in(&t, false, true);
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    c.handle(segment()).unwrap();
    let id = asked(&t).expect("a request");
    c.handle(Input::Overheard { id, text: "Das Essen ist gut.".into() }).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    nothing(&t.pipeline);
    assert!(matches!(events.try_recv(), Ok(AgentEvent::Heard(line)) if line.starts_with("Das Essen")));
    let overheard = party::In::Overheard { text: "Das Essen ist gut.".into() };
    assert_eq!(told_party(&t), [party::In::SpeechStarted { ms_ago: 0 }, overheard]);
}

#[test]
fn a_quiet_room_gets_a_remark_unless_someone_has_begun_to_speak() {
    let t = topics();
    let (mut c, _events) = pal_in(&t, false, true);
    let quiet = || Input::Quiet { talk: vec!["Prost!".into(), "Das Essen ist gut.".into()], prompt: "Sag was.".into() };
    c.handle(Input::Event(Event::Hearing(true))).unwrap();
    c.handle(quiet()).unwrap();
    nothing(&t.pipeline);
    c.handle(Input::Event(Event::Hearing(false))).unwrap();
    c.handle(quiet()).unwrap();
    let Request::Reply { said, line, .. } = request(&t.pipeline) else { panic!("a reply") };
    assert_eq!((said.len(), line.as_str()), (2, "Sag was."));
    let hearing = |active| party::In::Hearing { active };
    assert_eq!(told_party(&t), [hearing(true), hearing(false), party::In::Answered]);
}

#[test]
fn a_silence_reported_while_new_talk_is_transcribed_gets_no_remark() {
    let t = topics();
    let (mut c, _events) = pal_in(&t, false, true);
    c.handle(segment()).unwrap();
    let id = asked(&t).expect("a request");
    c.handle(Input::Quiet { talk: vec!["Prost!".into()], prompt: "Sag was.".into() }).unwrap();
    c.handle(Input::Overheard { id, text: "Das Essen ist gut.".into() }).unwrap();
    assert!(matches!(c.phase, Phase::Listening));
    nothing(&t.pipeline);
    assert_eq!(told_party(&t), [party::In::Overheard { text: "Das Essen ist gut.".into() }]);
}

#[test]
fn party_mode_learns_when_speech_began_that_waited_for_a_transcript() {
    let t = topics();
    let (mut c, _events) = pal_in(&t, false, true);
    c.handle(segment()).unwrap();
    let id = asked(&t).expect("a request");
    c.receive(Input::Event(Event::SpeechStart { at_ms: 0 }), t.now()).unwrap();
    t.wait(Duration::from_secs(1));
    c.receive(Input::Transcribed { id, text: Ok(String::new()) }, t.now()).unwrap();
    assert_eq!(told_party(&t), [party::In::SpeechStarted { ms_ago: 1000 }]);
}

#[test]
fn party_mode_learns_when_the_voice_and_a_question_end() {
    let t = topics();
    let (mut c, _events) = pal_in(&t, false, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    report(
        &mut c,
        Spoken::Said { turn: "turn-1".into(), sentence: 1, text: "Kennst du den Ätna?".into(), at: t.now() },
    );
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, Spoken::Done { turn: "turn-1".into() });
    report(&mut c, Spoken::Ended { turn: "turn-1".into(), sentence: 1 });
    let voice = |active| party::In::Voice { active };
    let replied = party::In::Replied { question: true, voice_active: true };
    assert_eq!(told_party(&t), [party::In::Answered, voice(true), replied, voice(false)]);
}

/// Runs `test` with the conversation trace switched on, and returns its lines from the turn's number on.
fn traced(test: impl FnOnce()) -> Vec<String> {
    let (mut read, write) = std::io::pipe().unwrap();
    let log = tracing_subscriber::fmt()
        .with_env_filter(format!("{TRACE}=debug"))
        .with_ansi(false)
        .with_writer(Mutex::new(write))
        .finish();
    tracing::subscriber::with_default(log, test);
    let mut lines = String::new();
    std::io::Read::read_to_string(&mut read, &mut lines).unwrap();
    lines.lines().map(|line| line.split_once("pal::trace: ").unwrap().1.to_string()).collect()
}

#[test]
fn the_trace_says_why_a_reply_paused_went_on_and_ended_but_not_what_was_said() {
    let t = topics();
    let lines = traced(|| {
        let (mut c, _events) = pal(&t, true);
        say(&t, &mut c, QUESTION, Event::Pause, true);
        say(&t, &mut c, QUESTION, Event::Segment, true);
        for (sentence, text) in [(1, "Feuer und Eis."), (2, "Und viel Wind.")] {
            report(&mut c, Spoken::Said { turn: "turn-1".into(), sentence, text: text.into(), at: t.now() });
        }
        report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
        report(&mut c, Spoken::Done { turn: "turn-1".into() });
        for words in ["", "Moment, warte mal."] {
            c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
            say(&t, &mut c, words, Event::Segment, true);
        }
    });
    let expected = [
        "reply to a pause asked for, held turn=1",
        "held reply released turn=1",
        "voice paused: the user speaks turn=1",
        "nothing understood turn=1",
        "voice goes on: no words turn=1",
        "voice paused: the user speaks turn=1",
        "interrupted turn=1 heard=1 of=2",
        "reply asked for turn=2",
    ];
    assert_eq!(lines, expected);
}

#[test]
fn a_mhm_over_the_voice_lets_it_go_on_but_after_his_question_it_is_an_answer() {
    for (sentence, words, answered) in [
        ("Feuer und Eis.", "Mm-hmm.", false),
        ("Feuer und Eis.", "Ja.", false),
        ("Feuer und Eis.", "Ja, aber warum?", true),
        ("Willst du mehr hören?", "Ja.", true),
    ] {
        for done in [false, true] {
            let t = topics();
            let (mut c, events) = pal(&t, true);
            say(&t, &mut c, QUESTION, Event::Segment, true);
            request(&t.pipeline);
            let turn = || "turn-1".to_string();
            report(&mut c, Spoken::Said { turn: turn(), sentence: 1, text: sentence.into(), at: t.now() });
            report(&mut c, Spoken::Said { turn: turn(), sentence: 2, text: "Noch nicht gehört?".into(), at: t.now() });
            report(&mut c, Spoken::Audible { turn: turn(), sentence: 1, at: Some(t.now()) });
            if done {
                report(&mut c, Spoken::Done { turn: turn() });
                request(&t.pipeline);
            }
            events.try_iter().for_each(drop);

            c.handle(Input::Event(Event::BargeIn { at_ms: 0 })).unwrap();
            assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
            say(&t, &mut c, words, Event::Pause, true);
            say(&t, &mut c, words, Event::Segment, true);
            let context = format!("{words} after {sentence}, reply done: {done}");
            assert_eq!(events.try_iter().any(|e| matches!(e, AgentEvent::Interrupted)), answered, "{context}");
            if !answered {
                assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume, "{context}");
                nothing(&t.pipeline);
            }
        }
    }
}

#[test]
fn a_mhm_before_the_reply_is_heard_does_not_replace_it() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    say(&t, &mut c, QUESTION, Event::Segment, true);
    request(&t.pipeline);
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Pause);
    say(&t, &mut c, "Mm-hmm.", Event::Segment, true);
    assert_eq!(to_audio_out(&t.audio_out), audio_out::In::Resume);
    assert!(matches!(&c.phase, Phase::Replying(r) if r.id == "turn-1"));
    nothing(&t.pipeline);
}

#[test]
fn a_mhm_while_pal_is_silent_is_answered() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    say(&t, &mut c, "Mm-hmm.", Event::Segment, true);
    assert_eq!(reply_of(&t.pipeline), "turn-1");
}

fn happened(t: &Topics) -> Vec<Happened> {
    t.facts().into_iter().map(|fact| fact.what).collect()
}

#[test]
fn an_observer_learns_how_each_reply_ended_and_that_the_voice_was_cut_off_after_it() {
    use Happened::*;
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    let done = |turn: &str| Spoken::Done { turn: turn.into() };
    let said = |turn: &str, sentence, now| Spoken::Said { turn: turn.into(), sentence, text: "Feuer.".into(), at: now };

    // Generated to its end, and cut off by a typed line while it still plays.
    c.handle(Input::Event(Event::SpeechStart { at_ms: 0 })).unwrap();
    say(&t, &mut c, QUESTION, Event::Segment, true);
    report(&mut c, said("turn-1", 1, t.now()));
    report(&mut c, Spoken::Audible { turn: "turn-1".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, done("turn-1"));
    let complete = ReplyEnded { turn: 1, how: ReplyEnd::Complete };
    assert_eq!(happened(&t), [SpeechStarted, TranscriptReady { transcript: 1 }, ReplyStarted { turn: 1 }, complete]);
    report(&mut c, Spoken::Unvoiced { turn: "turn-1".into(), sentence: 1, error: "no voice".into() });
    assert_eq!(happened(&t), [VoiceFailed { turn: 1 }], "the reply is complete all the same");
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    assert_eq!(happened(&t), [Interrupted { turn: 1 }, ReplyStarted { turn: 2 }], "a typed line is no speech");

    // Interrupted while it is generated, then one that fails.
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    let stopped = ReplyEnded { turn: 2, how: ReplyEnd::Stopped };
    assert_eq!(happened(&t), [stopped, ReplyStarted { turn: 3 }], "no voice yet to interrupt");
    report(&mut c, Spoken::Failed { turn: "turn-3".into(), error: "gone".into() });
    assert_eq!(happened(&t), [ReplyEnded { turn: 3, how: ReplyEnd::Failed }]);

    // Held for a pause and never heard, as the user goes on.
    say(&t, &mut c, QUESTION, Event::Pause, true);
    c.handle(Input::Event(Event::Resume)).unwrap();
    let dropped = ReplyEnded { turn: 4, how: ReplyEnd::Dropped };
    assert_eq!(happened(&t), [TranscriptReady { transcript: 2 }, ReplyStarted { turn: 4 }, dropped]);
}

#[test]
fn an_observer_learns_that_a_heard_greeting_was_cut_off_though_it_is_no_reply() {
    let t = topics();
    let (mut c, _events) = pal(&t, true);
    c.greet();
    report(&mut c, Spoken::Said { turn: "turn-0".into(), sentence: 1, text: "Ich höre.".into(), at: t.now() });
    report(&mut c, Spoken::Audible { turn: "turn-0".into(), sentence: 1, at: Some(t.now()) });
    report(&mut c, Spoken::Done { turn: "turn-0".into() });
    assert!(c.greeting && happened(&t).is_empty(), "it still plays");
    c.handle(Input::Typed(QUESTION.into())).unwrap();
    assert_eq!(happened(&t), [Happened::Interrupted { turn: 0 }, Happened::ReplyStarted { turn: 1 }]);
}

#[test]
fn a_greeting_without_a_word_is_over_when_it_is_done() {
    let t = topics();
    let (mut c, events) = pal(&t, true);
    c.greet();
    report(&mut c, Spoken::Done { turn: "turn-0".into() });
    assert!(!c.greeting && events.try_recv().is_err());
}
