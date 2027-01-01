use std::time::Instant;

use super::*;
use crate::transport::Wire;

fn after(facts: impl IntoIterator<Item = (u64, Happened)>) -> String {
    let mut statistics = Statistics::default();
    for (number, what) in facts {
        let fact = Fact { run: 1, number, what };
        let fact = Fact::from_message(&fact.to_message()).unwrap();
        statistics.handle(fact, &Context::new(Instant::now(), &|out| match out {})).unwrap();
    }
    statistics.to_string()
}

#[test]
fn each_reply_counts_once_and_an_interruption_beside_it() {
    use Happened::*;
    let ends = [ReplyEnd::Complete, ReplyEnd::Stopped, ReplyEnd::Dropped, ReplyEnd::Failed];
    let mut facts = vec![SpeechStarted, TranscriptReady { transcript: 1 }, Ignored];
    for (turn, how) in (1..).zip(ends) {
        facts.extend([ReplyStarted { turn }, ReplyEnded { turn, how }]);
    }
    facts.extend([Interrupted { turn: 1 }, VoiceFailed { turn: 1 }]);
    assert_eq!(
        after((1..).zip(facts)),
        "4 replies: 1 complete, 1 stopped, 1 dropped, 1 failed; 1 interruptions, 1 sentences without voice, 1 times speech ignored"
    );
}

#[test]
fn a_gap_in_the_numbers_marks_the_counts_as_incomplete() {
    let started = |turn| Happened::ReplyStarted { turn };
    assert!(after([(1, started(1)), (2, started(2))]).starts_with("2 replies"));
    assert!(after([(3, started(1)), (4, started(2)), (6, started(4))]).ends_with("; incomplete, 3 facts missed"));
}
