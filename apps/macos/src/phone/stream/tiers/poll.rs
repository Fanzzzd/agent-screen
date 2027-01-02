//! Tier `poll`: screenshot polling for Android screencap, the window-capture
//! fallback, and synthetic phones.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode};
use crate::phone::stream::WARN;
use crate::phone::stream::slot::FrameSink;
use crate::phone::{android, frame};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const POLL_VIEWER_INTERVAL: Duration = Duration::from_millis(90);
const POLL_PEEK_INTERVAL: Duration = Duration::from_millis(500);

struct WakeState {
    stop: bool,
    wake_seq: u64,
}

/// State shared by the transport and its worker thread.
struct Shared {
    is_viewer: AtomicBool,
    wake: Mutex<WakeState>,
    cv: Condvar,
    /// Set once the worker exits, however it exits.
    ended: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, WakeState> {
        self.wake.lock()
    }

    fn stopped(&self) -> bool {
        self.lock().stop
    }
}

struct EndGuard<'a>(&'a Shared);

impl Drop for EndGuard<'_> {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
    }
}

struct PollTransport {
    shared: Arc<Shared>,
    sink: FrameSink,
}

pub(super) fn open(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let route_gen = crate::phone::hub::route_generation(&info.id);
    if ctx.sink.is_halted() {
        return Err(StreamFault::plain("stream invalidated"));
    }
    if info.route != PhoneRoute::Synthetic {
        tracing::warn!(
            "phone stream {} ({}): entering screenshot polling fallback",
            info.id,
            info.route.as_str()
        );
    }

    let shared = Arc::new(Shared {
        is_viewer: AtomicBool::new(ctx.mode == SurfaceMode::Viewer),
        wake: Mutex::new(WakeState {
            stop: false,
            wake_seq: 0,
        }),
        cv: Condvar::new(),
        ended: AtomicBool::new(false),
    });
    let worker_info = info.clone();
    let worker_shared = shared.clone();
    let worker_sink = ctx.sink.clone();
    std::thread::Builder::new()
        .name(format!("phone-poll-{}", info.id))
        .spawn(move || poll_loop(&worker_info, route_gen, &worker_shared, &worker_sink))
        .map_err(|err| {
            StreamFault::plain(format!("failed to spawn screenshot poll worker: {err}"))
        })?;

    Ok(Box::new(PollTransport {
        shared,
        sink: ctx.sink,
    }))
}

fn capture(
    info: &PhoneInfo,
    route_gen: u64,
    max_dim: usize,
) -> Result<(CFRetained<CVPixelBuffer>, u32, u32), String> {
    match info.route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
            android::capture_pixel_buffer(info, route_gen, Some(max_dim))
        }
        _ => crate::phone::capture_at_generation(info, route_gen)
            .and_then(|shot| frame::decode_to_pixel_buffer(&shot.png, Some(max_dim))),
    }
}

fn poll_loop(info: &PhoneInfo, route_gen: u64, shared: &Shared, sink: &FrameSink) {
    let _guard = EndGuard(shared);
    loop {
        if sink.is_halted() || shared.stopped() {
            break;
        }
        let viewer = shared.is_viewer.load(Ordering::Relaxed);
        let decoded = capture(info, route_gen, if viewer { 1080 } else { 420 });
        if shared.stopped() {
            break;
        }
        match decoded {
            Ok((pb, _, _)) => {
                if !sink.publish(pb) {
                    break;
                }
            }
            Err(err) => WARN.warn_steady("poll-capture", || {
                format!(
                    "phone stream {} ({}): fallback screenshot capture/decode failed: {err}",
                    info.id,
                    info.route.as_str()
                )
            }),
        }
        let interval = if shared.is_viewer.load(Ordering::Relaxed) {
            POLL_VIEWER_INTERVAL
        } else {
            POLL_PEEK_INTERVAL
        };
        let mut st = shared.lock();
        if st.stop {
            break;
        }
        let seq = st.wake_seq;
        shared
            .cv
            .wait_while_for(&mut st, |s| !s.stop && s.wake_seq == seq, interval);
        if st.stop {
            break;
        }
    }
}

impl StreamTransport for PollTransport {
    fn health(&mut self) -> StreamHealth {
        if self.shared.ended.load(Ordering::Acquire) {
            StreamHealth::Ended(StreamFault::plain("screenshot polling worker exited"))
        } else {
            StreamHealth::Live
        }
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        self.shared
            .is_viewer
            .store(mode == SurfaceMode::Viewer, Ordering::Relaxed);
        let mut st = self.shared.lock();
        st.wake_seq = st.wake_seq.wrapping_add(1);
        self.shared.cv.notify_all();
        true
    }
}

impl Drop for PollTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.shared.lock().stop = true;
        self.shared.cv.notify_all();
    }
}
