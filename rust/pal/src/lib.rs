//! Pal: a voice assistant.
//!
//! ```text
//! godot          optional adapter (default): PalNode::start, signals back to the UI
//! app            loads the parts a profile names, connects them (app/wiring.rs), stops them
//! conversation   the control: one input at a time, a match over the phase   ← start reading here
//! transport      the conversation's way to the other parts, and the messages
//! modules        the parts, each with one input, one output and one handler (modules/mod.rs)
//! think          texts and word lists per language, prosody tags
//! ```
//!
//! Each module's doc shows only what happens inside it; how they connect is drawn once, in `app/wiring.rs`.
//! See AGENTS.md for each step.

pub mod app;
pub mod audio_device;
pub mod conversation;
mod cpu;
pub mod downloader;
#[cfg(feature = "godot")]
mod godot;
pub mod modules;
mod onnx;
mod platform;
pub mod think;
pub mod transport;

/// Optional host setup. Route stderr to logcat on Android and install the platform tracing filter.
/// Hosts that configure their own logging can skip this.
pub fn init_logging() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        platform::init_log();
        use tracing_subscriber::EnvFilter;
        use tracing_subscriber::filter::LevelFilter;
        let filter =
            EnvFilter::builder().with_default_directive(LevelFilter::OFF.into()).parse_lossy(platform::log_filter());
        let _ =
            tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false).with_writer(std::io::stderr).try_init();
    });
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("resampler: {0}")]
    Resample(String),
    #[error("VAD: {0}")]
    Vad(String),
    #[error("Smart Turn: {0}")]
    Turn(String),
    #[error("audio: {0}")]
    Audio(String),
    #[error("stt: {0}")]
    Stt(String),
    #[error("llm: {0}")]
    Llm(String),
    #[error("tts: {0}")]
    Tts(String),
    #[error("routes: {0}")]
    Routes(String),
    #[error("profile: {0}")]
    Profile(String),
    #[error("download: {0}")]
    Download(String),
    /// `Agent::stop` came during loading.
    #[error("stopped")]
    Stopped,
}

pub type Result<T> = std::result::Result<T, Error>;
