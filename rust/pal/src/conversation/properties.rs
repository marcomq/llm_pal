//! The turn rules of `docs/verification.md` under generated inputs: a user who speaks, pauses, goes on and types, and
//! a reply side that generates, plays and fails at any moment. Its reports wait in a queue until a step delivers
//! them, so some reach the conversation after their turn has ended. No models, no sound, no waiting.
//!
//! A failure is shrunk to a few steps, printed, and kept in `proptest-regressions/`, which belongs into git.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use proptest::prelude::*;
use proptest_state_machine::{ReferenceStateMachine, StateMachineTest, prop_state_machine};

use super::tests::{Topics, pal_in, topics};
use super::*;
use crate::modules::audio_in::event::Features;
use crate::modules::memory::History;
use crate::modules::party::Party;
use crate::modules::{Context, Module, audio_out, memory, party, pipeline, stt, tts};
use crate::transport::{Fact, Request, Turns, Wire};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Plain,
    BargeIn,
    Demo,
    Party,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mic {
    Quiet,
    Speaking,
    Paused,
}

/// The transcript of some speech.
#[derive(Clone, Copy, Debug)]
enum Words {
    Question,
    Unfinished,
    Joke,
    Listening,
    Nothing,
}

impl Words {
    const ALL: [Words; 5] = [Words::Question, Words::Unfinished, Words::Joke, Words::Listening, Words::Nothing];

    /// What the last words of some speech were: its sound carries their number.
    fn of(pcm: &[f32]) -> Self {
        Self::ALL[*pcm.last().expect("speech") as usize]
    }

    fn text(self) -> &'static str {
        match self {
            Words::Question => "KITT, erzähl mir etwas über Vulkane in Island.",
            Words::Unfinished => "Ich wollte fragen, ob",
            Words::Joke => "Erzähl mir einen Witz.",
            Words::Listening => "Mm-hmm.",
            Words::Nothing => "",
        }
    }
}

#[derive(Clone, Debug)]
enum Step {
    Speak,
    Pause(Words),
    GoOn,
    /// The speech ended; `true` if Smart Turn heard a finished turn.
    Finish(Words, bool),
    /// Speech without a break is cut and goes on.
    Split(Words),
    Type,
    /// The transcript the conversation waits for arrives.
    Transcribe,
    /// The model or a fixed reply gives its next sentence, or its end.
    Generate,
    Fail,
    /// The voice begins its next sentence, or ends it.
    Play,
    /// The oldest report reaches the conversation.
    Deliver,
    Wait(u64),
}

/// What the test knows by itself: the mode, and what the microphone can report next.
#[derive(Clone, Debug)]
struct User {
    mode: Mode,
    mic: Mic,
}

impl ReferenceStateMachine for User {
    type State = Self;
    type Transition = Step;

    fn init_state() -> BoxedStrategy<Self> {
        prop_oneof![Just(Mode::Plain), Just(Mode::BargeIn), Just(Mode::Demo), Just(Mode::Party)]
            .prop_map(|mode| User { mode, mic: Mic::Quiet })
            .boxed()
    }

    fn transitions(user: &Self) -> BoxedStrategy<Step> {
        let words = prop_oneof![4 => Just(Words::Question), 2 => Just(Words::Unfinished), 1 => Just(Words::Joke), 1 => Just(Words::Listening), 1 => Just(Words::Nothing)];
        let mic = match user.mic {
            Mic::Quiet => Just(Step::Speak).boxed(),
            Mic::Speaking => prop_oneof![5 => words.prop_map(Step::Pause), 1 => Just(Step::Split(Words::Unfinished))].boxed(),
            Mic::Paused => {
                prop_oneof![1 => Just(Step::GoOn), 2 => (words, any::<bool>()).prop_map(|(w, done)| Step::Finish(w, done))]
                    .boxed()
            }
        };
        prop_oneof![
            5 => mic,
            1 => Just(Step::Type),
            6 => Just(Step::Transcribe),
            4 => Just(Step::Generate),
            1 => Just(Step::Fail),
            3 => Just(Step::Play),
            6 => Just(Step::Deliver),
            2 => (20u64..1500).prop_map(Step::Wait),
        ]
        .boxed()
    }

    fn preconditions(user: &Self, step: &Step) -> bool {
        match step {
            Step::Speak => user.mic == Mic::Quiet,
            Step::Pause(_) | Step::Split(_) => user.mic == Mic::Speaking,
            Step::GoOn | Step::Finish(..) => user.mic == Mic::Paused,
            _ => true,
        }
    }

