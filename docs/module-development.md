# Write a module

[Architecture](../ARCHITECTURE.md) · [Messages](events.md) · [Testing](verification.md)

## Does it need a route?

Only if it waits for something, such as a device, a model, a server or a database, or works at the same time as the others. Then it gets the interface below, a topic and a thread of its own.

A module that only computes is a struct with methods, which the conversation owns and calls. [`modules/memory/`](../rust/pal/src/modules/memory/history.rs) is the smallest example. Rules for it: no waiting, no I/O, the time as an argument.

## The interface

From [`modules/mod.rs`](../rust/pal/src/modules/mod.rs):

~~~rust
pub trait Module: Send + 'static {
    type In;
    type Out;

    /// An error means the work failed; the turn it belongs to ends.
    fn handle(&mut self, input: Self::In, cx: &Context<Self::Out>) -> Result<()>;

    /// About every 20 ms, for modules that watch something.
    fn tick(&mut self, _cx: &Context<Self::Out>) -> Result<()> { Ok(()) }
}
~~~

`Context` offers `cx.send(out)`, `cx.now()` and `cx.cancelled()`. Ticks come only to modules with a ticker in the wiring: `audio_in` (every 10 ms) and `audio_out`.

## The template

[`modules/template/`](../rust/pal/src/modules/template/mod.rs) is the empty module: it passes its input on unchanged. Only the tests compile it, so it always fits the interface and is never part of the app.

~~~rust
impl Module for Template {
    type In = In;
    type Out = Out;

    fn handle(&mut self, input: In, cx: &Context<Out>) -> Result<()> {
        match input {
            In::Text { turn, text } => cx.send(Out::Text { turn, text }),
        }
    }
}
~~~

| File | Holds |
|---|---|
| `mod.rs` | `In`, `Out` and what the module does |
| `wire.rs` | The topic of `In`, whether a cancel skips a message, and where its sound is, if any. Serde makes the message from the type |
| `tests.rs` | Inputs and the outputs they give |
| one more per implementation | If there are several, such as `speaker.rs` and `capture.rs` |

## Steps

1. Copy `modules/template/`, rename `Template` and write `mod.rs`, `wire.rs` and `tests.rs`.
2. Name the module in `modules/mod.rs`, without the `#[cfg(test)]` of the template.
3. Give it a topic in `transport.rs`, also in `clear_topics`.
4. Say in `app/profile.rs` and `app/load.rs` when it runs and what it is made with.
5. In `app/wiring.rs`, add its route, who gets its output, and its place in the diagram.
6. Add its messages to the [message tables](events.md).

**A step on the way to a reply** has its place in [`conversation/ask.rs`](../rust/pal/src/conversation/ask.rs). One that only computes is one more call there. One that waits, such as a lookup in a database or on the web, needs a route: the conversation asks it over its topic and goes on once the answer arrives as an `Input`, as it does with `stt` ([`conversation/transcript.rs`](../rust/pal/src/conversation/transcript.rs)).

Another implementation of an existing module needs only its file, a variant in `app/profile.rs` and its line in `app/load.rs`.

## Rules

- Match every variant of `In`, without a `_` branch.
- Return an error if the work fails. The wiring reports it.
- Work that takes long asks `cx.cancelled()` now and then. `audio_out` must not block at all, so that `Stop` and `Pause` get through.
- Use `cx.now()` for deadlines, so tests can set the time.
- What a module needs besides messages, such as a model or its half of the audio device, it gets when it is made.
