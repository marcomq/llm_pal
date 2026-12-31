//! The input as a message.

use mq_bridge::CanonicalMessage;

use super::In;
use crate::Result;
use crate::transport::messages::{KIND, meta, pcm_message, pcm_of, unreadable};
use crate::transport::{CORRELATION_ID, STT, Wire};

impl Wire for In {
    fn to_message(&self) -> CanonicalMessage {
        let Self::Transcribe { id, pcm } = self;
        pcm_message(pcm).with_metadata_kv(KIND, "transcribe").with_metadata_kv(CORRELATION_ID, id.to_string())
    }

    fn from_message(msg: &CanonicalMessage) -> Result<Self> {
        match (meta(msg, KIND), meta(msg, CORRELATION_ID).parse()) {
            ("transcribe", Ok(id)) => Ok(Self::Transcribe { id, pcm: pcm_of(msg) }),
            _ => Err(unreadable(STT, msg)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_survives_the_wire_and_unknown_ones_are_errors() {
        let input = In::Transcribe { id: 3, pcm: vec![0.25, -1.0] };
        assert_eq!(In::from_message(&input.to_message()).unwrap(), input);
        assert!(In::from_message(&input.to_message().with_metadata_kv(KIND, "transcrib")).is_err());
        assert!(In::from_message(&input.to_message().with_metadata_kv(CORRELATION_ID, "")).is_err());
    }
}
