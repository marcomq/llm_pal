# Dispatching with mq-bridge

[Architecture](../ARCHITECTURE.md) · [Messages](events.md)

mq-bridge (2.2.0) is the only dispatcher. A small binding, [`app/binding.rs`](../rust/pal/src/app/binding.rs), connects it to the [module interface](module-development.md), so a module's logic doesn't deal with routes. Only `wire.rs` and the implementations for LLM servers and Parakeet use mq-bridge themselves.

## Who decides what

| Decision | Made in |
|---|---|
| Which module gets a module's output | `app/wiring.rs`, once at startup |
| Which module gets the conversation's commands | `transport.rs`, one method per command |
| What comes next on the way to a reply | `modules/pipeline/`, one `match` |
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

## Observers

`Transport::tell` puts a copy of each fact into every observer's own queue and never waits. If a queue is full (1024 facts), this observer loses the fact and the others don't. It sees the gap in the numbers, and the number of lost facts is logged at the end of the run.

mq-bridge's subscriber mode isn't used: in 2.2.0, routes on one topic share a subscriber id, and the topic keeps old facts for new subscribers.

An error or panic of an observer is only logged. Observers stop last and side by side: one that hangs delays the end of a run by 5 s, however many there are.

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

A request keeps its id on every hop through the pipeline, so a cancel also stops it on the way back from `memory` or `persona`. `ReadAhead` has an id of its own. `Remember` and `Cut` have none: what was said is kept whatever is cancelled.

## Failures

A failed message is never delivered again, as that could repeat a reply or a paid request. The wiring reports an error or a panic of a handler and acknowledges the message:

| Where | What follows |
|---|---|
| `pipeline`, `memory`, `persona`, `llm`, `tts` | `Failed`: the turn ends, Pal keeps listening |
| `stt` | An error instead of the text: nothing was understood |
| `audio_in`, `audio_out`, lost sound | `AudioLost`: the run ends with a message |
| `party` | Only logged. A transcript that never comes ends the run after 30 s |
| `normalize_spaces` | Only logged. The typed line is lost |
| observers | Only logged |
| the conversation | The run ends |

An unreadable message is an error like any other, never a default. A server that fails before its first token can be replaced by the local model (`AgentConfig.fallback`).

"Never skipped" isn't "always arrives":

- A full queue makes its sender wait until there is room. The queues hold 1024 messages each. `pipeline` and its steps send to each other, so with full queues they would wait for each other for good. It doesn't get that far: before each input the conversation looks at their backlog, normally a handful. With 256 messages waiting, a step is stuck and the run ends with a message.
- A report that can't be sent is only logged. If sound is lost, that ends the run.
- While a transcript is awaited, other inputs wait. After 30 s without it, or with 256 inputs waiting, the run ends.
- Stopping a route doesn't wait for its queue to empty. The topics live as long as the process, so `deploy` empties them before the next run.

An error while loading or connecting ends the run before `Ready`, with `AgentEvent::Failed`. The table above is about a running conversation.
