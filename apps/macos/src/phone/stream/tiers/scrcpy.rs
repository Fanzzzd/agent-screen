//! Tier `scrcpy`: Android H.264 from a scrcpy session, decoded by VideoToolbox.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport};
use crate::phone::stream::slot::FrameSink;
use crate::phone::{enqueue_viewer_teardown, scrcpy};
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use std::time::{Duration, Instant};

const SCRCPY_RESET_AFTER: Duration = Duration::from_secs(3);
const SCRCPY_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrcpyWaitAction {
    Wait,
    SendReset,
    Timeout,
}

fn scrcpy_wait_action(elapsed: Duration, sent_reset: bool) -> ScrcpyWaitAction {
    if elapsed >= SCRCPY_FIRST_FRAME_DEADLINE {
        ScrcpyWaitAction::Timeout
    } else if !sent_reset && elapsed >= SCRCPY_RESET_AFTER {
        ScrcpyWaitAction::SendReset
    } else {
        ScrcpyWaitAction::Wait
    }
}

struct ScrcpyTransport {
    session: Option<scrcpy::Session>,
    phone_id: PhoneId,
    serial: String,
    sink: FrameSink,
    started_at: Instant,
    sent_reset: bool,
    ever_live: bool,
}

pub(super) fn open(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let route_gen = crate::phone::hub::route_generation(&info.id);
    if ctx.sink.is_halted() {
        return Err(StreamFault::plain("stream invalidated"));
    }
    let (transport, adb_epoch) =
        crate::phone::hub::verified_transport_at_generation(&info.id, route_gen)
            .map_err(StreamFault::plain)?;
    let sink_cb = ctx.sink.clone();
    let sink_start = ctx.sink.clone();
    let sink_ctrl = ctx.sink.clone();
    let session = scrcpy::Session::start_on_transport(
        &info.serial,
        &transport,
        adb_epoch,
        ctx.sink.id(),
        move || sink_start.is_halted(),
        std::sync::Arc::new(move || sink_ctrl.is_control_revoked()),
        move |pb| {
            sink_cb.publish(pb);
        },
    )
    .map_err(|err| {
        tracing::warn!(
            "scrcpy stream of {} unavailable, polling screencap: {err}",
            info.serial
        );
        StreamFault::plain(err)
    })?;

    Ok(Box::new(ScrcpyTransport {
        session: Some(session),
        phone_id: info.id.clone(),
        serial: info.serial.clone(),
        sink: ctx.sink,
        started_at: Instant::now(),
        sent_reset: false,
        ever_live: false,
    }))
}

impl StreamTransport for ScrcpyTransport {
    fn health(&mut self) -> StreamHealth {
        if self.sink.is_halted() {
            return StreamHealth::Ended(StreamFault::plain("stream invalidated"));
        }
        if self.session.as_ref().is_none_or(scrcpy::Session::ended) {
            if self.ever_live {
                tracing::warn!(
                    "phone stream {}: scrcpy session ended; backing off 15s and falling back to screencap polling",
                    self.serial
                );
            } else {
                tracing::warn!(
                    "scrcpy stream of {} sent no frame, polling screencap",
                    self.serial
                );
            }
            return StreamHealth::Ended(StreamFault::plain("scrcpy session ended"));
        }
        if self.ever_live || self.sink.published_count() > 0 {
            self.ever_live = true;
            return StreamHealth::Live;
        }
        match scrcpy_wait_action(self.started_at.elapsed(), self.sent_reset) {
            ScrcpyWaitAction::Timeout => {
                tracing::warn!(
                    "scrcpy stream of {} sent no frame, polling screencap",
                    self.serial
                );
                StreamHealth::Ended(StreamFault::plain("scrcpy sent no frame within 6s"))
            }
            ScrcpyWaitAction::SendReset => {
                self.sent_reset = true;
                if let Some(session) = self.session.as_ref()
                    && let Err(e) = session.control().reset_video()
                {
                    tracing::warn!("scrcpy reset_video nudge for {} failed: {e}", self.serial);
                }
                StreamHealth::Starting
            }
            ScrcpyWaitAction::Wait => StreamHealth::Starting,
        }
    }
}

impl Drop for ScrcpyTransport {
    fn drop(&mut self) {
        self.sink.halt();
        if let Some(session) = self.session.take() {
            // Teardown waits on adb: hand off via the phone's FIFO input queue
            // so any already-queued Viewer PointerUp writes to scrcpy before
            // the session closes.
            let phone_id = self.phone_id.clone();
            enqueue_viewer_teardown(&phone_id, move || {
                std::thread::spawn(move || drop(session));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrcpy_wait_action_nudges_at_3s_and_times_out_at_6s() {
        assert_eq!(
            scrcpy_wait_action(Duration::from_millis(2999), false),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(3), false),
            ScrcpyWaitAction::SendReset
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(3), true),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_millis(5999), true),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(6), true),
            ScrcpyWaitAction::Timeout
        );
    }
}
