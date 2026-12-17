//! Tier `cd-hevc`: `CoreDevice` displayservice RTP/HEVC decoded by VideoToolbox.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport};
use crate::phone::stream::slot::FrameSink;
use crate::phone::{ios_cd, runtime};
use agent_screen_model::phone::PhoneInfo;
use std::sync::Arc;
use std::time::Duration;

const CD_HEVC_OPEN_TIMEOUT: Duration = Duration::from_secs(15);

struct CdHevcTransport {
    udid: String,
    handle: ios_cd::session::CdSessionHandle,
    /// This stream's frame callback: its release lets go of the hold only
    /// while the session still feeds this stream.
    frame_cb: ios_cd::video::FrameCallback,
    sink: FrameSink,
    ever_live: bool,
}

impl StreamTransport for CdHevcTransport {
    fn health(&mut self) -> StreamHealth {
        if let ios_cd::session::SessionState::Failed(failure) = self.handle.state() {
            return StreamHealth::Ended(StreamFault::plain(failure.summary_en()));
        }
        if self.sink.published_count() > 0 || self.handle.frames_decoded() > 0 {
            self.ever_live = true;
        }
        if self.ever_live {
            StreamHealth::Live
        } else {
            StreamHealth::Starting
        }
    }
}

impl Drop for CdHevcTransport {
    fn drop(&mut self) {
        let handle = self.handle.clone();
        let udid = self.udid.clone();
        let frame_cb = self.frame_cb.clone();
        runtime::rt().spawn(async move {
            if let Err(err) = handle.set_viewer_held(false, Some(frame_cb)).await {
                tracing::debug!("phone stream {udid}: release cd-hevc viewer hold failed: {err}");
            }
        });
    }
}

pub(super) fn open(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let udid = info.serial.clone();
    let handle = ios_cd::session::get_or_create(&udid);
    let sink_cb = ctx.sink.clone();
    let frame_cb: ios_cd::video::FrameCallback = Arc::new(move |pb| {
        sink_cb.publish(pb);
    });
    let h = handle.clone();
    let held_cb = frame_cb.clone();
    let res = runtime::rt().block_on(async move {
        tokio::time::timeout(CD_HEVC_OPEN_TIMEOUT, h.set_viewer_held(true, Some(held_cb))).await
    });
    match res {
        Ok(Ok(())) => Ok(Box::new(CdHevcTransport {
            udid,
            handle,
            frame_cb,
            sink: ctx.sink,
            ever_live: false,
        })),
        Ok(Err(detail)) => {
            tracing::warn!("phone stream {udid}: cd-hevc open failed: {detail}");
            Err(StreamFault::plain(detail))
        }
        Err(_) => {
            tracing::warn!("phone stream {udid}: cd-hevc open timed out");
            Err(StreamFault::plain(
                "CoreDevice display stream timed out starting",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{dummy_sink, sample_info_for_route};
    use super::super::{SurfaceMode, tiers};
    use super::*;
    use agent_screen_model::phone::PhoneRoute;

    #[test]
    fn cd_hevc_open_fails_cleanly_without_camera_or_wda_notice_when_disconnected() {
        let info = sample_info_for_route(PhoneRoute::IosCoreDevice);
        let ctx = StreamCtx {
            sink: dummy_sink(),
            mode: SurfaceMode::Viewer,
        };
        let tier = &tiers(PhoneRoute::IosCoreDevice)[0];
        let Err(err) = (tier.open)(&info, ctx) else {
            panic!("disconnected fake CoreDevice serial must fail to open");
        };
        assert_eq!(err.notice, None);
        assert!(!err.detail.is_empty());
        runtime::rt().block_on(ios_cd::session::stop(&info.serial));
    }
}
