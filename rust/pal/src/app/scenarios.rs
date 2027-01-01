//! What a user lives through, from the microphone's events to the sound: the app as it runs, with the loudspeaker's
//! module and output callback. The test is the microphone and the device, so time passes only when it plays a block.

use super::tests::{QUESTION, config, ends, next, speech};
use super::*;
use crate::audio_device::Playback;
use crate::conversation::tests::take_turn;
use crate::modules::audio_in::{self, Segment};
use crate::modules::audio_out::Speaker;
use crate::modules::tts::{self, Speech};

const RATE: u32 = 24_000;
/// One callback of the device, 20 ms.
const BLOCK: usize = 480;
const SENTENCE_MS: usize = 1000;
/// The samples of each turn's sentences, the greeting first; fading in, none passes through another.
const TONES: [f32; 3] = [0.31, 0.5, 0.7];

struct Room {
    agent: Agent,
    device: Box<dyn FnMut() -> Vec<f32>>,
    output: Arc<PlaybackState>,
}

impl Room {
    /// Pal, who hears `transcripts`, answers `replies` and has said his greeting.
    fn new(transcripts: &[&str], replies: &[&str]) -> Self {
        let texts = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect();
        let cfg =
            config(Profile { stt: Stt::Scripted(texts(transcripts)), ..Profile::text(Llm::Scripted(texts(replies))) });
        let (playback, mut callback) = Playback::without_device(RATE);
        let output = playback.state();
        let shared = Arc::new(Shared::default());
        let (tx, events) = channel();
        let sh = shared.clone();
        let worker = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let typed_lines = wiring::TypedLines::connect(rt.handle(), false).unwrap();
            let persona = Persona::load(None, cfg.language, &cfg.user_name);
            let (mut parts, since) = load::load(&cfg, &sh, persona, rt.handle()).unwrap();
            let send = wiring::from_tts(rt.handle()).unwrap();
            parts.voice = Voice::text(move |out| {
                send(match out {
                    tts::Out::Sound { turn, sentence, rate, end, .. } => {
                        let pcm = vec![TONES[turn as usize]; rate as usize * SENTENCE_MS / 1000];
                        tts::Out::Sound { turn, sentence, pcm, rate, end }
                    }
                    other => other,
                })
            });
            parts.tts = Box::new(Speech::new(parts.voice.clone(), cfg.language));
            parts.audio_out = Box::new(Speaker::new(playback));
            let ended = converse(rt.handle(), &cfg, sh, tx, typed_lines, (parts, since));
            assert!(matches!(ended, Err(Error::Stopped) | Ok(())), "{ended:?}");
        });
        let device = move || {
            let mut stereo = vec![0.0; 2 * BLOCK];
            callback(&mut stereo);
            stereo.chunks(2).map(|frame| frame[0]).collect()
        };
        let mut room = Self { agent: Agent { shared, events, worker }, device: Box::new(device), output };
        assert!(matches!(next(&room.agent), AgentEvent::Ready { .. }));
        assert!(matches!(next(&room.agent), AgentEvent::Said(_)), "the greeting");
        room.wait("the greeting", |room| matches!(room.agent.state(), State::Speaking));
        assert_eq!(room.play_until_silent(), [0]);
        room.agent.events.try_iter().for_each(drop);
        room
    }

    fn mic(&self, event: audio_in::Out) {
        self.agent.shared.typed_lines().as_ref().unwrap().to.blocking_send(Input::Event(event).to_message()).unwrap();
    }

    fn segment(&self, during_output: bool) {
        self.mic(audio_in::Out::Segment(Segment { during_output, ..speech() }));
    }

    /// Plays `blocks` and returns which turns were heard; the device's fades don't count.
    fn play(&mut self, blocks: usize) -> Vec<usize> {
        let heard: Vec<f32> = (0..blocks).flat_map(|_| (self.device)()).collect();
        (0..TONES.len()).filter(|turn| heard.iter().any(|s| (s - TONES[*turn]).abs() < 1e-6)).collect()
    }

    /// Plays until Pal listens again, and returns which turns were heard.
    fn play_until_silent(&mut self) -> Vec<usize> {
        let mut heard = Vec::new();
        self.wait("Pal is silent", |room| {
            heard.extend(room.play(1));
            matches!(room.agent.state(), State::Listening)
        });
        heard.dedup();
        heard
    }

    /// Until the routes have done their part; no sound plays meanwhile unless `done` plays it.
    fn wait(&mut self, what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let since = Instant::now();
        while !done(self) {
            assert!(since.elapsed() < Duration::from_secs(10), "waited for: {what}");
            std::thread::yield_now();
        }
    }

    /// Until this much sound of the replies has reached the device.
    fn wait_for_sound(&mut self, sentences: u64) {
        let samples = self.output.taken() + sentences * (RATE as usize * SENTENCE_MS / 1000) as u64;
        self.wait("sound", |room| room.output.written() >= samples);
    }

    /// Without the prosody tags.
    fn events(&self) -> Vec<String> {
        let short = |event| match event {
            AgentEvent::Heard(line) => format!("heard {}", line.split(" [").next().unwrap()),
            AgentEvent::Said(sentence) => format!("said {sentence}"),
            AgentEvent::TurnDone { reply, first_sentence_ms, .. } => {
                format!("done {reply} {}", if first_sentence_ms.is_some() { "audible" } else { "unheard" })
            }
            other => format!("{other:?}"),
        };
        self.agent.events.try_iter().map(short).collect()
    }
}

