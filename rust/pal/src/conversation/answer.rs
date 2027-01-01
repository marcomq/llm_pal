//! What Pal answers to what it heard: `answer` asks for the reply and starts the turn, unless the words weren't for Pal;
//! `silence` does the same for the room's talk in party mode.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::barge_in::only_listens;
use super::{AgentEvent, Conversation, Phase};
use crate::modules::audio_in::event::Segment;
use crate::think::prosody_tags;

impl Conversation {
    /// The words of the speech; `None` if nothing was understood, or if the user only listens to Pal's voice. After a
    /// question of his (`answers`), a "yes" is an answer.
    pub(super) fn words(
        &mut self,
        seg: &Segment,
        early: bool,
        text: String,
        for_pal: bool,
        answers: bool,
    ) -> Option<Words> {
        // `seg.pcm` already starts with the carry; a final segment uses it up, whatever its transcript.
        if !early {
            self.carry = None;
        }
        let at = self.now();
        if let Some(dir) = &self.record_dir
            && let Err(e) = record(dir, &seg.pcm, &text)
        {
            eprintln!("llm_pal: recording to {}: {e}", dir.display());
        }
        let listens = for_pal && !answers && self.speaking() && only_listens(&text, seg, self.cfg.language);
        if text.is_empty() || listens {
            if !early {
                self.trace(if listens { "the user only listens" } else { "nothing understood" });
                self.resume_barged("voice goes on: no words");
            }
            return None;
        }
        Some(Words { text, for_pal, at })
    }

    /// Asks for the reply to the words, unless there is nothing to answer.
    pub(super) fn answer(&mut self, seg: Segment, early: bool, words: Words, t0: Instant) -> Phase {
        let Words { text, for_pal, at: text_at } = words;
        let tags_before = self.tags.clone();
        let tags = prosody_tags::format(&self.tags.tag(&seg.features), self.cfg.language);
        let line = prosody_tags::user_line(&text, &tags);
        if !for_pal {
            if early {
                self.tags = tags_before;
            } else {
                let now = self.now();
                if let Some(party) = &mut self.party {
                    party.overhear(text, now);
                }
                self.send(AgentEvent::Heard(line));
                self.trace("not answered: room talk");
                self.resume_barged("voice goes on: room talk");
            }
            return Phase::Listening;
        }
        if self.barge.take().is_some() {
            self.interrupt_last_reply();
        }
        if !early {
            self.send(AgentEvent::Heard(line.clone()));
        }
        let ended = (!early).then(|| speech_end(t0, &seg));
        self.start(Prepared { said: vec![text], line, early, ended, text_at, pcm: seg.pcm }, t0, tags_before)
    }

    /// A typed line is meant for Pal, also in party mode: it ends whatever runs and is answered without tags.
    pub(super) fn typed(&mut self, phase: Phase, text: String) -> Phase {
        let text = text.trim().to_string();
        if text.is_empty() {
            return phase;
        }
        let mut replying = false;
        match phase {
            Phase::Replying(t) if t.held => drop(self.drop_turn(t)),
            // Kept as said so far; `interrupt_last_reply` cuts it to what was heard.
            Phase::Replying(t) => {
                self.transport.cancel(&t.id);
                self.done(t);
                replying = true;
            }
            _ => {}
        }
        self.carry = None;
        if self.barge.take().is_some() || self.speaking() || self.greeting || replying {
            self.interrupt_last_reply();
        }
        let t0 = self.now();
        if let Some(t) = self.timing.take() {
            t.finish(None, &|e| self.send(e));
        }
        self.send(AgentEvent::Heard(text.clone()));
        let tags_before = self.tags.clone();
        let p = Prepared {
            line: text.clone(),
            said: vec![text],
            early: false,
            ended: Some(t0),
            text_at: t0,
            pcm: Vec::new(),
        };
        self.start(p, t0, tags_before)
    }

    /// Party mode: the room went quiet after talk Pal didn't answer.
    pub(super) fn silence(&mut self, talk: Vec<String>, prompt: String, t0: Instant) -> Prepared {
        eprintln!("llm_pal: the room went quiet");
        Prepared { said: talk, line: prompt, early: false, ended: Some(t0), text_at: t0, pcm: Vec::new() }
    }
}

/// What was understood, and when.
pub(super) struct Words {
    pub(super) text: String,
    /// False in party mode for the room's talk.
    pub(super) for_pal: bool,
    pub(super) at: Instant,
}

/// A turn ready to start: what was heard.
pub(super) struct Prepared {
    /// The user's words, or the lines of the room's talk.
    pub(super) said: Vec<String>,
    /// The same as the model and the history see it.
    pub(super) line: String,
    pub(super) early: bool,
    pub(super) ended: Option<Instant>,
    pub(super) text_at: Instant,
    /// The speech answered, with the carry before it.
    pub(super) pcm: Vec<f32>,
}

impl Prepared {
    pub(super) fn text(&self) -> String {
        self.said.join(" ")
    }
}

/// When the user stopped speaking, for a segment that arrived at `at`.
pub(super) fn speech_end(at: Instant, seg: &Segment) -> Instant {
    at.checked_sub(Duration::from_millis(seg.silence_ms)).unwrap_or(at)
}

/// `PAL_RECORD_DIR`: each segment as 16 kHz WAV plus the recognised text, as STT test data.
fn record(dir: &Path, pcm: &[f32], text: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let name = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().to_string();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::create(dir.join(format!("{name}.wav")), spec)?;
    for s in pcm {
        wav.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16)?;
    }
    wav.finalize()?;
    std::fs::write(dir.join(format!("{name}.stt.txt")), text)?;
    Ok(())
}
