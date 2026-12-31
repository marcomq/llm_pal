//! What every implementation does, run against each; the loudspeaker with the real output callback, but no device.

use std::cell::RefCell;
use std::time::Instant;

use super::*;
use crate::audio_device::Playback;
use crate::modules::{Context, Module};

const RATE: u32 = 24_000;
/// One callback of the device.
const BLOCK: usize = 480;
/// The samples of two sentences; fading in, neither passes through the other.
const FIRST: f32 = 0.31;
const SECOND: f32 = 0.5;

/// An implementation, what it reported, and a way to let time pass for its device.
struct Rig<M> {
    module: M,
    device: Box<dyn FnMut() -> Vec<f32>>,
    heard: Vec<f32>,
    out: Vec<Out>,
}

impl<M: Module<In = In, Out = Out>> Rig<M> {
    fn with(&mut self, run: impl FnOnce(&mut M, &Context<Out>)) {
        let out = RefCell::new(Vec::new());
        let send = |o| {
            out.borrow_mut().push(o);
            Ok(())
        };
        run(&mut self.module, &Context::new(Instant::now(), &send));
        self.out.extend(out.into_inner());
    }

    fn give(&mut self, input: In) {
        self.with(|m, cx| m.handle(input, cx).unwrap());
    }

    /// The device plays for `blocks` callbacks, with a tick after each.
    fn pass(&mut self, blocks: usize) {
        for _ in 0..blocks {
            let block = (self.device)();
            self.heard.extend(block);
            self.with(|m, cx| m.tick(cx).unwrap());
        }
    }

    fn say(&mut self, turn: u64, sentence: u64, value: f32) {
        for end in [false, true] {
            self.give(In::Play(Play { turn, sentence, pcm: vec![value; 4 * BLOCK], rate: RATE, end }));
        }
    }

    /// How many samples of the sentence made of `value` were heard; the device's fades don't count.
    fn samples(&self, value: f32) -> usize {
        self.heard.iter().filter(|s| (**s - value).abs() < 1e-6).count()
    }

    fn reports(&mut self) -> Vec<(&'static str, u64, u64)> {
        let reports = self.out.drain(..).map(|o| match o {
            Out::SentenceStarted { turn, sentence, .. } => ("started", turn, sentence),
            Out::SentenceEnded { turn, sentence } => ("ended", turn, sentence),
        });
        reports.collect()
    }
}

fn speaker() -> Rig<Speaker> {
    let (playback, mut callback) = Playback::without_device(RATE);
    let device = move || {
        let mut stereo = vec![0.0; 2 * BLOCK];
        callback(&mut stereo);
        stereo.chunks(2).map(|frame| frame[0]).collect()
    };
    Rig { module: Speaker::new(playback), device: Box::new(device), heard: Vec::new(), out: Vec::new() }
}

fn capture() -> Rig<Capture> {
    let module = Capture::default();
    let heard = module.heard();
    let device = move || std::mem::take(&mut *heard.lock().unwrap());
    Rig { module, device: Box::new(device), heard: Vec::new(), out: Vec::new() }
}

/// All of a sentence but the 5 ms it may fade in after silence, and out.
const WHOLE: std::ops::RangeInclusive<usize> = 8 * BLOCK - 240..=8 * BLOCK;

fn sentences_are_heard_in_order(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.say(1, 1, FIRST);
    rig.say(1, 2, SECOND);
    rig.pass(30);
    assert_eq!(rig.reports(), [("started", 1, 1), ("ended", 1, 1), ("started", 1, 2), ("ended", 1, 2)]);
    assert!(WHOLE.contains(&rig.samples(FIRST)) && WHOLE.contains(&rig.samples(SECOND)));
    let (first, second) = (rig.heard.iter().rposition(|s| *s == FIRST), rig.heard.iter().position(|s| *s == SECOND));
    assert!(first < second);
}

fn a_pause_holds_the_voice_and_loses_nothing(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.give(In::Pause);
    rig.say(1, 1, FIRST);
    rig.pass(30);
    assert_eq!((rig.reports(), rig.samples(FIRST)), (vec![], 0));
    rig.give(In::Resume);
    rig.pass(30);
    assert_eq!(rig.reports(), [("started", 1, 1), ("ended", 1, 1)]);
    assert!(WHOLE.contains(&rig.samples(FIRST)));
}

