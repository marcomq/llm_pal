# Dispatching with mq-bridge

[Architecture](../ARCHITECTURE.md) · [Messages](events.md)

mq-bridge (2.2.0) is the only dispatcher between threads. `memory`, `persona` and `party` need none: the conversation calls them. A small binding, [`app/binding.rs`](../rust/pal/src/app/binding.rs), connects it to the [module interface](module-development.md), so a module's logic doesn't deal with routes. Only `wire.rs` and the implementations for LLM servers and Parakeet use mq-bridge themselves.

## Who decides what

| Decision | Made in |
|---|---|
| Which module gets a module's output | `app/wiring.rs`, once at startup |
| Which module gets the conversation's commands | `transport.rs`, one method per command |
| What comes next on the way to a reply | `conversation/ask.rs`, one `match` |
| Which code handles it | The module's `match` over `In` |
| What the turn does next | `Conversation::handle` |

## What mq-bridge does

| Need | Part |
|---|---|
| One ordered queue per module | Memory topic, 1024 messages |
| A thread for each handler | `ThreadedHandler` |
| Start and stop everything | `Topology`, `STOP_ORDER` |
| Skip and stop cancelled work | `CancelHandle` |
| Ticks | `static` source with `limiter`, batch size 1 |
| Tokens of an LLM server | `StreamCaller` |

Messages in one queue stay in order. Between queues there is no order: a `Stop` on `pal.audio_out` can overtake sound still on its way, so `audio_out` remembers which turns were stopped.

## Cancelling

The key that holds the turn decides whether a cancel may skip a message:

| Key | Used for |
|---|---|
| `correlation_id` | Requests and tokens: a cancelled turn's work is skipped and running work stops |
| `turn` | Controls, sound and reports: a cancel never skips them |

| The conversation calls | Generation | Held sentences | Running voice |
|---|---|---|---|
| `cancel` | stops | – | – |
| `discard` | stops | dropped | – |
| `interrupt` | stops | – | cut off |

What still arrives of an ended turn is ignored: each report carries its turn.

`ReadAhead` has an id of its own: the next request to the model cancels it. The history is no message, so a cancel never touches it.

## Failures

A failed message is never delivered again, as that could repeat a reply or a paid request. The wiring reports an error or a panic of a handler and acknowledges the message:

| Where | What follows |
|---|---|
| `llm`, `tts` | `Failed`: the turn ends, Pal keeps listening |
| `stt` | An error instead of the text: nothing was understood |
| `audio_in`, `audio_out`, lost sound | `AudioLost`: the run ends with a message |
| `memory`, `persona`, `party` | They run in the conversation, so a panic there ends the run |
| the conversation | The run ends |

An unreadable message is an error like any other, never a default. A server that fails before its first token can be replaced by the local model (`AgentConfig.fallback`).

"Never skipped" isn't "always arrives":

- A full queue makes its sender wait until there is room. The queues hold 1024 messages each. The conversation must never wait for one, as it could no longer be stopped then. So before each input it looks at the backlog of `llm`, normally a handful: with 256 messages waiting, the model is stuck and the run ends with a message.
- A report that can't be sent is only logged. If sound is lost, that ends the run.
- While a transcript is awaited, other inputs wait. After 30 s without it, or with 256 inputs waiting, the run ends.
- Stopping a route doesn't wait for its queue to empty. The topics live as long as the process, so `deploy` empties them before the next run.

An error while loading or connecting ends the run before `Ready`, with `AgentEvent::Failed`. The table above is about a running conversation.