    fn apply(mut user: Self, step: &Step) -> Self {
        user.mic = match step {
            Step::Speak | Step::GoOn => Mic::Speaking,
            Step::Pause(_) => Mic::Paused,
            Step::Finish(..) => Mic::Quiet,
            _ => user.mic,
        };
        user
    }
}

/// A reply being generated: what is left of it.
struct Reply {
    turn: String,
    left: VecDeque<String>,
    begun: bool,
}

/// The conversation and everything around it: the real memory and party mode, and `pal_persona`, `pal_llm`, `pal_speak` and
/// the playback as they answer its messages.
struct Room {
    c: Conversation,
    events: Receiver<AgentEvent>,
    memory: History,
    party: Option<Party>,
    mic: Mic,
    during_output: bool,
    replies: VecDeque<Reply>,
    /// The held turn, its sentences so far, and whether it is complete.
    held: Option<(String, Vec<String>, bool)>,
    /// The voice's sentences and their turns; the first one may play already.
    voice: VecDeque<(String, u64)>,
    playing: bool,
    paused: bool,
    sentences: u64,
    reports: VecDeque<Spoken>,
    /// What the conversation asked to be transcribed.
    transcripts: VecDeque<(u64, String)>,
    /// Nothing waited for a transcript when the last input came.
    caught_up: bool,
    /// Turns whose end was reported but may still wait.
    ended: Vec<String>,
    /// Turns the conversation was told the end of, or that it cancelled.
    over: HashSet<String>,
    /// How many sentences of each turn the conversation knows as heard.
    heard: HashMap<String, usize>,
    started: usize,
    /// The last fact's number, and the reply that runs as an observer knows it.
    facts: u64,
    runs: Option<u64>,
    /// `TurnDone` and `ReplyFailed` so far. `TurnDone` reports a reply's timing: an `Interrupted` may still follow it.
    outcomes: usize,
    told: HashSet<String>,
    // Last: its lock on the topics outlives the conversation.
    t: Topics,
}

/// The turn a generated sentence belongs to; a fixed reply has none.
fn turn_in(text: &str) -> Option<&str> {
    text.split_once(':').map(|(turn, _)| turn).filter(|turn| turn.starts_with("turn-"))
}

impl Room {
    fn new(mode: Mode) -> Self {
        let t = topics();
        let (mut c, events) = pal_in(&t, mode == Mode::BargeIn, mode == Mode::Party);
        c.cfg.demo = mode == Mode::Demo;
        let words = ["kitt", "witz"].map(String::from).to_vec();
        Self {
            c,
            events,
            memory: History::default(),
            party: (mode == Mode::Party).then(|| Party::new(words, "Sag was zu {talk}")),
            mic: Mic::Quiet,
            during_output: false,
            replies: VecDeque::new(),
            held: None,
            voice: VecDeque::new(),
            playing: false,
            paused: false,
            sentences: 0,
            reports: VecDeque::new(),
            transcripts: VecDeque::new(),
            caught_up: true,
            ended: Vec::new(),
            over: HashSet::new(),
            heard: HashMap::new(),
            started: 0,
            facts: 0,
            runs: None,
            outcomes: 0,
            told: HashSet::new(),
            t,
        }
    }

    fn step(&mut self, step: Step) {
        match step {
            Step::Speak => {
                self.during_output = self.c.speaking();
                self.input(Input::Event(Event::SpeechStart { at_ms: 0 }));
                if self.during_output {
                    self.input(Input::Event(Event::BargeIn { at_ms: 0 }));
                }
            }
            Step::Pause(words) => self.speech(words, false, false),
            Step::GoOn => self.input(Input::Event(Event::Resume)),
            Step::Finish(words, complete) => self.speech(words, true, complete),
            Step::Split(words) => self.speech(words, true, false),
            Step::Type => self.input(Input::Typed("Erzähl mir etwas über Vulkane in Island.".into())),
            Step::Transcribe => self.transcribe(),
            Step::Generate => self.generate(),
            Step::Fail => self.fail(),
            Step::Play => self.play(),
            Step::Deliver => self.deliver(),
            Step::Wait(ms) => {
                self.t.wait(Duration::from_millis(ms));
                self.input(Input::Tick);
                let room = self.in_party(|party, cx| party.tick(cx));
                room.into_iter().for_each(|input| self.input(input));
            }
        }
    }

