use std::cell::RefCell;
use std::time::Instant;

use super::*;

fn out_of(text: &str) -> Vec<Out> {
    let out = RefCell::new(Vec::new());
    let send = |o| {
        out.borrow_mut().push(o);
        Ok(())
    };
    NormalizeSpaces.handle(In::Line { text: text.into() }, &Context::new(Instant::now(), &send)).unwrap();
    out.into_inner()
}

#[test]
fn a_line_keeps_its_words_and_loses_spare_spaces() {
    for (line, normal) in [("  guten   Tag ", "guten Tag"), ("Hallo.", "Hallo."), (" \t ", "")] {
        assert_eq!(out_of(line), [Out::Line { text: normal.into() }], "{line:?}");
    }
}
