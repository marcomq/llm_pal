//! The app from a typed line to its reply, started as Godot starts it: the same loading, routes and handlers. Only the
//! model's replies are scripted, and nothing makes a sound. No model file and no device is there.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

use mq_bridge::Caller;
use mq_bridge::models::Endpoint;

use super::*;
use crate::conversation::input::Spoken;
use crate::conversation::tests::take_turn;
use crate::modules::audio_in::{self, Features, Segment};
use crate::modules::llm::remote_llm::Provider;
use crate::modules::persona::DEFAULT_NAME;
use crate::modules::{Context, Module, llm, tts};
use crate::transport::{End, Message, Role, SPEECH, Token, Transport, Wire};

pub(super) const QUESTION: &str = "Erzähl mir etwas über Vulkane in Island.";

fn start(profile: Profile) -> Agent {
    Agent::start(config(profile))
}

pub(super) fn config(profile: Profile) -> AgentConfig {
    AgentConfig {
        profile,
        model_dir: "no-such-folder".into(),
        smart_turn: true,
        stt_model: String::new(),
        llm_model: String::new(),
        clear_llm_cache: false,
        voice: "juergen".into(),
        fish: None,
        barge_in: true,
        language: Language::German,
        user_name: DEFAULT_NAME.into(),
        remote: None,
        fallback: false,
        party: false,
        demo: false,
        persona: None,
    }
}

fn text(replies: &[&str]) -> Agent {
    greeted(Profile::text(Llm::Scripted(replies.iter().map(|r| r.to_string()).collect())))
}

fn greeted(profile: Profile) -> Agent {
    let agent = start(profile);
    let event = next(&agent);
    assert!(matches!(&event, AgentEvent::Ready { .. }), "{event:?}");
    assert!(matches!(next(&agent), AgentEvent::Said(_)), "the greeting");
    agent
}

pub(super) fn next(agent: &Agent) -> AgentEvent {
    agent.events.recv_timeout(Duration::from_secs(10)).expect("an event")
}

/// A line typed before the last sentence has ended interrupts it first, as in the app.
fn type_line(agent: &Agent, line: &str) {
    agent.type_line(line);
    heard(agent, line);
}

fn heard(agent: &Agent, line: &str) {
    let event = match next(agent) {
        AgentEvent::Interrupted => next(agent),
        event => event,
    };
    assert!(matches!(&event, AgentEvent::Heard(heard) if heard.starts_with(line)), "{event:?}");
}

/// `line` is answered with `sentences`, once.
fn answers(agent: &Agent, line: &str, sentences: &[&str]) {
    type_line(agent, line);
    replies(agent, sentences);
}

fn replies(agent: &Agent, sentences: &[&str]) {
    for sentence in sentences {
        let event = next(agent);
        assert!(matches!(&event, AgentEvent::Said(said) if said == sentence), "{event:?}");
    }
    let event = next(agent);
    assert!(
        matches!(&event, AgentEvent::TurnDone { reply, first_sentence_ms: None, .. } if *reply == sentences.join(" ")),
        "a reply nobody hears has no audible time: {event:?}"
    );
}

pub(super) fn ends(agent: &Agent) {
    agent.stop();
    finishes(agent);
}

/// Nothing more is reported and the agent's thread ends.
fn finishes(agent: &Agent) {
    let end = agent.events.recv_timeout(Duration::from_secs(10));
    assert!(matches!(end, Err(RecvTimeoutError::Disconnected)), "{end:?}");
    let since = Instant::now();
    while !agent.is_finished() {
        assert!(since.elapsed() < Duration::from_secs(10), "the agent's thread still runs");
        std::thread::yield_now();
    }
    assert!(agent.shared.inbox().is_none(), "a finished Pal could still type into the next one");
}

#[test]
fn typed_lines_are_answered_one_after_the_other_without_model_or_device() {
    let _turn = take_turn();
    let agent = text(&["Feuer und Eis. Und Wind.", "Den Ätna."]);
    answers(&agent, QUESTION, &["Feuer und Eis.", "Und Wind."]);
    answers(&agent, "Und welche Vulkane gibt es in Italien?", &["Den Ätna."]);
    ends(&agent);
}

