//! Speech output through `cpal_duplex`: a lock-free ring feeds the callback, which also measures the output level.
//! The microphone opens with it; its samples go to `hear` (`Capture`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use cpal_duplex::{BUILTIN, Duplex, Options};

use crate::Error;
use crate::hear::capture::{self, Capture};
use crate::hear::echo::EchoReference;

const RING_SECONDS: u32 = 30;
/// Audio queued before output (re)starts, so a TTS barely faster than real time doesn't run dry and click.
const PREROLL_MS: u32 = 200;
/// If the queue still runs dry, its last samples fade out and the next ones fade in, instead of a click.
const FADE_MS: u32 = 5;
/// `Duplex` always plays stereo.
const CHANNELS: usize = 2;

/// State shared between the callback, the feeding thread and readers such as the UI.
#[derive(Default)]
pub struct PlaybackState {
    level: AtomicU32,
    queued: AtomicUsize,
    flush: AtomicBool,
    generation: AtomicU64,
    /// Nothing more follows for now: play what is queued even if it is shorter than the pre-roll.
    draining: AtomicBool,
    /// Holds the queue and plays silence until `resume`.
    paused: AtomicBool,
    /// Samples ever queued, and ever taken from the queue (played or dropped): positions in one stream.
    written: AtomicU64,
    taken: AtomicU64,
    /// When sound last started after silence, in ns since `epoch()`; 0 once taken.
    started_ns: AtomicU64,
    echo_reference: Mutex<Option<EchoReference>>,
    capture: Mutex<Option<Capture>>,
}

impl PlaybackState {
    /// RMS of the block played last, 0..1.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn busy(&self) -> bool {
        self.queued.load(Ordering::Relaxed) > 0
    }

    /// What the device plays, for the echo canceller; there is one, so only the first call gets it.
    pub fn take_echo_reference(&self) -> Option<EchoReference> {
        lock(&self.echo_reference).take()
    }

    /// The microphone, if it was opened; only the first call gets it.
    pub fn take_capture(&self) -> Option<Capture> {
        lock(&self.capture).take()
    }

    /// Drops everything queued; a running `play` returns early.
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.flush.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    pub fn written(&self) -> u64 {
        self.written.load(Ordering::SeqCst)
    }

    /// Samples taken from the queue so far; a sample queued at position `p` was played (or dropped) once this is
    /// above `p`.
    pub fn taken(&self) -> u64 {
        self.taken.load(Ordering::SeqCst)
    }

    /// When sound started after silence, the first time since the previous call.
    pub fn take_start(&self) -> Option<Instant> {
        let ns = self.started_ns.swap(0, Ordering::SeqCst);
        (ns > 0).then(|| epoch() + Duration::from_nanos(ns))
    }
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Owns the streams; keep it on the thread that created it.
pub struct Playback {
    _duplex: Duplex,
    tx: rtrb::Producer<f32>,
    pub sample_rate: u32,
    pub state: Arc<PlaybackState>,
}

impl Playback {
    /// Opens the output and, with `mic`, the microphone, which `PlaybackState::take_capture` then hands out.
    pub fn start(mic: bool) -> Result<Self, Error> {
        let options = Options {
            // Speech needs no short buffer, and beside the LLM a short one runs dry sooner: the platform chooses.
            buffer_frames: None,
            mic: mic.then(|| BUILTIN.into()),
            ..Options::default()
        };
        let state = Arc::new(PlaybackState::default());
        let (tap, samples) = capture::ring();
        let mut queue = None;
        let render = |sample_rate: u32| {
            let (tx, rx) = rtrb::RingBuffer::<f32>::new((sample_rate * RING_SECONDS) as usize);
            let (played, reference) = rtrb::RingBuffer::<f32>::new(sample_rate as usize);
            queue = Some(tx);
            *lock(&state.echo_reference) = Some(EchoReference { played: reference, sample_rate });
            render(state.clone(), rx, played, sample_rate)
        };
        epoch();
        let duplex = Duplex::start(&options, render, tap).map_err(|e| Error::Audio(e.to_string()))?;
        let sample_rate = duplex.sample_rate;
        if let Some(mic) = &duplex.mic {
            let (device_name, stats) = (mic.name.clone(), duplex.stats.clone());
            *lock(&state.capture) = Some(Capture { samples, sample_rate, device_name, stats });
        }
        let tx = queue.ok_or_else(|| Error::Audio("the output did not start".into()))?;
        Ok(Self { _duplex: duplex, tx, sample_rate, state })
    }

