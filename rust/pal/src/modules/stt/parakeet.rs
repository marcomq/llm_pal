//! Parakeet TDT behind mq-bridge-onnx's `transcribe` endpoint.

use std::path::Path;
use std::sync::OnceLock;

use mq_bridge::models::Endpoint;
use mq_bridge::{Caller, CanonicalMessage, Route};
use serde::Deserialize;
use tokio::runtime::Handle;

use super::{In, Out};
use crate::modules::{Context, Module};
use crate::{Error, Result};

/// The model's own route, which outlives the module: whoever stops Pal stops it.
pub const PARAKEET_ROUTE: &str = "pal_parakeet";
const REQUESTS: &str = "pal.parakeet";
const CAPACITY: usize = 16;
/// Parakeet loads while the route starts; on a phone, and beside the other models, that takes well over
/// mq-bridge's default of 5 s.
const STARTUP_MS: u64 = 120_000;

fn err(e: impl std::fmt::Display) -> Error {
    Error::Stt(e.to_string())
}

#[derive(Deserialize)]
struct Heard {
    text: String,
}

/// Registers mq-bridge-onnx and points VAD and Smart Turn at its ONNX Runtime (ort allows one per process).
/// Call it before any other ONNX model loads.
fn share_onnx_runtime() -> Result<()> {
    static REGISTERED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    REGISTERED.get_or_init(|| mq_bridge_onnx::register().map_err(|e| format!("{e:#}"))).clone().map_err(err)?;
    crate::onnx::use_environment(mq_bridge_onnx::environment().map_err(err)?.clone());
    Ok(())
}

/// Deploys the caller; `model` is the Parakeet TDT folder, which detects the language itself.
async fn caller(model: &Path) -> Result<Caller> {
    share_onnx_runtime()?;
    let path = model.to_str().ok_or_else(|| err("model path is not UTF-8"))?;
    let endpoint = serde_json::from_value(serde_json::json!({ "custom": { "name": mq_bridge_onnx::NAME, "config": {
        "task": "transcribe", "model": path, "threads": crate::cpu::fast_cores(),
    }}}))
    .map_err(err)?;
    let route = Route::new(Endpoint::new_memory(REQUESTS, CAPACITY), endpoint).with_startup_timeout_ms(STARTUP_MS);
    Caller::deploy(PARAKEET_ROUTE, route).await.map_err(|e| err(format!("{}: {e:#}", model.display())))
}

pub struct Parakeet {
    rt: Handle,
    caller: Caller,
}

impl Parakeet {
    /// Loads the model folder and warms it up: the first transcription is slow.
    pub fn start(rt: &Handle, model: &Path) -> Result<Self> {
        let parakeet = Self { rt: rt.clone(), caller: rt.block_on(caller(model))? };
        parakeet.transcribe(&[0.0; 16_000])?;
        Ok(parakeet)
    }

    /// Text of 16 kHz mono speech, empty if nothing was understood.
    pub fn transcribe(&self, pcm: &[f32]) -> Result<String> {
        let answer = self.rt.block_on(self.caller.call_message(pcm_message(pcm))).map_err(|e| err(format!("{e:#}")))?;
        let heard: Heard = serde_json::from_slice(&answer.payload).map_err(err)?;
        Ok(heard.text.trim().to_string())
    }
}

impl Module for Parakeet {
    type In = In;
    type Out = Out;

    fn handle(&mut self, In::Transcribe { id, pcm }: In, cx: &Context<Out>) -> Result<()> {
        cx.send(Out::Transcribed { id, text: self.transcribe(&pcm)? })
    }
}

/// 16 kHz mono speech as mq-bridge-onnx's `transcribe` task reads it.
fn pcm_message(pcm: &[f32]) -> CanonicalMessage {
    CanonicalMessage::new(pcm.iter().flat_map(|s| s.to_le_bytes()).collect(), None)
        .with_metadata_kv(mq_bridge_onnx::DTYPE_KEY, "float32")
        .with_metadata_kv(mq_bridge_onnx::SHAPE_KEY, pcm.len().to_string())
        .with_metadata_kv("audio_sample_rate", "16000")
}
