//! The app around the modules: loads them as the [`Profile`] says, connects them (`app/wiring.rs`), and stops them again.
//! The UI holds a [`Runner`], which starts one [`Agent`] after the other. Of the agent it reads `state`, `level` and `hearing` lock-free, drains `poll` for [`AgentEvent`]s and
//! sends typed lines. Godot and the tests start Pal the same way, with `Agent::start`.

pub(crate) mod binding;
mod load;
mod profile;
mod runner;
#[cfg(test)]
mod scenarios;
#[cfg(test)]
mod tests;
pub mod wiring;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use mq_bridge::blocking_handler::HandlerContext;
use mq_bridge::{CanonicalMessage, Handled, Publisher, Route};
use tokio::runtime::Handle;

use crate::audio_device::PlaybackState;
use crate::conversation::input::{Input, from_pal};
use crate::conversation::{self, AgentEvent, Conversation, State};
use crate::downloader;
use crate::modules::llm::remote_llm::RemoteConfig;
use crate::modules::party::Party;
use crate::modules::persona::Persona;
use crate::modules::stt::PARAKEET_ROUTE;
use crate::modules::tts::Voice;
use crate::modules::tts::fish::FishConfig;
use crate::think::language::Language;
use crate::transport::{self, INBOX, Wire, routes_error, trace_received};
use crate::{Error, Result};
pub use profile::{AudioIn, AudioOut, Llm, Profile, Stt, Tts};
pub use runner::Runner;

/// How long closing the app waits for the agent's thread, so a stuck one can't keep the app open.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// The agent's thread: loads everything, connects it with the conversation as the handler of `[pal.inbox]` and waits
/// until it ends, on `stop` or a lost microphone.
fn run(cfg: AgentConfig, shared: Arc<Shared>, events: Sender<AgentEvent>) -> Result<()> {
    let rt = tokio::runtime::Runtime::new().map_err(|e| Error::Routes(e.to_string()))?;
    // Nothing runs yet that an error would leave behind.
    let inbox = rt.block_on(transport::publisher(INBOX)).map_err(routes_error)?;
    let persona = Persona::load(cfg.persona.as_deref(), cfg.language, &cfg.user_name);
    let loaded = load::load(&cfg, &shared, &persona, rt.handle()).inspect_err(|_| {
        // Parakeet may have loaded before another part failed.
        rt.block_on(Route::stop(PARAKEET_ROUTE));
    })?;
    converse(rt.handle(), &cfg, shared, events, inbox, persona, loaded)
}

/// Connects the loaded parts with the conversation and waits until that ends.
fn converse(
    rt: &Handle,
    cfg: &AgentConfig,
    shared: Arc<Shared>,
    events: Sender<AgentEvent>,
    inbox: Publisher,
    persona: Persona,
    (parts, loading_since): (wiring::Parts, Instant),
) -> Result<()> {
    // Kept to cut the voice off at the end; the conversation reaches it through `pal.speech`.
    let (voice, output) = (parts.voice.clone(), shared.output.get().cloned());
    let (ended_tx, ended) = channel();
    let config = conversation::Config { language: cfg.language, barge_in: cfg.barge_in, demo: cfg.demo };
    let party =
        cfg.party.then(|| Party::new([persona.call_words(), persona.joke_words()].concat(), persona.silence_prompt()));
    let seen = shared.conversation.clone();
    // Before `Ready` can be sent; until Pal listens, the conversation drops what is typed.
    *shared.inbox() = Some(inbox);
    let deployed = wiring::deploy(rt, parts, move |transport| {
        let conversation = Conversation::new(config, seen, events, transport, persona, party, loading_since);
        conversation.prefill()?;
        Ok(conversation_handler(conversation, voice, output, ended_tx))
    });
    if deployed.is_ok() {
        let _ = ended.recv();
    }
    *shared.inbox() = None;
    // Stops all parts.
    deployed.map(drop)
}

/// The handler of `[pal.inbox]`: `Conversation::handle` per input, until it fails.
fn conversation_handler(
    conversation: Conversation,
    voice: Voice,
    output: Option<Arc<PlaybackState>>,
    ended_tx: Sender<()>,
) -> impl FnMut(CanonicalMessage, &HandlerContext) -> std::result::Result<Handled, mq_bridge::HandlerError> {
    let mut conversation = Some(conversation);
    move |msg: CanonicalMessage, _: &HandlerContext| {
        trace_received("conversation", &msg);
        let input = Input::from_message(&msg);
        if let Err(e) = &input {
            eprintln!("llm_pal: {e}");
            if !from_pal(&msg) {
                return Ok(Handled::Ack);
            }
        }
        // The route would swallow a panic and go on with a broken conversation: it ends it instead.
        let handled = |c: &mut Conversation| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.receive(input?, transport::sent_at(&msg))))
                .unwrap_or_else(|_| Err(Error::Routes("the conversation panicked".into())))
        };
        if let Some(c) = &mut conversation
            && let Err(e) = handled(c)
        {
            voice.end();
            if let Some(output) = &output {
                output.stop();
            }
            c.end(&e);
            conversation = None;
            let _ = ended_tx.send(());
        }
        Ok(Handled::Ack)
    }
}

