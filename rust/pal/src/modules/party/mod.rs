//! Party mode: Pal hears the whole room and speaks only when he is meant, or once the talk stops. The conversation calls
//! it directly, as it never waits: with each transcript, with what it does itself, and on each tick.

mod rules;

pub use rules::Party;
