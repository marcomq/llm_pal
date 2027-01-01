# Configuration

[Architecture](../ARCHITECTURE.md) · [Write a module](module-development.md)

`AgentConfig` in [`app.rs`](../rust/pal/src/app.rs) holds everything a run needs. Its `profile` names the implementations, where there is a choice (`memory` and `persona` have one each), and the observers ([`app/profile.rs`](../rust/pal/src/app/profile.rs)):

| Field | Choices | `Profile::voice` | `Profile::text` |
|---|---|---|---|
| `typed` | `Direct`, `NormalizeSpaces` | `Direct` | `Direct` |
| `audio_in` | `Microphone`, `None` | `Microphone` | `None` |
| `stt` | `Parakeet`, `Scripted(answers)`, `None` | `Parakeet` | `None` |
| `pipeline` | `Standard`, `Plain` | `Standard` | `Standard` |
| `llm` | `Model`, `Scripted(replies)` | as given | as given |
| `tts` | `Pocket`, `Text` | `Pocket` | `Text` |
| `audio_out` | `Speaker`, `Capture` | `Speaker` | `Capture` |
| `observers` | any of `Statistics` | none | none |

- `Text` splits a reply into sentences without making sound. `Capture` plays nothing and reports each sentence as started and ended, without a time at which it was audible. It keeps the sound only for a test that asked for it with `heard()`.
- `Plain` leaves the character out: the model gets only what was said. No greeting, no fixed replies.
- `Statistics` logs one line when a run ends. To switch it on: `cfg.profile.observers.push(Observer::Statistics)`.
- Refused before anything loads: the microphone without the speaker, as they share the device, and the microphone without speech recognition.

The other fields choose within an implementation:

| Setting | Effect |
|---|---|
| `remote`, `fallback` | A server answers instead of the local model. With `fallback`, the local model takes over if the server fails before any text |
| `fish` | Fish Audio speaks, with Pocket TTS as its fallback |
| `party` | Adds the module `party` |
| `barge_in`, `demo` | Whether speech over Pal's voice stops it, or is ignored until the reply has ended |
| `persona`, `voice`, `stt_model`, `llm_model` | Files in the model folder |

In the app, the settings form fills all this ([`godot.rs`](../rust/pal/src/godot.rs)). A host without Godot does it in Rust:

~~~rust
let agent = Agent::start(AgentConfig { profile: Profile::text(Llm::Model), ..config });
loop {
    let over = agent.is_finished();
    match agent.poll() {
        Some(AgentEvent::Ready { .. }) => agent.type_line("Wie spät ist es?"),
        Some(AgentEvent::Said(sentence)) => println!("{sentence}"),
        Some(AgentEvent::ReplyFailed(error)) => eprintln!("{error}"),
        // After `Failed` the run ends by itself.
        Some(AgentEvent::Failed(error)) => eprintln!("{error}"),
        Some(AgentEvent::TurnDone { .. }) => agent.stop(),
        Some(_) => {}
        None if over => break,
        // Nothing new: a UI asks again with its next frame.
        None => std::thread::sleep(Duration::from_millis(20)),
    }
}
~~~

`poll` returns `None` when nothing is new, not when the run is over: that is `is_finished`, asked before `poll` so that no last event is lost. Lines typed before `Ready` are dropped. There is one receiver of these events, so only one part of a host may poll. The settings are read when a run starts. To change one, start a new run with `Runner`.
