//! The audio device: loudspeaker and microphone on one `cpal_duplex` stream, as echo cancellation needs both. The app
//! opens it once and gives `audio_out` the `Playback`, `audio_in` the `Capture` and the `EchoReference`. The callbacks
//! only fill and empty lock-free rings.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use cpal_duplex::{BUILTIN, Duplex, Options, Stats};

use crate::Error;

const RING_SECONDS: u32 = 30;
/// Audio queued before output (re)starts, so a TTS barely faster than real time doesn't run dry and click.
const PREROLL_MS: u32 = 200;
/// If the queue still runs dry, its last samples fade out and the next ones fade in, instead of a click.
const FADE_MS: u32 = 5;
/// `Duplex` always plays stereo.
const CHANNELS: usize = 2;

/// State shared between the callback, the speaker module and readers such as the UI.
#[derive(Default)]
pub struct PlaybackState {
    level: AtomicU32,
    queued: AtomicUsize,
    flush: AtomicBool,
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

    /// Drops everything queued.
    pub fn stop(&self) {
        self.flush.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
    }

    /// The device hasn't yet dropped the sound of the last `stop`; what is queued now would go with it.
    pub fn flushing(&self) -> bool {
        self.flush.load(Ordering::SeqCst)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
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

/// What the output device plays, mono at `sample_rate`.
pub struct EchoReference {
    pub played: rtrb::Consumer<f32>,
    pub sample_rate: u32,
}

/// About 2 s at 48 kHz; the rate isn't known yet when the ring is made.
const MIC_RING: usize = 96_000;

/// The open microphone, mono at `sample_rate`; it records as long as the `Playback` it came from lives.
pub struct Capture {
    pub samples: rtrb::Consumer<f32>,
    pub sample_rate: u32,
    pub device_name: String,
    pub stats: Arc<Stats>,
}

impl Capture {
    /// True once the streams can't go on: a device is gone or they must be rebuilt.
    pub fn failed(&self) -> bool {
        self.stats.failed.load(Ordering::Relaxed)
    }

    /// Appends what was recorded since the last call.
    pub fn read(&mut self, out: &mut Vec<f32>) {
        let new = self.samples.slots();
        if let Ok(chunk) = self.samples.read_chunk(new) {
            let (a, b) = chunk.as_slices();
            out.extend_from_slice(a);
            out.extend_from_slice(b);
            chunk.commit_all();
        }
    }

    /// Drops what was recorded so far.
    pub fn clear(&mut self) {
        let stale = self.samples.slots();
        if let Ok(chunk) = self.samples.read_chunk(stale) {
            chunk.commit_all();
        }
    }
}

/// The ring for a `Capture`, and the callback's end that fills it.
fn ring() -> (impl FnMut(&[f32]) + Send + 'static, rtrb::Consumer<f32>) {
    let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(MIC_RING);
    // A full ring means the worker fell behind or hasn't started; the sample is dropped.
    let tap = move |frame: &[f32]| {
        let _ = tx.push(frame[0]);
    };
    (tap, rx)
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Owns the streams: they stop when it is dropped.
pub struct Playback {
    /// `None` in tests, which call the callback themselves.
    _duplex: Option<Duplex>,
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
        let (tap, samples) = ring();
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
        Ok(Self { _duplex: Some(duplex), tx, sample_rate, state })
    }

    /// Queues as many of `samples`, at the device's rate, as there is room for, and returns how many.
    pub fn offer(&mut self, samples: &[f32]) -> usize {
        let n = self.tx.slots().min(samples.len());
        if n == 0 {
            return 0;
        }
        if let Ok(mut chunk) = self.tx.write_chunk_uninit(n) {
            let (a, b) = chunk.as_mut_slices();
            for (slot, &s) in a.iter_mut().chain(b.iter_mut()).zip(samples) {
                slot.write(s);
            }
            // SAFETY: all n slots were written above.
            unsafe { chunk.commit_all() };
        }
        self.state.queued.fetch_add(n, Ordering::Relaxed);
        self.state.written.fetch_add(n as u64, Ordering::SeqCst);
        n
    }

    /// `true`: nothing follows for now (end of a sentence), so the rest plays without waiting for the pre-roll.
    pub fn set_draining(&self, draining: bool) {
        self.state.draining.store(draining, Ordering::Relaxed);
    }
}

#[cfg(test)]
impl Playback {
    pub(crate) fn state(&self) -> Arc<PlaybackState> {
        self.state.clone()
    }

    /// Without a device: the test calls the output callback itself.
    pub(crate) fn without_device(sample_rate: u32) -> (Self, impl FnMut(&mut [f32])) {
        let state = Arc::new(PlaybackState::default());
        let (tx, rx) = rtrb::RingBuffer::<f32>::new((sample_rate * RING_SECONDS) as usize);
        let (played, _) = rtrb::RingBuffer::<f32>::new(1);
        let mut callback = render(state.clone(), rx, played, sample_rate);
        (Self { _duplex: None, tx, sample_rate, state }, move |out: &mut [f32]| callback(None, out))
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
        // The flag falls last: until then nothing new is queued, which would be dropped too.
        if st.flush.load(Ordering::SeqCst) {
            let n = rx.slots();
            if let Ok(chunk) = rx.read_chunk(n) {
                chunk.commit_all();
                st.taken.fetch_add(n as u64, Ordering::SeqCst);
            }
            st.flush.store(false, Ordering::SeqCst);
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
pub(crate) fn resample_linear(pcm: &[f32], from: u32, to: u32) -> Vec<f32> {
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
