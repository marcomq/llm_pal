# Architecture

Pal is one process made of modules. There are two kinds:

- **Modules with a route** work at the same time as the others, or wait for a device, a model or a server: `audio_in`, `stt`, `llm`, `tts`, `audio_out`. Each has one input type, one output type and one handler on a thread of its own. mq-bridge carries the messages between them.
- **Modules that are called** only compute and never wait: `memory`, `persona`, `party`. The conversation owns them and calls their methods.

Where a module's output goes is decided in [`app/wiring.rs`](rust/pal/src/app/wiring.rs), where the conversation's requests go in [`transport.rs`](rust/pal/src/transport.rs).

## The way of a reply

~~~mermaid
flowchart LR
  UI[Godot or another host] -->|typed line| C[conversation]
  AI[audio_in] -->|speech events| C
  C <-->|sound, text| STT[stt]
  C -->|prompt| L[llm]
  C -->|or a fixed reply| T[tts]
  L -->|tokens| T
  T -->|sound| AO[audio_out]
  AO -->|sentence started, ended| C
  C -->|what to show| UI
~~~

The conversation is an event-driven state machine. The steps to a reply are in one file, [`conversation/ask.rs`](rust/pal/src/conversation/ask.rs): the last turns from `memory`, then `persona`, which has either a fixed reply for `tts` or a prompt for `llm`. Tokens and sound go straight from module to module. Not drawn:

- the conversation's controls: hold, release and stop for `tts`, pause, resume and stop for `audio_out`, "Pal speaks" for `audio_in`
- the reports of the modules to the conversation
- `memory`, `persona` and `party`, which are part of the conversation

The diagram at the top of `app/wiring.rs` shows every topic and route. [Messages](docs/events.md) lists what travels there.

## The parts

| Part | Job | Implementations |
|---|---|---|
| `conversation` | Decides when a turn starts, goes on and ends | one |
| `audio_in` | Microphone → speech events with their sound | `Microphone`, `Nothing`; `Wav` in tests |
| `stt` | Sound → text | `Parakeet`, `Scripted` |
| `party` | Party mode: is a line meant for Pal, has the room gone quiet | `Party`, only in party mode |
| `memory` | Keeps the last turns | `History` |
| `persona` | Answers with a fixed reply, or makes the prompt with the character | `Persona` |
| `llm` | Prompt → tokens | `Brain` (local model, server or both), `Scripted` |
| `tts` | Tokens → sentences → sound | `Speech` with Pocket TTS, Fish Audio or no sound |
| `audio_out` | Plays sound and reports what is really heard | `Speaker`, `Capture` |

All but `conversation` are in `modules/`, one folder each. `modules/template/` is the empty one, to copy for a new module with a route. The conversation is the control center, not a module: it reads one topic, `pal.inbox`, and sends to the others.

## Commands, reports, streams

| Kind | Example | Receiver |
|---|---|---|
| Command: do this | `Reply`, `Stop` | Exactly one |
| Report: this happened | `Transcribed`, `Said` | The conversation |
| Stream | Tokens, sound | The next module, without a detour |

## Rules

1. **One in, one out.** A module with a route implements `Module` with `In`, `Out` and `handle`. It handles one input at a time.
2. **Modules don't know each other**, and they contain no routing. They use only the module interface and the shared message types.
3. **Routes are connected in one place**, `app/wiring.rs`. It has one `match` per module over its `Out`, so the compiler finds a variant without a receiver. Each command has exactly one receiver.
4. **Only the conversation decides about turns.** The modules do their work and report.
5. **A queue needs a reason.** A module gets a route only if it waits or works at the same time as the others. Otherwise a method call is simpler and faster.
6. **Every turn ends once**: its reply is complete and begins to be heard, or it is interrupted, dropped or failed.

## Audio

`audio_in` and `audio_out` are separate modules with separate tests. With a real device they share it, because echo cancellation needs the microphone and the loudspeaker on one clock.

~~~mermaid
flowchart LR
  D[duplex device] -->|recorded sound, what was played| AI[audio_in]
  AO[audio_out] -->|sound to play| D
~~~

`app/load.rs` opens the device and gives each module its half. The text profile opens no device at all.

## Life of a run

`Agent::start` runs everything on a thread of its own: load the parts the [profile](docs/configuration.md) names, connect them, wait until the conversation ends, stop the routes and release the models. A changed setting starts a new run, and `Runner` lets the old one end first. If a module fails, its turn ends as failed. If the audio is lost, the run ends with a message. See [Dispatching](docs/dispatcher.md#failures).

## Where things are

~~~text
rust/pal/src/
  app/            profile, loading, wiring, start and stop
  conversation/   the control center: one file per part of a turn
  modules/        one folder per module: messages, wire format, implementations, tests
  transport.rs    the conversation's way to the modules, the topics
  transport/      the shared message types
  think/          texts and word lists per language
  godot.rs        the Godot frontend, optional
  platform/       differences between Android and desktop
~~~

## Read on

- [Messages](docs/events.md): every message, its sender and receiver
- [Dispatching](docs/dispatcher.md): how mq-bridge is used, cancelling and failures
- [Write a module](docs/module-development.md): the interface and the steps
- [Configuration](docs/configuration.md): choosing implementations
- [Testing](docs/verification.md): what is tested where, and the conversation trace
- [Decision record](docs/adr/0001-event-modules.md): why it is built this way
- [AGENTS.md](AGENTS.md): the details of each step, for working on the code