#[test]
fn a_false_interruption_pauses_the_voice_and_the_reply_is_heard_to_its_end() {
    let _turn = take_turn();
    let mut room = Room::new(&[QUESTION, ""], &["Feuer und Eis. Und Wind."]);
    room.segment(false);
    room.wait_for_sound(2);
    assert_eq!(room.play(5), [1]);

    room.mic(audio_in::Out::BargeIn { at_ms: 0 });
    room.wait("a pause", |room| room.output.paused());
    room.play(1);
    let taken = room.output.taken();
    assert!(room.play(100).is_empty(), "sound during the pause");
    assert_eq!(room.output.taken(), taken);

    room.segment(true);
    room.wait("the voice goes on", |room| !room.output.paused());
    assert_eq!(room.play_until_silent(), [1]);
    assert_eq!(room.output.taken(), room.output.written(), "nothing is lost");
    let line = format!("heard {QUESTION}");
    let done = "done Feuer und Eis. Und Wind. audible";
    assert_eq!(room.events(), [line.as_str(), "said Feuer und Eis.", "said Und Wind.", done]);
    ends(&room.agent);
}

#[test]
fn words_over_the_voice_end_the_reply_and_are_answered() {
    let _turn = take_turn();
    let mut room = Room::new(&[QUESTION, "Und welche gibt es in Italien?"], &["Feuer und Eis. Und Wind.", "Den Ätna."]);
    room.segment(false);
    room.wait_for_sound(2);
    assert_eq!(room.play(5), [1]);

    room.mic(audio_in::Out::BargeIn { at_ms: 0 });
    room.wait("a pause", |room| room.output.paused());
    room.play(1);
    room.segment(true);
    // The device drops the old sound at its next callback, and only then takes the new one.
    let mut heard = Vec::new();
    room.wait("the next reply", |room| {
        heard.extend(room.play(1));
        !heard.is_empty()
    });
    heard.extend(room.play_until_silent());
    heard.dedup();
    assert_eq!(heard, [2], "of the interrupted reply nothing more is heard");
    let events = room.events();
    let at =
        |what: &str| events.iter().position(|e| e.starts_with(what)).unwrap_or_else(|| panic!("{what}: {events:?}"));
    assert!(at("Interrupted") < at("heard Und welche") && at("heard Und welche") < at("said Den Ätna."), "{events:?}");
    assert_eq!(events.last().unwrap(), "done Den Ätna. audible");
    ends(&room.agent);
}

#[test]
fn who_goes_on_before_the_reply_is_heard_gets_one_reply_to_both() {
    let _turn = take_turn();
    let whole = "Erzähl mir etwas über Vulkane in Island und in Italien.";
    // The second is what the user added, the third all of it.
    let mut room = Room::new(&[QUESTION, "Und in Italien.", whole], &["Feuer und Eis.", "Den Ätna."]);
    room.segment(false);
    room.wait_for_sound(1);
    room.mic(audio_in::Out::SpeechStart { at_ms: 0 });
    room.wait("a pause", |room| room.output.paused());
    room.segment(false);
    let mut heard = Vec::new();
    room.wait("a reply", |room| {
        heard.extend(room.play(1));
        !heard.is_empty()
    });
    heard.extend(room.play_until_silent());
    heard.dedup();
    assert_eq!(heard, [2], "the first reply is never heard");
    let events = room.events();
    assert!(events.contains(&format!("heard {whole}")), "{events:?}");
    assert_eq!(events.last().unwrap(), "done Den Ätna. audible");
    ends(&room.agent);
}

#[test]
fn a_mhm_holds_the_voice_only_for_a_moment() {
    let _turn = take_turn();
    let mut room = Room::new(&[QUESTION, "Mm-hmm."], &["Feuer und Eis. Und Wind."]);
    room.segment(false);
    room.wait_for_sound(2);
    assert_eq!(room.play(5), [1]);

    room.mic(audio_in::Out::BargeIn { at_ms: 0 });
    room.wait("a pause", |room| room.output.paused());
    room.segment(true);
    room.wait("the voice goes on", |room| !room.output.paused());
    assert_eq!(room.play_until_silent(), [1]);
    assert_eq!(room.output.taken(), room.output.written(), "nothing is lost");
    assert_eq!(room.events().last().unwrap(), "done Feuer und Eis. Und Wind. audible");
    ends(&room.agent);
}
