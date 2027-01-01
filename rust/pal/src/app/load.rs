//! Loads the parts the profile asks for, and nothing else.

use std::time::Instant;

use tokio::runtime::Handle;

use super::wiring::{self, Parts};
use super::{AgentConfig, AudioIn, AudioOut, Llm, Observer, Pipeline, Profile, Shared, Stt, Tts, Typed};
use crate::audio_device::Playback;
use crate::downloader;
use crate::modules;
use crate::modules::audio_in::{self, Microphone, Nothing};
use crate::modules::audio_out::{self, Capture, Speaker};
use crate::modules::llm::{self, Brain, Model, Server};
use crate::modules::memory::History;
use crate::modules::normalize_spaces::NormalizeSpaces;
use crate::modules::party::Party;
use crate::modules::persona::Persona;
use crate::modules::pipeline::{self, Plain, Standard};
use crate::modules::statistics::Statistics;
use crate::modules::stt::{self, Parakeet};
use crate::modules::tts::{self, Speech, Voice};
use crate::{Error, Result};

/// Downloads what is missing, then loads speech recognition, voice and LLM side by side; the first transcription
/// is slow, so it runs here too, and the local LLM reads the persona's context. Returns when all are ready.
pub(super) fn load(cfg: &AgentConfig, shared: &Shared, persona: Persona, rt: &Handle) -> Result<(Parts, Instant)> {
    cfg.profile.check()?;
    let Profile { typed, audio_in, stt, pipeline, llm, tts, audio_out, observers } = &cfg.profile;
    let hears = matches!(audio_in, AudioIn::Microphone);
    let plays = matches!(audio_out, AudioOut::Speaker);
    let transcribes = matches!(stt, Stt::Parakeet);
    let speaks = matches!(tts, Tts::Pocket);
    let remote = cfg.remote.clone().filter(|_| matches!(llm, Llm::Model));
    let local = matches!(llm, Llm::Model) && (remote.is_none() || cfg.fallback);

    let dir = &cfg.model_dir;
    let pocket_files = downloader::pocket_files(cfg.language, &cfg.voice);
    let voice_file = dir.join(pocket_files.last().expect("pocket_files ends with the voice"));
    let files = [
        if hears { vec!["silero_vad.onnx".to_string()] } else { vec![] },
        if hears && cfg.smart_turn { vec!["smart-turn-v3.2-cpu.onnx".into()] } else { vec![] },
        if transcribes { downloader::stt_files(&cfg.stt_model) } else { vec![] },
        if speaks { pocket_files.clone() } else { vec![] },
        if local { vec![cfg.llm_model.clone()] } else { vec![] },
    ];
    downloader::ensure(dir, &files.concat(), &shared.conversation.quit, &shared.download)?;
    if speaks {
        tts::use_local_files(dir);
    }

    let t0 = Instant::now();
    let took = move |what: &str| eprintln!("llm_pal: {what} after {} ms", t0.elapsed().as_millis());
    let send = wiring::from_tts(rt)?;
    let parakeet = transcribes.then(|| {
        let (rt, model) = (rt.clone(), dir.join(&cfg.stt_model));
        std::thread::spawn(move || {
            let parakeet = Parakeet::start(&rt, &model)?;
            took("speech recognition ready");
            Ok(parakeet)
        })
    });
    let voice = std::thread::spawn({
        let (voice, language, fish) = (voice_file.to_string_lossy().into_owned(), cfg.language, cfg.fish.clone());
        move || {
            let voice = if speaks { Voice::pocket(&voice, language, fish, send)? } else { Voice::text(send) };
            let playback = plays.then(|| Playback::start(hears)).transpose()?;
            took("voice ready");
            Ok((voice, playback))
        }
    });
    // With a server, the local model is only the fallback: it isn't warmed.
    let warm = remote.is_none().then(|| persona.context(&Vec::new()));
    let (path, fixed) = (dir.join(&cfg.llm_model), persona.fixed_messages());
    let loading = local.then(|| {
        std::thread::spawn(move || {
            let (model, thread) = Model::start(&path, fixed)?;
            took("llm loaded");
            if let Some(context) = warm {
                model.prefill(context, None, &|| false).map_err(|e| Error::Llm(e.to_string()))?;
            }
            Ok((model, thread))
        })
    });
    // All loaders finish before any error returns, so none outlives the runtime or overlaps a restart.
    let parakeet = parakeet.map(|p| joined(p, Error::Stt)).transpose();
    let voice = joined(voice, Error::Tts);
    let loaded = loading.map(|m| joined(m, Error::Llm)).transpose();
    let (parakeet, (voice, playback), loaded) = (parakeet?, voice?, loaded?);
    let stt: stt::Stt = match (stt, parakeet) {
        (_, Some(parakeet)) => Box::new(parakeet),
        (Stt::Scripted(answers), None) => Box::new(stt::Scripted::new(answers.clone())),
        (Stt::Parakeet | Stt::None, None) => Box::new(stt::Scripted::default()),
    };
    let (model, model_thread) = loaded.unzip();
    let llm: llm::Llm = match llm {
        Llm::Model => {
            let server = remote.map(|config| rt.block_on(Server::start(config))).transpose()?;
            Box::new(Brain::new(model, server))
        }
        Llm::Scripted(replies) => Box::new(llm::Scripted::new(replies.clone())),
    };

    if let Some(playback) = &playback {
        let _ = shared.output.set(playback.state.clone());
    }
    let audio_in: audio_in::AudioIn = match (audio_in, &playback) {
        // Speech recognition is loaded, so VAD and Smart Turn share its ONNX Runtime.
        (AudioIn::Microphone, Some(Playback { state: device, .. })) => {
            let echo = cfg.barge_in.then(|| device.take_echo_reference()).flatten();
            let capture = device.take_capture().ok_or_else(|| Error::Audio("no microphone".into()))?;
            let config = audio_in::Config {
                vad_model: dir.join("silero_vad.onnx"),
                turn_model: cfg.smart_turn.then(|| dir.join("smart-turn-v3.2-cpu.onnx")),
                drop_echo: !cfg.barge_in,
            };
            Box::new(Microphone::new(&config, capture, echo)?)
        }
        _ => Box::new(Nothing::default()),
    };
    let audio_out: audio_out::AudioOut = match playback {
        Some(playback) => Box::new(Speaker::new(playback)),
        None => Box::new(Capture::default()),
    };
    let tts = Box::new(Speech::new(voice.clone(), cfg.language));
    let normalize_spaces = matches!(typed, Typed::NormalizeSpaces).then_some(NormalizeSpaces);
    let party =
        cfg.party.then(|| Party::new([persona.call_words(), persona.joke_words()].concat(), persona.silence_prompt()));
    let pipeline: pipeline::Pipeline = match pipeline {
        Pipeline::Standard => Box::new(Standard),
        Pipeline::Plain => Box::new(Plain),
    };
    let memory = Box::new(History::default());
    let observers = observers.iter().map(|observer| match observer {
        Observer::Statistics => ("statistics", Box::new(Statistics::default()) as modules::Observer),
    });
    let parts = Parts {
        normalize_spaces,
        audio_in,
        stt,
        party,
        pipeline,
        memory,
        persona,
        llm,
        model: model_thread,
        tts,
        voice,
        audio_out,
        observers: observers.collect(),
    };
    Ok((parts, t0))
}

fn joined<T>(loader: std::thread::JoinHandle<Result<T>>, error: fn(String) -> Error) -> Result<T> {
    loader.join().unwrap_or_else(|_| Err(error("loading panicked".into())))
}
