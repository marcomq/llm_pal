//! The process-wide ONNX Runtime, shared by speech recognition, VAD and Smart Turn: ort allows one per process.

use std::sync::OnceLock;

use ort::environment::Environment;

use crate::Error;

static ENVIRONMENT: OnceLock<Result<Environment, String>> = OnceLock::new();

/// The process-wide ONNX Runtime, shared by every model.
pub fn environment() -> Result<&'static Environment, Error> {
    ENVIRONMENT
        .get_or_init(|| ort::init().with_name("llm_pal").build().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| Error::Vad(format!("ONNX Runtime did not start: {e}")))
}

/// Runs every model in `env` instead of starting its own; ort allows one per process. False if one is set already.
pub fn use_environment(env: Environment) -> bool {
    ENVIRONMENT.set(Ok(env)).is_ok()
}
