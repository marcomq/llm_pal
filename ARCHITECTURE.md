# Architecture

Pal is one process made of modules. Each module has **one input type, one output type and one handler**. mq-bridge carries the messages between them. Where a module's output goes is decided in [`app/wiring.rs`](rust/pal/src/app/wiring.rs), where the conversation's requests go in [`transport.rs`](rust/pal/src/transport.rs).

## The way of a reply

~~~mermaid
flowchart LR
  UI[Godot or another host] -->|typed line| C[conversation]
  AI[audio_in] -->|speech events| C
  C <-->|sound, text| STT[stt]
  C -->|request| PL[pipeline]
  PL <-->|1. last turns| M[memory]
  PL <-->|2. character| P[persona]
  PL -->|3. prompt| L[llm]
  PL -->|or a fixed reply| T[tts]
  L -->|tokens| T
  T -->|sound| AO[audio_out]
  AO -->|sentence started, ended| C
  C -->|what to show| UI
  C -.->|what happened| O[observers]
~~~

The conversation is an event-driven state machine. What comes after its request is decided in one module, `pipeline`: it asks `memory`, then `persona`, which either has a fixed reply or a prompt for `llm`. Tokens and sound go straight from module to module. Not drawn:

- the conversation's controls: hold, release and stop for `tts`, pause, resume and stop for `audio_out`, "Pal speaks" for `audio_in`
- the reports of the modules to the conversation
- two optional modules: `party` sits between `stt` and the conversation, `normalize_spaces` between a typed line and the conversation

The diagram at the top of `app/wiring.rs` shows every topic and route. [Messages](docs/events.md) lists what travels there.

## The parts

| Part | Job | Implementations |
|---|---|---|
| `conversation` | Decides when a turn starts, goes on and ends | one |
| `audio_in` | Microphone → speech events with their sound | `Microphone`, `Nothing`; `Wav` in tests |
| `stt` | Sound → text | `Parakeet`, `Scripted` |
| `party` | Party mode: is a line meant for Pal, has the room gone quiet | `Party`, only in party mode |
| `pipeline` | The steps to a reply, in order | `Standard`, `Plain` without a character |
| `memory` | Adds the last turns to a request | `History` |
| `persona` | Answers with a fixed reply, or makes the prompt with the character | `Persona` |
| `llm` | Prompt → tokens | `Brain` (local model, server or both), `Scripted` |
| `tts` | Tokens → sentences → sound | `Speech` with Pocket TTS, Fish Audio or no sound |
| `audio_out` | Plays sound and reports what is really heard | `Speaker`, `Capture` |
| `statistics` | An observer: counts replies and how they ended | `Statistics`, off in the app |
| `normalize_spaces` | Tidies typed lines. The smallest module, as an example | `NormalizeSpaces`, off in the app |

All but `conversation` are in `modules/`, one folder each. `modules/template/` is the empty one, to copy for a new module. The conversation is the control center, not a module: it reads one topic, `pal.inbox`, and sends to the others.

## Commands, facts, streams

| Kind | Example | Receiver |
|---|---|---|
| Command: do this | `Request`, `Stop` | Exactly one |
| Fact: this happened | `ReplyStarted`, `Interrupted` | None, one or many observers |
| Stream | Tokens, sound | The next module, without a detour |

A module whose answer matters is a step in `pipeline`. A module that only listens in, such as a log or statistics, is an observer: it can't change, delay or break a reply, and may miss facts if it is too slow.

## Rules

1. **One in, one out.** A module implements `Module` with `In`, `Out` and `handle`. It handles one input at a time.
2. **Modules don't know each other**, and they contain no routing. They use only the module interface and the shared message types. The exception is `pipeline`: its job is the order of the steps, so it knows their messages.
3. **Modules are connected in one place**, `app/wiring.rs`. It has one `match` per module over its `Out`, so the compiler finds a variant without a receiver. Each command has exactly one receiver.
4. **Only the conversation decides about turns.** The modules do their work and report.
5. **Every turn ends once**: its reply is complete and begins to be heard, or it is interrupted, dropped or failed.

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
  transport/      the shared message types, facts for observers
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
