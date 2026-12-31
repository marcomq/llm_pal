//! Connects a module to mq-bridge: decodes its inputs, passes ticks on and hands its outputs to the wiring.

use std::time::Instant;

use mq_bridge::blocking_handler::{BlockingHandler, HandlerContext};
use mq_bridge::{CanonicalMessage, Handled};

use crate::Result;
use crate::modules::{Context, Module};
use crate::transport::messages::{TICK, meta};
use crate::transport::{Wire, failed, trace_received};

/// The handler of the module's topic. `send` is its row in the wiring: which part gets which output.
pub(crate) fn handler<M: Module<In: Wire>>(
    name: &'static str,
    mut module: M,
    send: impl Fn(M::Out) -> Result<()> + Send + 'static,
) -> impl BlockingHandler {
    move |msg: CanonicalMessage, ctx: &HandlerContext| {
        let cancelled = || ctx.is_cancelled();
        let cx = Context::new(Instant::now(), &send).with_cancelled(&cancelled);
        if meta(&msg, TICK.0) == TICK.1 {
            module.tick(&cx).map_err(failed)?;
            return Ok(Handled::Ack);
        }
        trace_received(name, &msg);
        module.handle(M::In::from_message(&msg).map_err(failed)?, &cx).map_err(failed)?;
        Ok(Handled::Ack)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use mq_bridge::blocking_handler::ThreadedHandler;
    use mq_bridge::traits::Handler;

    use super::super::wiring::{failure_ends_audio, from_audio_out};
    use super::*;
    use crate::audio_device::Playback;
    use crate::modules::audio_out::{In, Play, Speaker};
    use crate::transport::messages::KIND;
    use crate::transport::{Report, Spoken};

    /// The path of a sentence through the deployed handler; the test is the device and the ticker.
    #[test]
    fn a_module_gets_inputs_and_ticks_and_its_reports_reach_the_conversation() {
        let reports = Arc::new(Mutex::new(Vec::new()));
        let log = reports.clone();
        let report: Report = Arc::new(move |s| log.lock().unwrap().push(s));
        let (playback, mut device) = Playback::without_device(24_000);
        let heard = report.clone();
        let module = handler("test", Speaker::new(playback), move |out| {
            from_audio_out(out, &heard);
            Ok(())
        });
        let handler = ThreadedHandler::new(failure_ends_audio(module, report));
        let rt = tokio::runtime::Runtime::new().unwrap();
        let send = |msg| assert!(matches!(rt.block_on(handler.handle(msg)), Ok(Handled::Ack)));

        let play = In::Play(Play { turn: 1, sentence: 7, pcm: vec![0.5; 480], rate: 24_000, end: true });
        send(play.to_message());
        assert!(reports.lock().unwrap().is_empty(), "queued is not heard");
        device(&mut [0.0; 960]);
        send(CanonicalMessage::from("").with_metadata_kv(TICK.0, TICK.1));
        let turn = |t: &str| t == "turn-1";
        assert!(matches!(&std::mem::take(&mut *reports.lock().unwrap())[..],
            [Spoken::Audible { turn: a, sentence: 7, at: Some(_) }, Spoken::Ended { turn: b, sentence: 7 }] if turn(a) && turn(b)));

        send(play.to_message().with_metadata_kv(KIND, "plya"));
        assert!(matches!(&reports.lock().unwrap()[..], [Spoken::AudioLost { .. }]));
    }
}