#[test]
fn a_failed_reply_is_reported_and_pal_goes_on() {
    let _turn = take_turn();
    let agent = text(&[]);
    for _ in 0..2 {
        type_line(&agent, QUESTION);
        assert!(matches!(next(&agent), AgentEvent::ReplyFailed(e) if e.contains("no reply left")));
    }
    ends(&agent);
}

#[test]
fn a_stopped_pal_can_start_again() {
    let _turn = take_turn();
    for reply in ["Feuer und Eis.", "Und Wind."] {
        let agent = text(&[reply]);
        answers(&agent, QUESTION, &[reply]);
        ends(&agent);
    }
}

#[test]
fn choices_that_do_not_go_together_are_refused_before_anything_loads() {
    let voice = Profile::voice(Llm::Scripted(Vec::new()));
    let deaf = Profile { stt: Stt::None, ..voice.clone() };
    let silent = Profile { audio_out: AudioOut::Capture, ..voice };
    for profile in [deaf, silent] {
        let agent = start(profile);
        assert!(matches!(next(&agent), AgentEvent::Failed(e) if e.starts_with("profile: the microphone needs")));
        finishes(&agent);
    }
}

#[test]
fn pal_starts_after_a_failed_start() {
    let _turn = take_turn();
    let profile = Profile::text(Llm::Model);
    let server = RemoteConfig {
        provider: Provider::Ollama,
        url: "no url".into(),
        model: "none".into(),
        api_key: String::new(),
        effort: String::new(),
    };
    let agent = Agent::start(AgentConfig { remote: Some(server), ..config(profile) });
    let event = next(&agent);
    assert!(matches!(&event, AgentEvent::Failed(e) if e.contains("'url' must start with")), "{event:?}");
    finishes(&agent);

    let agent = text(&["Feuer und Eis."]);
    answers(&agent, QUESTION, &["Feuer und Eis."]);
    ends(&agent);
}

fn segment() -> CanonicalMessage {
    Input::Event(audio_in::Out::Segment(speech())).to_message()
}

pub(super) fn speech() -> Segment {
    Segment {
        id: 1,
        start_ms: 0,
        end_ms: 1000,
        forced_split: false,
        during_output: false,
        turn_complete: true,
        silence_ms: 400,
        features: Features::default(),
        pcm: vec![0.0; 16_000],
    }
}

/// Speech goes through the route of `stt`; the test is the microphone.
#[test]
fn speech_is_transcribed_and_answered_and_a_failed_transcription_is_survived() {
    let _turn = take_turn();
    let profile = Profile {
        stt: Stt::Scripted(vec![QUESTION.into()]),
        ..Profile::text(Llm::Scripted(vec!["Feuer und Eis.".into(), "Den Ätna.".into()]))
    };
    let agent = greeted(profile);
    let speak = || agent.shared.inbox().as_ref().unwrap().blocking_send(segment()).unwrap();
    speak();
    heard(&agent, QUESTION);
    replies(&agent, &["Feuer und Eis."]);
    // The script is empty now.
    speak();
    answers(&agent, QUESTION, &["Den Ätna."]);
    ends(&agent);
}

