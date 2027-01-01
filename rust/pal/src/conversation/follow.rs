//! One input while a turn runs: passes the spoken sentences on, settles a held reply on the segment's end (speak
//! it) or the user going on (drop it), and ends the reply on words after a barge-in. Speech that doesn't
//! interrupt the reply is answered after it (`pending`).

use std::time::Instant;

use super::answer::{Words, speech_end};
use super::barge_in::only_listens;
use super::input::{Input, Spoken};
use super::transcript::Then;
use super::turn::{Cue, Turn};
use super::unfinished::{UNFINISHED_WAIT, waits_for_more};
use super::{AgentEvent, Conversation, Phase};
use crate::modules::audio_in::event::{Event, Segment};
use crate::transport::ReplyEnd;

impl Conversation {
    pub(super) fn follow(&mut self, mut t: Turn, input: Input) -> Phase {
        let now = self.now();
        if let Some((arrived, end)) = t.ending.take_if(|(at, _)| now.duration_since(*at) >= UNFINISHED_WAIT)
            && !self.release(&mut t, arrived, &end)
        {
            return self.drop_turn(t, ReplyEnd::Failed);
        }
        match input {
            Input::Tick => self.resume_if_quiet(),
            Input::Spoken(Spoken::Said { turn, sentence, text, at }) if turn == t.id => {
                t.first_sentence.get_or_insert(at);
                self.voice.push(sentence);
                self.voice_changed();
                self.send(AgentEvent::Said(text.clone()));
                t.spoken.push(text);
            }
            Input::Spoken(Spoken::FirstPiece { turn, at }) if turn == t.id => {
                t.first_piece.get_or_insert(at);
            }
            Input::Spoken(Spoken::Done { turn }) if turn == t.id => t.complete = true,
            Input::Spoken(Spoken::Failed { turn, error }) if turn == t.id => {
                eprintln!("llm_pal: {error}");
                self.trace("reply failed");
                self.send(AgentEvent::ReplyFailed(error));
                return self.drop_turn(t, ReplyEnd::Failed);
            }
            Input::Spoken(_)
            | Input::Transcribed { .. }
            | Input::Overheard { .. }
            | Input::Quiet { .. }
            | Input::Typed(_) => {}
            // The user goes on after an unfinished sentence: the held reply was too early.
            Input::Event(event @ Event::SpeechStart { .. }) if t.ending.is_some() => {
                let (_, end) = t.ending.take().expect("the guard checked it");
                self.carry = Some([self.carry.take().unwrap_or_default(), end.pcm].concat());
                self.trace("held reply dropped: the user goes on");
                self.drop_turn(t, ReplyEnd::Dropped);
                return self.listening(Input::Event(event));
            }
            Input::Event(Event::Resume) if t.held && t.ending.is_none() => {
                self.trace("held reply dropped: the user goes on");
                return self.drop_turn(t, ReplyEnd::Dropped);
            }
            Input::Event(Event::Segment(end)) if t.held && t.ending.is_none() => {
                if waits_for_more(&t.p.text(), end.turn_complete, self.cfg.language) {
                    self.trace("the sentence sounds unfinished, waiting");
                    t.ending = Some((now, end));
                } else if !self.release(&mut t, now, &end) {
                    return self.drop_turn(t, ReplyEnd::Failed);
                }
            }
            Input::Event(_) if t.held => {}
            // Demo mode: nobody interrupts a running reply, and what is said meanwhile isn't answered later.
            Input::Event(event) if self.cfg.demo => {
                if matches!(event, Event::Segment(_)) {
                    self.ignored("ignored: speech over a reply in demo mode");
                }
            }
            Input::Event(Event::BargeIn { .. }) if self.cfg.barge_in => self.pause_for_barge_in(),
            // Speech after a barge-in ends the reply; whether its paused voice goes on depends on the words.
            Input::Event(event @ (Event::Pause(_) | Event::Segment(_))) if self.barge.is_some() => {
                if !self.begun(&t) {
                    return self.go_on(t, event);
                }
                return self.barged(t, event);
            }
            // As in `cue`: without barge-in, speech over Pal's voice may be that voice, so it isn't merged.
            Input::Event(Event::Segment(seg)) if seg.during_output && !self.cfg.barge_in => {
                self.ignored("ignored: speech over Pal's voice without barge-in");
            }
            Input::Event(Event::Segment(seg)) => {
                self.trace("speech kept until the reply is done");
                self.pending = Some(match self.pending.take() {
                    Some(before) => Segment { pcm: [before.pcm, seg.pcm].concat(), ..seg },
                    None => seg,
                });
            }
            Input::Event(Event::SpeechStart { .. }) => {
                self.speech_started();
                // Before the reply is heard, it waits for what the user goes on to say (`go_on`).
                if !self.begun(&t) || self.starts_barge_in() {
                    self.pause_for_barge_in();
                }
            }
            Input::Event(_) => {}
        }
        // Until it is heard, what the user adds still belongs to its question (`go_on`).
        if t.complete && (self.begun(&t) || !self.speaking()) { self.done(t) } else { Phase::Replying(t) }
    }

    /// The user went on before the reply was heard. Words make one turn of both: the reply is dropped and the speech
    /// it answered goes before the new one, transcribed as a whole. No words: after a segment, the reply plays.
    fn go_on(&mut self, t: Turn, event: Event) -> Phase {
        self.transcribe(Then::GoOn { t, event })
    }

    pub(super) fn went_on(&mut self, t: Turn, event: Event, text: &str) -> Phase {
        let listens = matches!(&event, Event::Pause(seg) | Event::Segment(seg)
            if only_listens(text, seg, self.cfg.language));
        if text.is_empty() || listens {
            if matches!(event, Event::Segment(_)) {
                self.resume_barged("voice goes on: no words");
            }
            return Phase::Replying(t);
        }
        self.trace("unheard reply dropped: the user added words");
        self.reply_ended(ReplyEnd::Dropped);
        self.interrupt(&t.id);
        self.barge = None;
        self.tags = t.tags_before;
        self.carry = Some([self.carry.take().unwrap_or_default(), t.p.pcm].concat());
        self.listening(Input::Event(event))
    }

    /// Speech after a barge-in while the reply is heard. Words end the reply, which may still be generating, and are
    /// answered; no words, or room talk in party mode, let it go on.
    fn barged(&mut self, t: Turn, event: Event) -> Phase {
        let t0 = self.now();
        let Some(Cue::Speech(seg, early)) = self.cue(Input::Event(event)) else { return Phase::Replying(t) };
        self.transcribe(Then::Barged { t, seg, early, t0 })
    }

    pub(super) fn barged_with(&mut self, t: Turn, seg: Segment, early: bool, t0: Instant, words: Words) -> Phase {
        if !words.for_pal {
            self.answer(seg, early, words, t0);
            return Phase::Replying(t);
        }
        self.transport.cancel(&t.id);
        self.done(t);
        self.understood(seg, early, words, t0)
    }

    /// The speech of a held reply ended at `end`, which arrived at `arrived`: the reply may play. `false` if the
    /// routes didn't take the release.
    fn release(&mut self, t: &mut Turn, arrived: Instant, end: &Segment) -> bool {
        self.carry = None;
        self.send(AgentEvent::Heard(t.p.line.clone()));
        t.p.ended = Some(speech_end(arrived, end));
        t.held = false;
        self.trace("held reply released");
        match self.transport.release(&t.id) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("llm_pal: {e}");
                false
            }
        }
    }
}