fn a_stop_drops_the_turn_and_what_still_arrives_of_it(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.give(In::Pause);
    rig.say(1, 1, FIRST);
    rig.say(2, 2, FIRST);
    rig.give(In::Stop { turn: 2 });
    rig.say(1, 3, FIRST);
    rig.say(2, 4, FIRST);
    rig.say(3, 5, SECOND);
    rig.pass(40);
    assert_eq!(rig.reports(), [("started", 3, 5), ("ended", 3, 5)], "the stop ends the pause too");
    assert_eq!(rig.samples(FIRST), 0);
    assert!(WHOLE.contains(&rig.samples(SECOND)));
}

fn a_sentence_without_sound_still_starts_and_ends(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.give(In::Play(Play { turn: 1, sentence: 1, pcm: Vec::new(), rate: RATE, end: true }));
    rig.pass(2);
    assert!(matches!(rig.out[0], Out::SentenceStarted { audible_at: None, .. }));
    assert_eq!(rig.reports(), [("started", 1, 1), ("ended", 1, 1)]);
}

fn a_stop_that_comes_again_spares_the_next_turn(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.say(1, 1, FIRST);
    rig.give(In::Stop { turn: 1 });
    rig.pass(2);
    rig.reports();
    let before = rig.samples(FIRST);
    rig.say(2, 2, SECOND);
    rig.give(In::Stop { turn: 1 });
    rig.pass(30);
    assert_eq!(rig.reports(), [("started", 2, 2), ("ended", 2, 2)]);
    assert!(WHOLE.contains(&rig.samples(SECOND)));
    assert_eq!(rig.samples(FIRST), before);
}

fn a_stop_that_comes_again_ends_a_pause_and_plays_what_waits(mut rig: Rig<impl Module<In = In, Out = Out>>) {
    rig.give(In::Stop { turn: 1 });
    rig.pass(2);
    rig.give(In::Pause);
    rig.say(2, 2, SECOND);
    rig.give(In::Stop { turn: 1 });
    rig.pass(30);
    assert_eq!(rig.reports(), [("started", 2, 2), ("ended", 2, 2)]);
    assert!(WHOLE.contains(&rig.samples(SECOND)));
}

macro_rules! every_implementation {
    ($($rule:ident),* $(,)?) => {
        mod capture_keeps { $(#[test] fn $rule() { super::$rule(super::capture()) })* }
        mod speaker_plays { $(#[test] fn $rule() { super::$rule(super::speaker()) })* }
    };
}

every_implementation!(
    sentences_are_heard_in_order,
    a_pause_holds_the_voice_and_loses_nothing,
    a_stop_drops_the_turn_and_what_still_arrives_of_it,
    a_sentence_without_sound_still_starts_and_ends,
    a_stop_that_comes_again_spares_the_next_turn,
    a_stop_that_comes_again_ends_a_pause_and_plays_what_waits,
);

#[test]
fn a_stop_in_mid_sentence_silences_the_speaker_at_once() {
    let mut rig = speaker();
    rig.say(1, 1, FIRST);
    rig.pass(3);
    assert!(rig.samples(FIRST) > 0, "it plays");
    rig.give(In::Stop { turn: 1 });
    let before = rig.samples(FIRST);
    rig.pass(10);
    assert_eq!(rig.samples(FIRST), before);
    assert_eq!(rig.reports(), [("started", 1, 1)], "a stopped sentence doesn't end");
}

#[test]
fn a_speaker_tells_when_a_sentence_became_audible() {
    let mut rig = speaker();
    let before = Instant::now();
    rig.say(1, 1, FIRST);
    assert!(rig.out.is_empty(), "queued is not heard");
    rig.pass(1);
    let Out::SentenceStarted { audible_at: Some(at), .. } = rig.out[0] else { panic!("{:?}", rig.out) };
    assert!(at >= before && at <= Instant::now());
}

#[test]
fn more_sound_than_the_device_takes_waits_without_blocking() {
    let mut rig = speaker();
    let long = vec![FIRST; 40 * RATE as usize];
    rig.give(In::Play(Play { turn: 1, sentence: 1, pcm: long.clone(), rate: RATE, end: true }));
    rig.pass(long.len() / BLOCK + 2);
    assert_eq!(rig.reports(), [("started", 1, 1), ("ended", 1, 1)]);
    assert!(rig.samples(FIRST) >= long.len() - 240);
}

#[test]
fn a_sentence_ends_when_its_own_sound_has_played() {
    let mut rig = speaker();
    rig.say(1, 1, FIRST);
    rig.say(1, 2, SECOND);
    rig.pass(9);
    assert_eq!(rig.reports(), [("started", 1, 1), ("ended", 1, 1), ("started", 1, 2)]);
}
