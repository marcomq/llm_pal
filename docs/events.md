# Messages

[Architecture](../ARCHITECTURE.md) · [Dispatching](dispatcher.md)

Each topic carries one Rust type. A module's `In` and `Out` are in its `mod.rs`, the conversation's `Input` and `Spoken` in [`conversation/input.rs`](../rust/pal/src/conversation/input.rs). Only what several parts share, such as `Token`, is in [`transport/messages.rs`](../rust/pal/src/transport/messages.rs). `Out` never travels itself: the wiring turns it into the receiver's input.

A message is the type as JSON, made by serde ([`transport/wire.rs`](../rust/pal/src/transport/wire.rs)). Sound travels as raw samples, with the JSON beside it in the metadata.

## From the conversation

| Topic, type | Message | Meaning |
|---|---|---|
| `pal.stt`, `stt::In` | `Transcribe` | Text for this speech, please |
| `pal.llm`, `llm::In` | `Reply` | Answer the last of these messages |
| | `Prefill` | Read the conversation so far |
| | `ReadAhead` | Read a line the user is still saying, up to its last word |
| `pal.speech`, `tts::In` | `Hold`, `Release`, `Discard` | Keep a reply to a pause until the user has finished, then say or drop it |
| | `Token` | A fixed reply or the greeting |
| | `Stop` | Say nothing more of this turn |
| `pal.audio_out`, `audio_out::In` | `Pause`, `Resume` | Hold the voice where it is, go on |
| | `Stop` | Drop the sound of this turn and of all before it |
| `pal.audio_in`, `audio_in::In` | `SetVoiceActive` | Pal's voice started or stopped |

## From module to module

| Sender | Output | Receiver |
|---|---|---|
| `llm` | `Token` | `tts` |
| `tts` | `Sound` | `audio_out`, as `Play` |
| `stt` | `Transcribed` | the conversation |

A `Token` looks the same whether it comes from a server, the local model or a fixed reply. The last one says how the reply ended: complete, cancelled or failed.

## To the conversation

Everything the conversation reacts to arrives as `Input` on `pal.inbox`, in one order.

| Sender | Output | Arrives as |
|---|---|---|
| `audio_in` | `SpeechStart`, `Pause`, `Resume`, `Segment`, `BargeIn`, `Hearing`, `Opened`, `Live`, `Lost` | `Event` |
| `stt` | `Transcribed`, or why there is no text | `Transcribed` |
| `llm` | `Prefilled` | `Spoken::Prefilled` |
| `tts` | `Begun`, `Said`, `Done`, `Failed`, `Unvoiced` | `Spoken::FirstPiece`, the others under the same name |
| | `Unspoken` | `Spoken::Ended` |
| `audio_out` | `SentenceStarted`, `SentenceEnded` | `Spoken::Audible`, `Spoken::Ended` |
| wiring | an error in a module | `Spoken::Failed` or `Spoken::AudioLost` |
| host | a typed line | `Typed` |
| ticker, 50 per second | | `Tick` |

How a reply ends, seen from the conversation:

| Report | Means | Doesn't mean |
|---|---|---|
| `Said` | A sentence is queued for the voice | that it was heard |
| `Audible` | A sentence began to play. Only these stay in the history of an interrupted reply | that it was heard to its end |
| `Unvoiced` | The voice failed on this sentence. The reply goes on | that the turn failed |
| `Done` | All sentences of the turn are queued. The turn ends once it is also heard, or the voice is silent | that Pal is silent |
| `Failed` | The turn ended without the rest of its reply. What is queued still plays | that the run ended |

A turn is `turn-<n>`, the greeting `turn-0`. Sentences and transcripts are numbered through the whole run. A report about an ended turn is ignored.

## To the host

The host is the only receiver of `AgentEvent`. It reads them from `Agent::poll`: `Ready`, `Heard`, `Said`, `TurnDone`, `Interrupted`, `Ignored`, `ReplyFailed`, `Failed`. Godot turns them into signals.
