# Testing

[Architecture](../ARCHITECTURE.md) · [Messages](events.md) · [Configuration](configuration.md)

Every module has one input and one output, so most tests have the same shape: send messages in, compare what comes out.

## What is tested where

| Level | What runs | Where |
|---|---|---|
| Module | One module, its handler called directly | `modules/*/tests.rs` and next to the code |
| Conversation | The conversation over its topics, with a clock the test sets | `conversation/tests.rs` |
| Turn rules | The conversation under generated orders of inputs | `conversation/properties.rs` |
| App | All routes, from a typed line to the reply, with a scripted model | `app/tests.rs` |
| Scenarios | The same from the microphone's events to the samples the device plays | `app/scenarios.rs` |
| Models | Real models and recordings, needs the files | `rust/pal/tests/main.rs` and tests marked `#[ignore]` |
| Device | The real app: echo, timing, Android | By hand, list in [AGENTS.md](../AGENTS.md) |

Paths without a folder in front are relative to `rust/pal/src`. No automated test covers a real microphone or loudspeaker in a conversation, or Godot as a whole.

`Speaker` and `Capture` pass the same tests, so what a test sees in the capture also holds for the loudspeaker. The speaker's own tests and the scenarios call its output callback, as the device would, and look at the samples. That shows which samples Pal hands over, not what a real device does with them: its latency, its echo and a device that disappears are checked by hand.

## Turn rules

`conversation/properties.rs` lets a user speak, pause, go on and type, while replies are made, play and fail at any moment. It does so in the normal mode, with barge-in, in demo mode and in party mode. After each step it checks:

1. A turn is reported at most once.
2. Nothing of an ended turn is shown.
3. A held reply is not released while the user speaks.
4. The history holds no more of an interrupted reply than was heard.
5. An observer learns of each reply once that it started and once how it ended, without a gap in the numbers.

At the end, the conversation must come to rest and answer the next line exactly once. A failure is shrunk to a few steps and kept in `rust/pal/proptest-regressions/`, which belongs in git.

## Pipeline and observers

| Question | Test in `app/tests.rs` |
|---|---|
| Can the steps be changed alone? | `another_pipeline_leaves_the_character_out_and_only_the_prompt_changes` |
| Does a cancel reach a request on every hop, and is the history kept? | `a_cancelled_request_ends_at_its_next_step_and_the_history_is_kept` |
| Can Pal be stopped and started again while a step hangs? | `a_stuck_step_keeps_pal_neither_from_stopping_nor_from_starting_again` |
| Can an observer change a reply? | `the_replies_are_the_same_with_statistics_and_with_observers_that_fail_or_hang` |
| What if one is too slow? | `a_hanging_observer_loses_facts_and_sees_it_from_their_numbers` |
| Does one hold up the end, or get old facts? | `stopping_waits_for_hanging_observers_together_and_the_next_run_gets_no_old_facts` |

What the routes cost: `the_routes_add_little_to_the_first_answer` in `conversation/perf.rs`.

## Rules for tests

- Wait for a message, never for a fixed time. Set the clock instead of sleeping.
- A test for a fixed bug must fail without the fix.
- A report from a user starts as a scenario in `app/scenarios.rs`.
- A test that fails now and then is a bug.
- No paid provider in tests.

## Running them

~~~sh
./check.sh        # format, unit tests with and without Godot, everything compiles
./check.sh full   # the same and clippy
./build.sh test   # all tests, including those that need the models
~~~

`check.sh` skips what is green for the same files. CI runs the format check and the unit tests on macOS, and the unit tests with and without Godot on Linux.

## Looking into a run

Pal writes to stderr, on Android to logcat under the tag `llm_pal`. After each spoken reply there is one line with its times, counted from the end of speech:

~~~text
llm_pal: turn-3 ms after end of speech: segment 412, text 530, prompt sent 531, first token 702, first sentence 866, audio 951
~~~

The numbers are an example. The **conversation trace** adds why Pal did what he did: a reply was held, released or dropped, the voice was paused, went on or was interrupted, speech was ignored or kept for later. It is off by default and never holds what was said.

~~~text
pal::trace: voice paused: the user speaks turn=3
pal::trace: interrupted turn=3 heard=1 of=2
pal::trace: reply asked for turn=4
~~~

| To see | Desktop | Android, before Pal starts |
|---|---|---|
| The trace | `RUST_LOG=pal::trace=debug` | `adb shell setprop debug.pal.log pal::trace=debug` |
| Every message at every route, with its age | `RUST_LOG=pal=trace` | `adb shell setprop debug.pal.log pal=trace` |

Speech that has no turn yet is counted to the last one. If the local model takes over from a server, that is always logged with its turn.
