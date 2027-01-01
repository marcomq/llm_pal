//! What happened in the conversation, for whoever listens in: never what was said. Each observer has a queue of its
//! own, `pal.events.<name>`. The conversation doesn't wait for it: if it is full, the fact is lost to that observer,
//! which sees it from the gap in the numbers.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use mq_bridge::endpoints::memory::MemoryChannel;
use mq_bridge::get_or_create_channel;
use mq_bridge::models::MemoryConfig;

use super::{CAPACITY, Wire};

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Fact {
    /// Counts the runs of this process.
    pub run: u64,
    /// Counted from 1 in each run, without a gap at the source.
    pub number: u64,
    pub what: Happened,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Happened {
    /// The microphone hears speech; it has no turn yet, and may never get one.
    SpeechStarted,
    /// Speech was transcribed, maybe to nothing. Speech with pauses is transcribed several times.
    TranscriptReady { transcript: u64 },
    /// Speech was left out, such as over Pal's voice without barge-in.
    Ignored,
    /// A reply was asked for, maybe held until the user has finished.
    ReplyStarted { turn: u64 },
    /// It is over, once for each `ReplyStarted` unless the run ends first. Its voice may still play.
    ReplyEnded { turn: u64, how: ReplyEnd },
    /// Pal's voice was cut off after it had begun with the reply. Can follow `ReplyEnded` of the same turn.
    Interrupted { turn: u64 },
    /// The voice failed on one sentence. Says nothing about how the reply ends.
    VoiceFailed { turn: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReplyEnd {
    /// All of its sentences went to the voice.
    Complete,
    /// The user interrupted it before that.
    Stopped,
    /// Nobody heard it: the user went on speaking.
    Dropped,
    Failed,
}

impl Wire for Fact {
    const TOPIC: &'static str = "pal.events";
}

/// The topic of one observer.
pub(crate) fn events_of(observer: &str) -> String {
    format!("pal.events.{observer}")
}

/// The observers' queues, emptied of what the last run left there.
pub(crate) struct Observers {
    run: u64,
    queues: Vec<Queue>,
    told: Cell<u64>,
}

struct Queue {
    observer: &'static str,
    channel: MemoryChannel,
    lost: Cell<u64>,
}

impl Observers {
    pub(crate) fn new(names: impl IntoIterator<Item = &'static str>) -> Self {
        static RUNS: AtomicU64 = AtomicU64::new(1);
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        let queue = |observer| {
            let channel = get_or_create_channel(&MemoryConfig::new(events_of(observer), Some(CAPACITY)));
            channel.drain_messages();
            Queue { observer, channel, lost: Cell::new(0) }
        };
        Self { run, queues: names.into_iter().map(queue).collect(), told: Cell::new(0) }
    }

    pub(super) fn tell(&self, what: Happened) {
        self.told.set(self.told.get() + 1);
        let fact = Fact { run: self.run, number: self.told.get(), what };
        for queue in &self.queues {
            // A publisher would wait for room in the queue.
            if queue.channel.sender.try_send(vec![fact.to_message()]).is_err() {
                queue.lost.set(queue.lost.get() + 1);
            }
        }
    }
}

impl Drop for Observers {
    fn drop(&mut self) {
        for Queue { observer, lost, .. } in self.queues.iter().filter(|q| q.lost.get() > 0) {
            eprintln!("llm_pal: observer '{observer}' couldn't keep up: {} facts lost", lost.get());
        }
    }
}