    fn speech(&mut self, words: Words, end: bool, turn_complete: bool) {
        let seg = Segment {
            id: 1,
            start_ms: 0,
            end_ms: 100,
            forced_split: end && self.mic == Mic::Speaking,
            during_output: self.during_output || self.c.speaking(),
            turn_complete,
            silence_ms: 400,
            features: Features::default(),
            pcm: vec![words as usize as f32; 16],
        };
        self.input(Input::Event(if end { Event::Segment(seg) } else { Event::Pause(seg) }));
    }

    fn transcribe(&mut self) {
        let Some((id, text)) = self.transcripts.pop_front() else { return };
        if self.party.is_none() {
            return self.input(Input::Transcribed { id, text: Ok(text) });
        }
        let heard = self.in_party(|party, cx| party.handle(party::In::Heard { id, text }, cx));
        heard.into_iter().for_each(|input| self.input(input));
    }

    /// What party mode tells the conversation, wired as in `app/wiring.rs`.
    fn in_party(&mut self, act: impl FnOnce(&mut Party, &Context<party::Out>) -> Result<()>) -> Vec<Input> {
        let Some(party) = &mut self.party else { return Vec::new() };
        let out = RefCell::new(Vec::new());
        let send = |o| {
            out.borrow_mut().push(match o {
                party::Out::ForPal { id, text } => Input::Transcribed { id, text: Ok(text) },
                party::Out::Overheard { id, text } => Input::Overheard { id, text },
                party::Out::Quiet { talk, prompt } => Input::Quiet { talk, prompt },
            });
            Ok(())
        };
        act(party, &Context::new(self.t.now(), &send)).unwrap();
        out.into_inner()
    }

    /// Gives the conversation one input, passes on what it sends and checks what it shows.
    fn input(&mut self, input: Input) {
        self.c.hearing = self.mic != Mic::Quiet;
        self.c.sent_at = self.t.now();
        // After a transcript, inputs that waited are handled too: what they led to can't be told apart any more.
        self.caught_up = self.c.waiting.is_empty();
        self.c.handle(input).expect("the conversation goes on");
        while let Some(msg) = self.t.stt.next() {
            let stt::In::Transcribe { id, pcm } = stt::In::from_message(&msg).unwrap();
            self.transcripts.push_back((id, Words::of(&pcm).text().into()));
        }
        assert!(self.transcripts.len() <= 1, "one transcript at a time");
        let stopped = self.take_speech();
        self.take_requests();
        self.check_events(stopped);
        self.check_facts();
        if self.c.waiting.is_empty() {
            self.over.extend(self.ended.drain(..));
        }
    }

    fn take_speech(&mut self) -> Option<String> {
        let mut stopped = None;
        while let Some(msg) = self.t.speech.next() {
            match tts::In::from_message(&msg).unwrap() {
                tts::In::Hold { turn } => self.held = Some((turn, Vec::new(), false)),
                tts::In::Release { turn } => {
                    let quiet = self.mic == Mic::Quiet || !self.caught_up;
                    assert!(quiet, "{turn} was released while the user speaks");
                    // Nothing is held any more if the reply has failed and its report is still on the way.
                    let Some((_, sentences, done)) = self.held.take_if(|(t, ..)| *t == turn) else { continue };
                    sentences.into_iter().for_each(|text| self.say(&turn, text));
                    if done {
                        self.reports.push_back(Spoken::Done { turn });
                    }
                }
                tts::In::Discard { turn } => {
                    self.held.take_if(|(t, ..)| *t == turn);
                    self.over.insert(turn);
                }
                tts::In::Stop { turn } => {
                    self.over.insert(turn.clone());
                    stopped = Some(turn);
                }
                tts::In::Token(_) => panic!("the conversation has no words of its own"),
            }
        }
        while let Some(msg) = self.t.audio_out.next() {
            match audio_out::In::from_message(&msg).unwrap() {
                audio_out::In::Pause => self.paused = true,
                audio_out::In::Resume => self.paused = false,
                audio_out::In::Stop { .. } => {
                    self.voice.clear();
                    (self.playing, self.paused) = (false, false);
                }
                audio_out::In::Play(_) => panic!("the conversation makes no sound"),
            }
        }
        stopped
    }