pub struct AgentConfig {
    /// Which implementation each module runs with.
    pub profile: Profile,
    /// Holds every model; missing files are downloaded into it first.
    pub model_dir: PathBuf,
    /// Smart Turn ends a turn at a pause when the speech sounds finished; otherwise after a fixed silence.
    pub smart_turn: bool,
    /// The Parakeet TDT folder in `model_dir`.
    pub stt_model: String,
    /// The GGUF file in `model_dir`.
    pub llm_model: String,
    /// A [`Runner`] deletes the saved prompt states first: the model or a character has changed.
    pub clear_llm_cache: bool,
    /// Kyutai Pocket TTS voice, such as "juergen".
    pub voice: String,
    /// Fish Audio speaks instead of `voice`, which still loads and takes over when Fish gives no audio.
    pub fish: Option<FishConfig>,
    /// Speech during output stops it, with Pal's voice removed from the microphone; otherwise such speech is
    /// ignored.
    pub barge_in: bool,
    pub language: Language,
    /// The user's name, as the texts address them; [`crate::modules::persona::DEFAULT_NAME`] by default.
    pub user_name: String,
    /// A server answers instead of `llm_model`, which then isn't loaded unless `fallback` is set.
    pub remote: Option<RemoteConfig>,
    /// With `remote`, the local model answers when the server fails before any text; a reply that breaks off
    /// after some text is not answered again.
    pub fallback: bool,
    /// Party mode: Pal answers only when called by name or asked for a joke, and speaks up when the room's talk
    /// stops.
    pub party: bool,
    /// Demo mode: a reply that runs is spoken to its end, whoever talks meanwhile, and speech that can't be
    /// understood within 2.5 s of its end is dropped. Needs `barge_in` off.
    pub demo: bool,
    /// A character file for `language`; the built-in character without one or if it can't be read.
    pub persona: Option<PathBuf>,
}

#[derive(Default)]
struct Shared {
    conversation: Arc<conversation::Shared>,
    /// The loudspeaker, if there is one.
    output: OnceLock<Arc<PlaybackState>>,
    download: downloader::Progress,
    /// `[pal.inbox]` for typed lines, while the routes run.
    inbox: Mutex<Option<Publisher>>,
}

impl Shared {
    fn inbox(&self) -> std::sync::MutexGuard<'_, Option<Publisher>> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The handle to the conversation's thread, held by the UI.
pub struct Agent {
    shared: Arc<Shared>,
    events: Receiver<AgentEvent>,
    worker: std::thread::JoinHandle<()>,
}

impl Agent {
    /// Returns at once; models load on the agent thread, which then sends `Ready` (or `Failed`).
    pub fn start(cfg: AgentConfig) -> Self {
        let shared = Arc::new(Shared::default());
        let (tx, events) = channel();
        let sh = shared.clone();
        let worker = std::thread::spawn(move || {
            match run(cfg, sh.clone(), tx.clone()) {
                Ok(()) | Err(Error::Stopped) => {}
                Err(e) => drop(tx.send(AgentEvent::Failed(e.to_string()))),
            }
            sh.conversation.set(State::Stopped);
        });
        Self { shared, events, worker }
    }

    /// Bytes downloaded so far and in all; both 0 without a running download.
    pub fn download(&self) -> (u64, u64) {
        let progress = &self.shared.download;
        (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed))
    }

    /// Answers `text` as if the user had said it; dropped until Pal listens.
    pub fn type_line(&self, text: &str) {
        if let Some(inbox) = self.shared.inbox().as_ref()
            && let Err(e) = inbox.blocking_send(Input::Typed(text.into()).to_message())
        {
            eprintln!("llm_pal: typed line: {e}");
        }
    }

    /// Asks the agent thread to quit; `is_finished` tells when it has released microphone and models.
    pub fn stop(&self) {
        self.shared.conversation.quit.store(true, Ordering::SeqCst);
    }

    pub fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }

    pub fn state(&self) -> State {
        match self.shared.conversation.state.load(Ordering::Relaxed) {
            0 => State::Loading,
            1 => State::Listening,
            2 => State::Thinking,
            3 => State::Speaking,
            _ => State::Stopped,
        }
    }

    /// Level of Pal's voice, 0..1.
    pub fn level(&self) -> f32 {
        self.shared.output.get().map_or(0.0, |o| o.level())
    }

    /// True while the user's speech is heard.
    pub fn hearing(&self) -> bool {
        self.shared.conversation.hearing.load(Ordering::Relaxed)
    }

    pub fn poll(&self) -> Option<AgentEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for Agent {
    /// Waits for the models to be released: llama.cpp aborts the process if it exits with Metal buffers still alive.
    fn drop(&mut self) {
        self.stop();
        let deadline = Instant::now() + STOP_WAIT;
        while !self.worker.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
