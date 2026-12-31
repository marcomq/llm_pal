//! Starting and stopping Pal, as a UI asks for it at any time: only one [`Agent`] runs, and the next one starts once
//! the last has let go of microphone and models.

use super::{Agent, AgentConfig};
use crate::conversation::{AgentEvent, State};
use crate::downloader;

#[derive(Default)]
pub struct Runner {
    running: Option<Agent>,
    /// The stopped agent until its thread has finished, and what starts then.
    pub(super) stopping: Option<Agent>,
    next: Option<AgentConfig>,
    /// Asked for by a start that never ran, so the next one does it.
    clear_llm_cache: bool,
}

impl Runner {
    /// Starts Pal with `cfg`, at once or when the last run has finished. Of several starts meanwhile the last counts.
    pub fn start(&mut self, cfg: AgentConfig) {
        self.stop();
        self.clear_llm_cache |= cfg.clear_llm_cache;
        self.next = Some(cfg);
        self.start_next();
    }

    pub fn stop(&mut self) {
        self.next = None;
        if let Some(agent) = self.running.take() {
            agent.stop();
            self.stopping = Some(agent);
        }
    }

    /// The next event, and the waiting start if it is time. Called again and again, such as once per frame.
    pub fn poll(&mut self) -> Option<AgentEvent> {
        self.start_next();
        self.running.as_ref().and_then(Agent::poll)
    }

    pub fn running(&self) -> Option<&Agent> {
        self.running.as_ref()
    }

    pub fn state(&self) -> State {
        if self.next.is_some() {
            return State::Loading;
        }
        self.running.as_ref().map_or(State::Stopped, Agent::state)
    }

    fn start_next(&mut self) {
        if self.stopping.as_ref().is_some_and(|a| !a.is_finished()) {
            return;
        }
        self.stopping = None;
        let Some(cfg) = self.next.take() else { return };
        if std::mem::take(&mut self.clear_llm_cache) {
            let _ = downloader::remove_llm_caches(&cfg.model_dir).inspect_err(|e| eprintln!("llm_pal: {e}"));
        }
        self.running = Some(Agent::start(cfg));
    }
}