    fn take_requests(&mut self) {
        while let Some(msg) = self.t.party.next() {
            let input = party::In::from_message(&msg).unwrap();
            let out = self.in_party(|party, cx| party.handle(input, cx));
            assert!(out.is_empty(), "only a transcript or a tick is answered");
        }
        while let Some(msg) = self.t.pipeline.next() {
            let Some((request, _)) = self.in_memory(pipeline::In::from_message(&msg).unwrap()) else { continue };
            match request {
                Request::Prefill | Request::ReadAhead { .. } => self.reports.push_back(Spoken::Prefilled),
                Request::Reply { turn, said, .. } => {
                    self.started += 1;
                    // A fixed reply, the same each time.
                    let left = if said.iter().any(|s| s.contains("Witz")) {
                        ["Ein Witz.".to_string()].into()
                    } else {
                        (1..=2).map(|n| format!("{turn}: Satz {n}.")).collect()
                    };
                    self.replies.push_back(Reply { turn, left, begun: false });
                }
            }
        }
    }

    /// The first step of the pipeline, which is always the memory.
    fn in_memory(&mut self, input: pipeline::In) -> Option<(Request, Turns)> {
        let step = RefCell::new(None);
        let first = |out| {
            *step.borrow_mut() = Some(out);
            Ok(())
        };
        pipeline::Standard.handle(input, &Context::new(self.t.now(), &first)).unwrap();
        let Some(pipeline::Out::Memory(input)) = step.into_inner() else { panic!("the memory comes first") };
        let out = RefCell::new(None);
        let send = |memory::Out::Request { request, history }| {
            *out.borrow_mut() = Some((request, history));
            Ok(())
        };
        self.memory.handle(input, &Context::new(self.t.now(), &send)).unwrap();
        out.into_inner()
    }

    fn check_events(&mut self, stopped: Option<String>) {
        while let Ok(event) = self.events.try_recv() {
            match event {
                AgentEvent::Said(text) => {
                    if let Some(turn) = turn_in(&text) {
                        assert!(!self.over.contains(turn) || !self.caught_up, "{turn} is over, but was shown: {text}");
                    }
                }
                AgentEvent::TurnDone { reply, .. } => {
                    self.outcomes += 1;
                    if let Some(turn) = turn_in(&reply) {
                        assert!(self.told.insert(turn.into()), "{turn} was reported twice");
                    }
                }
                AgentEvent::ReplyFailed(turn) => {
                    self.outcomes += 1;
                    assert!(self.told.insert(turn.clone()), "{turn} was reported twice");
                }
                AgentEvent::Interrupted => {
                    let turn = stopped.as_ref().expect("an interrupted reply is stopped");
                    let kept = self.kept_of(turn);
                    let heard = self.heard.get(turn).copied().unwrap_or(0);
                    assert!(kept <= heard, "{kept} sentences of {turn} in the history, {heard} heard");
                }
                AgentEvent::Failed(e) => panic!("{e}"),
                _ => {}
            }
        }
        assert!(self.outcomes <= self.started, "{} outcomes of {} turns", self.outcomes, self.started);
    }

    /// Each reply starts and ends once, one after the other, and no fact is missing.
    fn check_facts(&mut self) {
        for Fact { number, what, .. } in self.t.facts() {
            assert_eq!(number, self.facts + 1);
            self.facts = number;
            match what {
                Happened::ReplyStarted { turn } => {
                    assert_eq!(self.runs.replace(turn), None, "{turn} started before the one before ended");
                }
                Happened::ReplyEnded { turn, .. } => assert_eq!(self.runs.take(), Some(turn), "{turn} doesn't run"),
                _ => {}
            }
        }
        let runs = match &self.c.phase {
            Phase::Replying(_) => true,
            Phase::Transcribing(speech) => speech.turn().is_some(),
            _ => false,
        };
        assert_eq!(self.runs.is_some(), runs, "an observer thinks otherwise");
    }

    /// How many sentences of `turn` the history holds.
    fn kept_of(&mut self, turn: &str) -> usize {
        let sentence = format!("{turn}: ");
        let (_, history) = self.in_memory(pipeline::In::Request(Request::Prefill)).expect("a request goes on");
        history.iter().map(|(_, reply)| reply.matches(&sentence).count()).sum()
    }

    fn say(&mut self, turn: &str, text: String) {
        self.sentences += 1;
        self.reports.push_back(Spoken::Said { turn: turn.into(), sentence: self.sentences, text, at: self.t.now() });
        self.voice.push_back((turn.into(), self.sentences));
    }

