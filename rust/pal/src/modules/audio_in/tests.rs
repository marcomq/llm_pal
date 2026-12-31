//! What follows the VAD, with speech given as probabilities: no models. The whole pipeline with a recording is in
//! `tests/main.rs`.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::event::Event;
use super::pipeline::Speech;
use super::vad::CHUNK;
use super::{Config, Microphone, process_samples};
use crate::audio_device::Capture;
use crate::modules::{Context, Module};

/// One chunk is 32 ms.
struct Room {
    speech: Speech,
    events: Vec<Event>,
}

impl Room {
    fn new(drop_echo: bool) -> Self {
        Self { speech: Speech::new(None, drop_echo), events: Vec::new() }
    }

    fn hear(&mut self, prob: f32, chunks: usize) {
        for _ in 0..chunks {
            self.speech.chunk(&[0.1; CHUNK], prob, &mut self.events);
        }
    }

    fn kinds(&mut self) -> Vec<&'static str> {
        let kinds = self.events.drain(..).map(|e| match e {
            Event::SpeechStart { .. } => "start",
            Event::BargeIn { .. } => "barge-in",
            Event::Pause(_) => "pause",
            Event::Segment(seg) if seg.during_output => "segment over the voice",
            Event::Segment(_) => "segment",
            Event::Resume => "resume",
            Event::Hearing(true) => "hearing",
            Event::Hearing(false) => "quiet",
            Event::Opened { .. } | Event::Live | Event::Lost => "device",
        });
        kinds.collect()
    }
}

#[test]
fn speech_while_the_voice_is_active_is_a_barge_in() {
    let mut room = Room::new(false);
    room.speech.voice_active = true;
    room.hear(0.0, 3);
    room.hear(0.9, 10);
    room.hear(0.0, 30);
    assert_eq!(room.kinds(), ["start", "barge-in", "hearing", "pause", "segment over the voice", "quiet"]);
}

/// The voice starts one chunk before, or one chunk after the user does.
#[test]
fn the_voice_starting_around_the_speech_decides_on_the_barge_in_but_always_marks_the_segment() {
    for (before, barge_in) in [(true, true), (false, false)] {
        let mut room = Room::new(false);
        room.hear(0.0, 5);
        if before {
            room.speech.voice_active = true;
        }
        room.hear(0.9, 1);
        room.speech.voice_active = true;
        room.hear(0.9, 10);
        room.hear(0.0, 30);
        let kinds = room.kinds();
        assert_eq!(kinds.contains(&"barge-in"), barge_in, "voice first: {before}");
        assert!(kinds.contains(&"segment over the voice"), "{kinds:?}");
    }
}

/// The room echoes for 300 ms, 10 chunks.
#[test]
fn speech_right_after_the_voice_still_counts_as_over_it() {
    for (silence, over) in [(5, true), (15, false)] {
        let mut room = Room::new(false);
        room.speech.voice_active = true;
        room.hear(0.0, 5);
        room.speech.voice_active = false;
        room.hear(0.0, silence);
        room.hear(0.9, 10);
        assert_eq!(room.kinds().contains(&"barge-in"), over, "{silence} chunks after the voice");
    }
}

#[test]
fn without_barge_in_the_echo_of_the_voice_is_dropped_with_it() {
    let mut room = Room::new(true);
    room.speech.voice_active = true;
    room.hear(0.9, 10);
    room.speech.voice_active = false;
    room.hear(0.9, 11);
    room.hear(0.0, 30);
    let kinds = room.kinds();
    assert!(!kinds.iter().any(|k| k.starts_with("segment over")), "{kinds:?}");
    assert_eq!(kinds.iter().filter(|k| **k == "hearing").count(), kinds.iter().filter(|k| **k == "quiet").count());
}

/// The same recording through the device's ring and as a file.
#[test]
#[ignore = "needs models/ and testdata/"]
fn the_microphone_hears_what_the_recording_holds() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut reader = hound::WavReader::open(root.join("testdata/de_48k.wav")).unwrap();
    let rate = reader.spec().sample_rate;
    let samples: Vec<f32> = reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect();
    let cfg = Config {
        vad_model: root.join("models/silero_vad.onnx"),
        turn_model: Some(root.join("models/smart-turn-v3.2-cpu.onnx")),
        drop_echo: false,
    };
    let recorded: Vec<_> = process_samples(&cfg, &samples, rate).unwrap().iter().map(|e| format!("{e:?}")).collect();

    let (mut tx, ring) = rtrb::RingBuffer::new(rate as usize);
    let capture = Capture { samples: ring, sample_rate: rate, device_name: "wav".into(), stats: Default::default() };
    let failed = capture.stats.clone();
    let mut microphone = Microphone::new(&cfg, capture, None).unwrap();
    let heard = RefCell::new(Vec::new());
    let send = |event| {
        heard.borrow_mut().push(format!("{event:?}"));
        Ok(())
    };
    let mut tick = || microphone.tick(&Context::new(Instant::now(), &send)).unwrap();
    tick();
    for block in samples.chunks(rate as usize / 100) {
        block.iter().for_each(|&s| tx.push(s).unwrap());
        tick();
    }
    failed.failed.store(true, Ordering::Relaxed);
    tick();
    tick();
    let heard = heard.borrow();
    let (lost, heard) = heard.split_last().unwrap();
    assert_eq!(lost, "Lost", "told once");
    assert!(heard.iter().filter(|e| e.starts_with("Segment")).count() >= 2);
    assert_eq!(heard, &recorded[..heard.len()], "only the end of the recording is missing");
}