/// The deployed routes; the test is the conversation, so it also sees what that would ignore.
#[test]
fn a_late_token_of_a_stopped_reply_is_not_said() {
    let _turn = take_turn();
    let rt = tokio::runtime::Runtime::new().unwrap();
    type Stop = fn(&Transport, &str) -> Result<()>;
    let stops: [(Stop, bool); 2] = [(Transport::discard, true), (Transport::interrupt, false)];
    for (fixed, (stop, held)) in [true, false].into_iter().flat_map(|f| stops.map(|s| (f, s))) {
        let cfg = config(Profile::text(Llm::Scripted(vec!["Den Ätna.".into(); 2])));
        let persona = Persona::load(None, cfg.language, &cfg.user_name);
        let (parts, _) = load::load(&cfg, &Shared::default(), &persona, rt.handle()).unwrap();
        let ((to_test, transport), (seen, reports)) = (channel(), channel());
        let running = wiring::deploy(rt.handle(), parts, move |transport| {
            to_test.send(transport).unwrap();
            Ok(move |msg: CanonicalMessage, _: &HandlerContext| {
                if let Ok(Input::Spoken(spoken)) = Input::from_message(&msg) {
                    let _ = seen.send(spoken);
                }
                Ok(Handled::Ack)
            })
        });
        let (_running, transport) = (running.unwrap(), transport.recv().unwrap());
        let speech = rt.block_on(crate::transport::publisher(SPEECH)).unwrap();
        let late = || {
            for token in [Token::piece("turn-1", 0, "Zu spät. Und"), Token::last("turn-1", 1, End::Complete, "")] {
                speech.blocking_send(tts::In::Token(token).to_message()).unwrap();
            }
        };

        let question = || vec![Message::new(Role::User, QUESTION)];
        if held {
            transport.hold("turn-1").unwrap();
        }
        if fixed {
            transport.say("turn-1", "Ein Witz. Noch einer.").unwrap();
        } else {
            transport.reply("turn-1", question()).unwrap();
        }
        stop(&transport, "turn-1").unwrap();
        late();
        transport.reply("turn-2", question()).unwrap();
        late();
        let mut said = Vec::new();
        loop {
            match reports.recv_timeout(Duration::from_secs(10)).expect("a report") {
                Spoken::Said { turn, text, .. } => said.push((turn, text)),
                Spoken::Done { turn } if turn == "turn-2" => break,
                _ => {}
            }
        }
        assert!(said.iter().all(|(_, text)| !text.contains("spät")), "{said:?}");
        let answer: Vec<_> = said.iter().filter(|(turn, _)| turn == "turn-2").map(|(_, text)| text.as_str()).collect();
        assert_eq!(answer, ["Den Ätna."]);
    }
}

#[test]
fn in_party_mode_only_a_line_for_pal_is_answered() {
    let _turn = take_turn();
    let profile = Profile {
        stt: Stt::Scripted(vec!["Das Essen ist gut.".into(), format!("Kitt, {QUESTION}"), "Erzähl einen Witz.".into()]),
        ..Profile::text(Llm::Scripted(vec!["Feuer und Eis.".into()]))
    };
    for _ in 0..2 {
        let agent = Agent::start(AgentConfig { party: true, ..config(profile.clone()) });
        assert!(matches!(next(&agent), AgentEvent::Ready { .. }));
        assert!(matches!(next(&agent), AgentEvent::Said(_)), "the greeting");
        let speak = || agent.shared.inbox().as_ref().unwrap().blocking_send(segment()).unwrap();
        speak();
        heard(&agent, "Das Essen ist gut.");
        speak();
        heard(&agent, "Kitt, ");
        replies(&agent, &["Feuer und Eis."]);
        speak();
        heard(&agent, "Erzähl einen Witz.");
        assert!(matches!(next(&agent), AgentEvent::Said(_)), "a joke needs no model, whose script is empty");
        // Some jokes have more than one sentence.
        while !matches!(next(&agent), AgentEvent::TurnDone { .. }) {}
        ends(&agent);
    }
}

