//! The microphone's samples on their way from the audio callback to the worker thread. The stream itself is one
//! with the output (`speak::playback` opens both with `cpal_duplex`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use cpal_duplex::Stats;

/// About 2 s at 48 kHz; the rate isn't known yet when the ring is made.
const RING: usize = 96_000;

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

    /// Drops what was recorded so far.
    pub fn clear(&mut self) {
        let stale = self.samples.slots();
        if let Ok(chunk) = self.samples.read_chunk(stale) {
            chunk.commit_all();
        }
    }
}

/// The ring for a `Capture`, and the callback's end that fills it.
pub fn ring() -> (impl FnMut(&[f32]) + Send + 'static, rtrb::Consumer<f32>) {
    let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(RING);
    // A full ring means the worker fell behind or hasn't started; the sample is dropped.
    let tap = move |frame: &[f32]| {
        let _ = tx.push(frame[0]);
    };
    (tap, rx)
}
