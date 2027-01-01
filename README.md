# llm_pal

Pal is a local voice companion written in Rust and running in Godot on macOS and Android. You talk, and Pal answers in
character as KITT (**K**inda **I**ntelligent, **T**otally **T**hirsty), with a voice. By default everything runs on
the device: no cloud and no account. Only the optional servers you set up yourself (an LLM server, Fish Audio) receive data.

**Fully offline, on a mid-range phone.** Speech recognition, turn detection, the language model and the voice all run
locally, in real time, on a phone with 6 GB of RAM (tested on a Pixel 6a). Once the files for the selected model,
language and voice are downloaded, Pal needs no internet connection with these settings. Switching to a model, language
or built-in voice whose files aren't on the device yet needs internet access once to download them.

> **Disclaimer:** Pal is a private hobby project and not an official product. It is not affiliated with, endorsed by or
> sponsored by Fish Audio, Kyutai, or the owners of Knight Rider or KITT. All names and trademarks belong to their
> owners. The software comes without warranty; you are responsible for how you use it and for the voices you choose.
>
> **Parody:** Pal's default character is an unofficial, non-commercial parody of the talking car from 1980s television:
> vain, thirsty and unreliable. It is not affiliated with or endorsed by the rights holders of the original series, and
> it does not use its footage, music, logos or voices.

## Architecture