    /// Queues mono samples recorded at `rate`, waiting while the ring is full.
    /// Returns false if `stop` was called meanwhile.
    pub fn play(&mut self, pcm: &[f32], rate: u32) -> bool {
        self.state.draining.store(false, Ordering::Relaxed);
        let generation = self.state.generation.load(Ordering::SeqCst);
        let samples = resample_linear(pcm, rate, self.sample_rate);
        let mut rest = &samples[..];
        while !rest.is_empty() {
            if self.state.generation.load(Ordering::SeqCst) != generation {
                return false;
            }
            let n = self.tx.slots().min(rest.len());
            if n == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if let Ok(mut chunk) = self.tx.write_chunk_uninit(n) {
                let (a, b) = chunk.as_mut_slices();
                for (slot, &s) in a.iter_mut().chain(b.iter_mut()).zip(rest) {
                    slot.write(s);
                }
                // SAFETY: all n slots were written above.
                unsafe { chunk.commit_all() };
            }
            self.state.queued.fetch_add(n, Ordering::Relaxed);
            self.state.written.fetch_add(n as u64, Ordering::SeqCst);
            rest = &rest[n..];
        }
        true
    }

    /// No more audio for now (end of a sentence): the rest plays without waiting for the pre-roll.
    pub fn drain(&self) {
        self.state.draining.store(true, Ordering::Relaxed);
    }
}

fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// The output callback: plays the queue `rx` as stereo and copies what it plays to `played`.
fn render(
    st: Arc<PlaybackState>,
    mut rx: rtrb::Consumer<f32>,
    mut played: rtrb::Producer<f32>,
    sample_rate: u32,
) -> impl FnMut(Option<&[f32]>, &mut [f32]) + Send + 'static {
    let preroll = (sample_rate * PREROLL_MS / 1000) as usize;
    let mut primed = false;
    let fade = (sample_rate * FADE_MS / 1000).max(1) as f32;
    let mut envelope = 0.0f32;
    move |_mic, out| {
        if st.flush.swap(false, Ordering::SeqCst) {
            let n = rx.slots();
            if let Ok(chunk) = rx.read_chunk(n) {
                chunk.commit_all();
                st.taken.fetch_add(n as u64, Ordering::SeqCst);
            }
        }
        let queued = rx.slots();
        let draining = st.draining.load(Ordering::Relaxed);
        let paused = st.paused.load(Ordering::Relaxed);
        let was_primed = primed;
        primed = !paused && queued > 0 && (primed || queued >= preroll || draining);
        if primed && !was_primed {
            let ns = (epoch().elapsed().as_nanos() as u64).max(1);
            let _ = st.started_ns.compare_exchange(0, ns, Ordering::SeqCst, Ordering::SeqCst);
        }
        let mut popped = 0u64;
        let mut sum = 0.0;
        for frame in out.chunks_mut(CHANNELS) {
            let mut s = 0.0;
            if primed {
                let left = if draining { f32::INFINITY } else { rx.slots() as f32 };
                envelope = (envelope + 1.0 / fade).min(left / fade).min(1.0);
                if let Ok(sample) = rx.pop() {
                    popped += 1;
                    s = sample * envelope;
                }
            } else {
                envelope = 0.0;
            }
            sum += s * s;
            frame.fill(s);
            // Full while no echo canceller reads it; it drops its stale start.
            let _ = played.push(s);
        }
        st.taken.fetch_add(popped, Ordering::SeqCst);
        let rms = (sum / (out.len() / CHANNELS).max(1) as f32).sqrt();
        st.level.store(rms.to_bits(), Ordering::Relaxed);
        st.queued.store(rx.slots(), Ordering::Relaxed);
    }
}

/// Good enough for speech; the TTS rate (24 kHz) rarely matches the device.
fn resample_linear(pcm: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || pcm.is_empty() {
        return pcm.to_vec();
    }
    let n = (pcm.len() as u64 * to as u64 / from as u64) as usize;
    let step = from as f64 / to as f64;
    (0..n)
        .map(|i| {
            let x = i as f64 * step;
            let j = x as usize;
            let frac = (x - j as f64) as f32;
            let a = pcm[j];
            let b = pcm.get(j + 1).copied().unwrap_or(a);
            a + (b - a) * frac
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_resampling_keeps_duration_and_shape() {
        let ramp: Vec<f32> = (0..22_050).map(|i| i as f32 / 22_050.0).collect();
        let out = resample_linear(&ramp, 22_050, 48_000);
        assert_eq!(out.len(), 48_000);
        assert!((out[24_000] - 0.5).abs() < 1e-3);
        assert_eq!(resample_linear(&ramp, 16_000, 16_000).len(), ramp.len());
    }
}
