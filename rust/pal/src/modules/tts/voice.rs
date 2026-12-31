//! Pal's voice: a thread that makes the sound of one sentence after the other and passes it on in pieces. Kyutai Pocket
//! TTS runs in-process, the same voice on every platform.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};

use pal_tts::PocketTts;

use super::Out;
use super::fish::{Fish, FishConfig};
use super::leveler::Leveler;
use crate::think::language::Language;
use crate::{Error, Result};

/// Clones share one queue, so one clone can speak while another stops it.
#[derive(Clone)]
pub struct Voice {
    tx: Sender<Sentence>,
    generation: Arc<AtomicU64>,
    cut: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

struct Sentence {
    generation: u64,
    turn: u64,
    number: u64,
    text: String,
}

impl Voice {
    /// `voice` is a Pocket TTS catalog name such as "juergen" or a `.safetensors` voice file. With `fish`, Fish
    /// Audio speaks and Pocket takes over when it gives no audio. The sound goes out over `send`. Blocks until the model
    /// is loaded.
    pub fn pocket(
        voice: &str,
        language: Language,
        fish: Option<FishConfig>,
        send: impl Fn(Out) -> Result<()> + Send + Sync + 'static,
    ) -> Result<Self> {
        xn::set_num_threads(crate::cpu::fast_cores());
        let tts = PocketTts::load(language.profile().pocket_model, voice)
            .map_err(|e| Error::Tts(format!("pocket tts: {e:#}")))?;
        let rate = tts.sample_rate();
        let warm_up = tts.synthesize(language.profile().warm_up, &AtomicBool::new(false), &mut |_| Ok(()));
        warm_up.map_err(|e| Error::Tts(format!("pocket tts: {e:#}")))?;
        let (mut leveler, mut fish) = (Leveler::default(), fish.map(Fish::new));
        Ok(Self::start(send, move |Sentence { turn, number, text, .. }, cut, send| {
            let piece = |pcm, end| send(Out::Sound { turn, sentence: number, pcm, rate, end });
            let mut chunk = |pcm: &[f32]| piece(leveler.apply(pcm), false);
            if !fish.as_mut().is_some_and(|fish| fish.say(&text, rate, cut, &mut chunk))
                && let Err(e) = tts.synthesize(&text, cut, &mut |pcm| chunk(pcm).map_err(Into::into))
            {
                eprintln!("llm_pal: pocket tts: {e:#}");
                send(Out::Unvoiced { turn, sentence: number, error: format!("pocket tts: {e:#}") })?;
            }
            piece(Vec::new(), true)
        }))
    }

    /// No voice: each sentence goes out without sound, for replies that are only read.
    pub fn text(send: impl Fn(Out) -> Result<()> + Send + Sync + 'static) -> Self {
        Self::start(send, move |Sentence { turn, number, .. }, _, send| {
            send(Out::Sound { turn, sentence: number, pcm: Vec::new(), rate: 24_000, end: true })
        })
    }

    /// The thread that says one sentence after the other, until the flag it gets is set. From then on nothing of the
    /// sentence goes out: the thread may outlive its Pal, and the next one reads the same topics.
    fn start(
        send: impl Fn(Out) -> Result<()> + Send + Sync + 'static,
        mut say: impl FnMut(Sentence, &AtomicBool, &(dyn Fn(Out) -> Result<()> + Sync)) -> Result<()> + Send + 'static,
    ) -> Self {
        let (generation, cut) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (tx, rx) = channel::<Sentence>();
        let ended = Arc::new(AtomicBool::new(false));
        let (g, c, e) = (generation.clone(), cut.clone(), ended.clone());
        std::thread::spawn(move || {
            let send = |out| if c.load(Ordering::SeqCst) || e.load(Ordering::SeqCst) { Ok(()) } else { send(out) };
            for sentence in rx {
                if !begins(sentence.generation, || g.load(Ordering::SeqCst), &c) || e.load(Ordering::SeqCst) {
                    continue;
                }
                if let Err(e) = say(sentence, &c, &send) {
                    eprintln!("llm_pal: {e}");
                }
            }
        });
        Self { tx, generation, cut, ended }
    }
}

/// Whether a sentence of generation `mine` is still wanted. The flag is cleared first: a stop before the check has
/// raised the generation, and one after it sets the flag again.
fn begins(mine: u64, current: impl FnOnce() -> u64, cut: &AtomicBool) -> bool {
    cut.store(false, Ordering::SeqCst);
    current() == mine
}

/// Pocket's files come from `model_dir/pocket` (the downloader puts them there), never from its own download.
pub fn use_local_files(model_dir: &Path) {
    pal_tts::use_local_files(model_dir.join("pocket"));
}

impl Voice {
    /// Queues sentence `number` of `turn` and returns at once.
    pub fn say(&self, turn: u64, number: u64, text: &str) -> Result<()> {
        let generation = self.generation.load(Ordering::SeqCst);
        let sentence = Sentence { generation, turn, number, text: text.to_string() };
        self.tx.send(sentence).map_err(|_| Error::Tts("speech thread stopped".into()))
    }

    /// Drops the queue and ends the current sentence; what is already made of it, `audio_out` stops.
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.cut.store(true, Ordering::SeqCst);
    }

    /// Ends the voice for good, also for sentences that other clones still queue: its Pal is going.
    pub fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const DEADLINE: Duration = Duration::from_secs(2);

    #[test]
    fn a_stop_while_a_sentence_begins_is_not_lost() {
        let voice = Voice::text(|_| Ok(()));
        let stopped_after_the_check = || {
            let current = voice.generation.load(Ordering::SeqCst);
            voice.stop();
            current
        };
        assert!(begins(0, stopped_after_the_check, &voice.cut));
        assert!(voice.cut.load(Ordering::SeqCst), "the sentence would be said to its end");
        assert!(!begins(0, || voice.generation.load(Ordering::SeqCst), &voice.cut), "queued before the stop");
    }

    #[test]
    fn an_ended_voice_says_nothing_that_is_queued_later() {
        let (out_tx, out) = channel();
        let voice = Voice::text(move |sound| {
            let _ = out_tx.send(sound);
            Ok(())
        });
        let speech = voice.clone();
        voice.end();
        speech.say(1, 1, "").unwrap();
        drop((voice, speech));
        assert!(out.iter().next().is_none(), "the next Pal would hear it");
    }

    #[test]
    fn a_stopped_sentence_sends_nothing_more() {
        let (out_tx, out) = channel();
        let (stopped_tx, stopped) = channel();
        let voice = Voice::start(
            move |out| {
                let _ = out_tx.send(out);
                Ok(())
            },
            move |Sentence { turn, number, .. }, _, send| {
                let piece = |end| send(Out::Sound { turn, sentence: number, pcm: Vec::new(), rate: 24_000, end });
                piece(false)?;
                let _ = stopped.recv();
                piece(true)
            },
        );
        voice.say(1, 7, "").unwrap();
        assert!(matches!(out.recv_timeout(DEADLINE), Ok(Out::Sound { sentence: 7, end: false, .. })));
        voice.stop();
        stopped_tx.send(()).unwrap();
        voice.say(2, 8, "").unwrap();
        assert!(matches!(out.recv_timeout(DEADLINE), Ok(Out::Sound { sentence: 8, end: false, .. })), "7 ended late");
    }
}