    /// The oldest reply that still runs; a cancelled one ends without a report.
    fn running(&mut self) -> Option<&mut Reply> {
        self.replies.retain(|r| !self.t.cancelled.is_cancelled(&r.turn));
        self.replies.front_mut()
    }

    fn generate(&mut self) {
        let Some(reply) = self.running() else { return };
        let (turn, text, begun) = (reply.turn.clone(), reply.left.pop_front(), reply.begun);
        reply.begun = true;
        if !begun {
            self.reports.push_back(Spoken::FirstPiece { turn: turn.clone(), at: self.t.now() });
        }
        let held = self.held.as_mut().filter(|(t, ..)| *t == turn);
        match (text, held) {
            (Some(text), Some((_, sentences, _))) => sentences.push(text),
            (Some(text), None) => self.say(&turn, text),
            (None, held) => {
                match held {
                    Some((_, _, done)) => *done = true,
                    None => self.reports.push_back(Spoken::Done { turn }),
                }
                self.replies.pop_front();
            }
        }
    }

    fn fail(&mut self) {
        let Some(turn) = self.running().map(|r| r.turn.clone()) else { return };
        self.replies.pop_front();
        self.held.take_if(|(t, ..)| *t == turn);
        self.reports.push_back(Spoken::Failed { error: turn.clone(), turn });
    }

    fn play(&mut self) {
        if self.paused {
            return;
        }
        let Some((turn, sentence)) = self.voice.front().cloned() else { return };
        self.playing = !self.playing;
        self.reports.push_back(if self.playing {
            Spoken::Audible { turn, sentence, at: Some(self.t.now()) }
        } else {
            self.voice.pop_front();
            Spoken::Ended { turn, sentence }
        });
    }

    fn deliver(&mut self) {
        let Some(report) = self.reports.pop_front() else { return };
        let ended = match &report {
            Spoken::Done { turn } | Spoken::Failed { turn, .. } => Some(turn.clone()),
            _ => None,
        };
        if let Spoken::Audible { turn, .. } = &report {
            *self.heard.entry(turn.clone()).or_default() += 1;
        }
        self.ended.extend(ended);
        self.input(Input::Spoken(report));
    }

    /// Everything that runs comes to its end, while nobody speaks.
    fn settle(&mut self) {
        for _ in 0..400 {
            self.step(Step::Transcribe);
            self.step(Step::Generate);
            self.step(Step::Play);
            self.step(Step::Deliver);
            self.step(Step::Wait(50));
        }
    }

    fn at_rest(&self) -> bool {
        matches!(self.c.phase, Phase::Listening)
            && !self.c.speaking()
            && self.c.barge.is_none()
            && self.c.pending.is_none()
            && self.held.is_none()
            && self.replies.iter().all(|r| self.t.cancelled.is_cancelled(&r.turn))
            && !self.paused
            && self.voice.is_empty()
            && self.reports.is_empty()
    }
}

struct TurnRules;

impl StateMachineTest for TurnRules {
    type SystemUnderTest = Room;
    type Reference = User;

    fn init_test(user: &User) -> Room {
        Room::new(user.mode)
    }

    fn apply(mut room: Room, user: &User, step: Step) -> Room {
        room.mic = user.mic;
        room.step(step);
        room
    }

    /// Whatever happened, it comes to an end, and the next line is answered and completed.
    fn teardown(mut room: Room, _: User) {
        if room.mic != Mic::Quiet {
            room.mic = Mic::Quiet;
            room.speech(Words::Nothing, true, true);
        }
        room.settle();
        assert!(room.at_rest(), "the conversation hangs");
        let (started, outcomes) = (room.started, room.outcomes);
        room.step(Step::Type);
        room.settle();
        assert_eq!((room.started, room.outcomes), (started + 1, outcomes + 1), "the next line is answered once");
        assert!(room.at_rest(), "the conversation hangs after the next line");
    }
}

prop_state_machine! {
    // Enough to find a rare order in nearly every run; PROPTEST_CASES can raise it.
    #![proptest_config({
        let config = ProptestConfig::default();
        ProptestConfig { cases: config.cases.max(2000), ..config }
    })]

    #[test]
    fn no_order_of_inputs_breaks_a_turn(sequential 1..60 => TurnRules);
}
