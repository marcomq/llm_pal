# Write a module

[Architecture](../ARCHITECTURE.md) · [Messages](events.md) · [Testing](verification.md)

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

`Context` offers `cx.send(out)`, `cx.now()` and `cx.cancelled()`. Ticks come only to modules with a ticker in the wiring: `audio_in` (every 10 ms), `audio_out` and `party`.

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

[`modules/normalize_spaces/`](../rust/pal/src/modules/normalize_spaces/mod.rs) shows a finished small module, connected in the app.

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

**A step on the way to a reply**, such as a lookup, also gets a variant for its result in `pipeline::In`, one for its input in `pipeline::Out`, and its place in the `match` of [`modules/pipeline/`](../rust/pal/src/modules/pipeline/mod.rs). The conversation stays as it is.

**A module that only listens in** is an observer and needs less: copy [`modules/statistics/`](../rust/pal/src/modules/statistics/mod.rs), name it in `modules/mod.rs`, and add a line in `app/profile.rs` and one in `app/load.rs`. Queue, route and stopping follow from the profile.

A module on the way between two others leaves both unchanged. The test `the_profile_puts_a_module_on_the_way_of_typed_lines` in `app/tests.rs` shows it: with `normalize_spaces` in the profile, `"Was   ist  das?"` reaches the conversation as `"Was ist das?"`, without it unchanged.

Another implementation of an existing module needs only its file, a variant in `app/profile.rs` and its line in `app/load.rs`.

## Rules

- Match every variant of `In`, without a `_` branch.
- Return an error if the work fails. The wiring reports it.
- Work that takes long asks `cx.cancelled()` now and then. `audio_out` must not block at all, so that `Stop` and `Pause` get through.
- Use `cx.now()` for deadlines, so tests can set the time.
- What a module needs besides messages, such as a model or its half of the audio device, it gets when it is made.