/// Parakeet's route starts while the other parts load; if one of them fails, nothing else would stop it.
#[test]
fn a_failed_start_leaves_no_route_behind() {
    let _turn = take_turn();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let route = Route::new(Endpoint::new_memory("test.parakeet", 1), Endpoint::new_response());
    rt.block_on(Caller::deploy(PARAKEET_ROUTE, route)).unwrap();
    let dir = std::env::temp_dir().join(format!("pal-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("broken.gguf"), "no model").unwrap();

    let cfg = config(Profile::text(Llm::Model));
    let agent = Agent::start(AgentConfig { model_dir: dir.clone(), llm_model: "broken.gguf".into(), ..cfg });
    // Before it reads the file, llama.cpp compiles its Metal code: 27 s on CI's Mac.
    let event = agent.events.recv_timeout(Duration::from_secs(180)).expect("an event");
    assert!(matches!(&event, AgentEvent::Failed(e) if e.starts_with("llm:")), "{event:?}");
    finishes(&agent);
    std::fs::remove_dir_all(dir).unwrap();
    assert!(Caller::get(PARAKEET_ROUTE).is_none(), "Parakeet's route still runs");
}

/// As a UI restarts Pal after saving its settings, twice in a row and without waiting.
#[test]
fn a_restart_waits_for_the_last_run_and_only_the_last_start_counts() {
    let _turn = take_turn();
    let dir = std::env::temp_dir().join(format!("pal-restart-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cache = dir.join("some.gguf.1.state");
    std::fs::write(&cache, "old").unwrap();
    let named = |name: &str, clear_llm_cache| AgentConfig {
        user_name: name.into(),
        model_dir: dir.clone(),
        clear_llm_cache,
        ..config(Profile::text(Llm::Scripted(Vec::new())))
    };
    let greeting = |pal: &mut Runner| {
        let since = Instant::now();
        loop {
            match pal.poll() {
                Some(AgentEvent::Said(greeting)) => return greeting,
                Some(AgentEvent::Ready { .. }) => {}
                Some(event) => panic!("{event:?}"),
                None => std::thread::yield_now(),
            }
            assert!(since.elapsed() < Duration::from_secs(10), "no greeting");
        }
    };

    let mut pal = Runner::default();
    assert!(matches!(pal.state(), State::Stopped));
    pal.start(named("Anna", false));
    assert!(greeting(&mut pal).contains("Anna"));

    pal.start(named("Ben", true));
    let waits = pal.stopping.is_some();
    assert_eq!(pal.running().is_none(), waits, "two at once");
    assert_eq!(cache.exists(), waits, "the last run may still use it");
    assert!(matches!(pal.state(), State::Loading), "a waiting start is no stopped Pal");
    pal.stop();
    pal.start(named("Clara", false));
    assert!(greeting(&mut pal).contains("Clara"));
    assert!(!cache.exists(), "Ben's start never ran, but its cache is still stale");

    pal.start(named("Dora", false));
    pal.stop();
    let since = Instant::now();
    while pal.stopping.is_some() {
        assert!(pal.poll().is_none() && since.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    assert!(pal.running().is_none() && matches!(pal.state(), State::Stopped), "a stop also ends a waiting start");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Pocket makes the sound, `Capture` takes it: no device opens and nothing is heard.
#[test]
#[ignore = "needs models/"]
fn pocket_speaks_the_reply_into_the_capture() {
    let _turn = take_turn();
    let models = concat!(env!("CARGO_MANIFEST_DIR"), "/../../models");
    let profile = Profile { tts: Tts::Pocket, ..Profile::text(Llm::Scripted(vec!["Feuer und Eis. Und Wind.".into()])) };
    let agent = Agent::start(AgentConfig { model_dir: models.into(), ..config(profile) });
    let ready = agent.events.recv_timeout(Duration::from_secs(60)).expect("an event");
    assert!(matches!(&ready, AgentEvent::Ready { .. }), "{ready:?}");
    assert!(matches!(next(&agent), AgentEvent::Said(_)), "the greeting");
    answers(&agent, QUESTION, &["Feuer und Eis.", "Und Wind."]);
    ends(&agent);
}

/// The local model answers typed lines through the whole app, without sound. Its saved prompt goes to a folder of its own.
#[test]
#[ignore = "needs the GGUF model"]
fn the_local_model_answers_typed_lines() {
    let _turn = take_turn();
    let model = "gemma-4-E2B-it-Q4_K_M.gguf";
    let dir = std::env::temp_dir().join(format!("pal-model-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../../models/");
    std::os::unix::fs::symlink(format!("{file}{model}"), dir.join(model)).unwrap();
    let cfg = config(Profile::text(Llm::Model));
    let agent = Agent::start(AgentConfig { model_dir: dir.clone(), llm_model: model.into(), ..cfg });
    let ready = agent.events.recv_timeout(Duration::from_secs(120)).expect("an event");
    assert!(matches!(&ready, AgentEvent::Ready { .. }), "{ready:?}");
    assert!(matches!(next(&agent), AgentEvent::Said(_)), "the greeting");
    for line in [QUESTION, "Und welche Vulkane gibt es in Italien?"] {
        type_line(&agent, line);
        let mut said = Vec::new();
        let reply = loop {
            match agent.events.recv_timeout(Duration::from_secs(60)).expect("an event") {
                AgentEvent::Said(sentence) => said.push(sentence),
                AgentEvent::TurnDone { reply, .. } => break reply,
                event => panic!("{event:?}"),
            }
        };
        eprintln!("{line}\n  -> {reply}");
        assert!(!said.is_empty() && reply == said.join(" "), "{said:?}");
    }
    ends(&agent);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The app as `start` runs it, with parts of the test's own in place of some that the profile names.
fn with_parts(cfg: AgentConfig, change: impl FnOnce(&mut wiring::Parts) + Send + 'static) -> Agent {
    let shared = Arc::new(Shared::default());
    let (tx, events) = channel();
    let sh = shared.clone();
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let inbox = rt.block_on(transport::publisher(INBOX)).unwrap();
        let persona = Persona::load(None, cfg.language, &cfg.user_name);
        let (mut parts, since) = load::load(&cfg, &sh, &persona, rt.handle()).unwrap();
        change(&mut parts);
        let ended = converse(rt.handle(), &cfg, sh, tx, inbox, persona, (parts, since));
        assert!(matches!(ended, Err(Error::Stopped) | Ok(())), "{ended:?}");
    });
    let agent = Agent { shared, events, worker };
    assert!(matches!(next(&agent), AgentEvent::Ready { .. }));
    agent
}

fn scripted(replies: &[&str]) -> AgentConfig {
    config(Profile::text(Llm::Scripted(replies.iter().map(|r| r.to_string()).collect())))
}

/// The model hangs. Pal can be stopped all the same; typed on, the run ends by itself before a queue is full. The next
/// run answers.
#[test]
fn a_stuck_model_keeps_pal_neither_from_stopping_nor_from_starting_again() {
    struct Stuck(Sender<()>, Receiver<()>);
    impl Module for Stuck {
        type In = llm::In;
        type Out = llm::Out;

        fn handle(&mut self, input: llm::In, cx: &Context<llm::Out>) -> Result<()> {
            if matches!(input, llm::In::Reply { .. }) {
                let _ = (self.0.send(()), self.1.recv());
            }
            cx.send(llm::Out::Prefilled)
        }
    }
    let _turn = take_turn();
    for stopped in [true, false] {
        let ((free, waits), (enters, hangs)) = (channel::<()>(), channel());
        let agent = with_parts(scripted(&[]), move |parts| parts.llm = Box::new(Stuck(enters, waits)));
        assert!(matches!(next(&agent), AgentEvent::Said(_)), "the greeting");
        if stopped {
            type_line(&agent, QUESTION);
            hangs.recv_timeout(Duration::from_secs(10)).expect("the model hangs");
            ends(&agent);
        } else {
            let since = Instant::now();
            while !agent.is_finished() {
                assert!(since.elapsed() < Duration::from_secs(20), "the run goes on");
                // Refused once the run is over.
                agent.type_line(QUESTION);
                std::thread::yield_now();
            }
            let last = agent.events.try_iter().last();
            assert!(matches!(&last, Some(AgentEvent::Failed(why)) if why.contains("stuck")), "{last:?}");
        }
        drop(free);
    }
    let agent = greeted(Profile::text(Llm::Scripted(vec!["Feuer und Eis.".into()])));
    answers(&agent, QUESTION, &["Feuer und Eis."]);
    ends(&agent);
}
