//! The input as a message.

use super::In;
use crate::transport::{TYPED, Wire};

impl Wire for In {
    const TOPIC: &'static str = TYPED;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_survives_the_wire() {
        let input = In::Line { text: "  guten   Tag ".into() };
        assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
    }
}