Pal is also a worked example of a modular, event-driven app in Rust. Everything runs in one process, built from small
modules that don't know each other. Each has **one input type, one output type and one handler**.
[mq-bridge](https://crates.io/crates/mq-bridge) carries the messages between them, over in-memory queues.

The way of a reply:

```mermaid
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
```

| Part | Job | Made with |
|---|---|---|
| `conversation` | The control center: decides when a turn starts, goes on and ends | |
| `audio_in` | Microphone → speech events: echo cancellation, speech detection, end of turn, prosody | Silero VAD, Smart Turn |
| `stt` | Speech → text | Parakeet TDT through mq-bridge-onnx |
| `party` | Optional: is a line in a full room meant for Pal? | |
| `pipeline` | The steps to a reply, in order | |
| `memory` | Adds the last turns to a request | |
| `persona` | Answers with a fixed reply, or adds the character for the model | |
| `llm` | Prompt → tokens | Gemma, Granite and others through llama.cpp, or a server |
| `tts` | Tokens → sentences → sound | Kyutai Pocket TTS, optionally Fish Audio |
| `audio_out` | Plays the sound and reports what is really heard | |
| observers | Listen in without a say, such as `statistics`; off in the app | |

What this gives:

- **One place to see it all.** [`app/wiring.rs`](rust/pal/src/app/wiring.rs) connects the modules, below a diagram of
  every queue. The compiler finds a message without a receiver.
- **One place that decides.** Modules do their work and report. Only the conversation starts, holds, interrupts and
  ends replies, so you can cut in, go on after a pause or just say "mhm".
- **One place for the steps.** What happens between a request and its reply is one `match` in
  [`modules/pipeline/`](rust/pal/src/modules/pipeline/mod.rs). A new step leaves the conversation as it is.
- **Listening in is free.** Observers learn what happened, and can neither change nor hold up a reply.
- **Parts can be swapped.** A profile picks the implementations: microphone or none, local model or scripted
  replies, loudspeaker or capture. Godot is optional, too.
- **Tests without models or sound card.** They run from the microphone's events to the samples the device would play.
  Generated orders of inputs check the rules of a turn.
- **Easy to extend.** Copy the empty module [`modules/template/`](rust/pal/src/modules/template/mod.rs) and follow the
  steps in its doc: a topic, a line in the profile and its route. The modules next to it stay as they are.

More: [Architecture](ARCHITECTURE.md) · [Messages](docs/events.md) · [Dispatching](docs/dispatcher.md) ·
[Write a module](docs/module-development.md) · [Configuration](docs/configuration.md) · [Testing](docs/verification.md)

```
rust/pal         the app: modules/, conversation/, app/ (profile, loading, wiring), think/language/ (texts per language)
rust/pal-tts     Kyutai Pocket TTS in-process (model code from kyutai-labs/pocket-tts, MIT)
godot/           UI: KITT's voice box; language toggle top right
docs/            the architecture in detail
generate_voice/  makes a voice of one's own from a recording (separate crate, not part of the app)
scripts/         test recordings, UI graphics, benchmark of local models
```

## Build and run

To build the library without Godot, run `cargo build --release -p pal --no-default-features` from `rust/`.
A host can use `app::Agent` to start, send typed lines, poll events and stop.
`Profile::voice` opens local audio devices, `Profile::text` needs none. See [Configuration](docs/configuration.md).

```sh
./build.sh setup         # models and a test recording
./build.sh test          # all tests, including the ones that need the models
./build.sh godot         # Pal with the Godot display (models from models/ or $PAL_MODELS; $PAL_LLM picks the GGUF)
./build.sh install       # build the arm64 Android APK and install it with adb
./build.sh release       # signed release APK (keystore from GODOT_ANDROID_KEYSTORE_RELEASE_*)
```

A tag `v<version>` matching the version in `rust/Cargo.toml` makes the CI build the signed APK and publish a GitHub
release. It needs the repository secrets `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_ALIAS` and
`ANDROID_KEYSTORE_PASSWORD`.

Pal downloads missing models into its model folder on start, on the Mac and on Android alike: the first time about
2.4 GB with Granite 3.3 2B as the default model, about 4.0 GB with Gemma 4 E2B (see "Local model").

The UI starts in English; German is one tap away.

## Local model

The settings offer Gemma 4 E2B (3.1 GB, fast, best German), Granite 3.3 2B (1.5 GB), SmolLM3 3B (1.9 GB, slowest) and
Granite 4.0 H 1B (0.9 GB, weak). The default, while no model is saved, depends on the device's RAM: Gemma 4 E2B from 5.5 GB
(6 GB phones), Granite 3.3 2B below that or if the RAM is unknown. Another model is downloaded only after you choose and save it. After an update from an earlier version, Pal asks whether to delete the
model it used before.

## Personalities

One personality is chosen in the settings for both languages. The built-in character is always first in the list, so
you can always go back to it. **Template** writes it as a text file to edit, one per language; **Load file** adds your
own to the language currently active. Files live in `personas/<de|en>/<name>.txt` in the model folder, with the same
name in both languages. If the active language has no such file or it can't be read, KITT takes over.

Only `[system]` is required. Without `[call words]`, the words of the file name call the character. Without
`[joke words]` or `[silence]`, the language's defaults apply. Other sections you leave out stay empty. Each call word
must be a single word of letters or digits:

```text
[system]
You are Rosa, a calm gardener. Talk to {name} in one or two short sentences.

[examples]
I'm tired. | Then sit down for a moment, the tomatoes can wait.

[call words]
rosa
```

The template explains the other sections: `[jokes]`, `[joke intros]`, `[joke words]`, `[silence]` and `[replies]`.

## Fish Audio (optional)

Pal can speak through [Fish Audio](https://fish.audio) with your own account. It is off by default: choose "Fish
Audio (online)" under Voice in the settings, then enter your API key, a voice ID and a model. You can browse voices in Fish's
[voice library](https://fish.audio/app/voice-library/). Pal ships no voice ID. Each sentence Pal says is
then sent to Fish, under Fish's terms and prices, and you are responsible for having the right to use the voice you
choose. The default model is `s2.1-pro-free`; check Fish's current prices, since an unknown model is billed as a paid
one. If Fish fails on a sentence, Pocket TTS says it instead.

> **Only use voices you have the right to use.** Fish's library holds voices uploaded by third parties, and some may
> imitate real people, actors, dubbing artists or characters from film, TV, games and radio plays without consent. That a voice is available there does not
> mean you may use it. Fish Audio's terms do not allow cloning voices from its library, so do not use them as source
> material for `generate_voice`. Use `generate_voice` only with your own voice or with the speaker's explicit consent.

## Voices of one's own

Besides the built-in voices (e.g. `juergen`), Pal loads voices of one's own from

```
<models folder>/pocket/voices/<de|en>/<name>.safetensors
```

The settings offer one voice for both languages. A voice of one's own needs a file of the same name per language;
in a language without one, Pal uses the default voice. **Load voice** adds the file to the language currently active.

They are never downloaded. To add one, press **Load voice** in the settings (key S or "…") and pick a `.safetensors`
file; Pal asks for your confirmation the first time and refuses files that are not a Pocket TTS voice. Alternatively,
`./build.sh install` copies them to the phone once Pal has started there (it makes the folder). Such a file is made from a 10–30 s recording with the separate tool in `generate_voice/` (Pocket TTS's
voice cloning model, see its README).

**Only clone your own voice or the voice of a person who has expressly agreed.** Never use someone else's voice
without their consent: not from films, series, radio plays, podcasts or other recordings, not a voice someone
else has already cloned, and not audio generated with a voice from Fish Audio's library, which would break both
Fish's and Kyutai's terms. Kyutai's terms for the cloning model require consent, and a person's voice is protected by
their personality rights. A consenting speaker does not make a sound-alike safe: imitating a recognizable person's
voice or a protected character can still infringe their rights. Don't pass on recordings or voices (no repository, APK or download; `models/` is git-ignored), and don't use a cloned voice so
that others take it for the real person. This is not legal advice; when in doubt, use only your own voice.

License: MIT OR Apache-2.0. Silero VAD: MIT. Smart Turn: BSD-2-Clause. Parakeet TDT: CC-BY-4.0 (see below). Gemma 4, Granite 3.3, SmolLM3 and Granite 4.0: Apache-2.0. Pocket TTS code: MIT (check the Kyutai model card for the weights). No GPL.

Any other GGUF model (e.g. Llama) can be loaded in the settings ("Load model (GGUF)"). Pal neither ships nor downloads
such models; the license of a model you load is between you and its provider.

Speech recognition uses [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) by NVIDIA, licensed
under [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/). Pal uses the int8 ONNX conversion by istupakov
([pinned revision](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/tree/8f23f0c03c8761650bdb5b40aaf3e40d2c15f1ce),
also CC-BY-4.0) without further changes. The model is not part of this repository or the APK; the app downloads it from
Hugging Face and checks its sha256.
