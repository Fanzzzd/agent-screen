//! The two workers behind a `wda-mjpeg` transport: an async reader that
//! pulls multipart MJPEG off WDA port 9100, and a decode thread that turns
//! the newest JPEG into a pixel buffer.

use super::LatestJpeg;
use super::parser::MjpegStreamParser;
use crate::phone::ios_usb::{self, WdaRoute};
use crate::phone::stream::WARN;
use crate::phone::stream::slot::FrameSink;
use crate::phone::{frame, runtime};
use idevice::ReadWrite;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

const READ_TIMEOUT: Duration = Duration::from_millis(500);
const STALL_IDLE_TIMEOUTS: u32 = 8; // ~4s at 500ms read timeout
const STALL_BREAK_TIMEOUTS: u32 = 20; // ~10s at 500ms read timeout
/// Route changes before any frame that end the stream.
const MAX_EMPTY_ROUTE_CHANGES: u32 = 3;

/// State shared by the transport, the reader and the decode thread.
pub(super) struct Pipeline {
    pub(super) udid: String,
    /// Longest decoded side; follows the surface mode.
    pub(super) max_dim: AtomicU32,
    pub(super) stop: AtomicBool,
    stop_notify: Notify,
    /// True while frames keep arriving; cleared after a ~4 s stall.
    pub(super) push_active: AtomicBool,
    /// Set once the decode thread exits, however it exits.
    pub(super) ended: AtomicBool,
    latest_jpeg: LatestJpeg,
    last_error: Mutex<Option<String>>,
}

impl Pipeline {
    pub(super) fn new(udid: String, max_dim: u32) -> Self {
        Self {
            udid,
            max_dim: AtomicU32::new(max_dim),
            stop: AtomicBool::new(false),
            stop_notify: Notify::new(),
            push_active: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            latest_jpeg: LatestJpeg::new(),
            last_error: Mutex::new(None),
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Stop both workers: the reader wakes from its socket wait and the
    /// decode thread from its frame wait.
    pub(super) fn shut(&self) {
        self.stop.store(true, Ordering::Release);
        self.push_active.store(false, Ordering::Relaxed);
        self.stop_notify.notify_one();
        self.latest_jpeg.close();
    }

    fn record_error(&self, msg: impl Into<String>) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(msg.into());
    }

    pub(super) fn last_error_or(&self, default: &str) -> String {
        self.last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
            .to_string()
    }

    fn route_valid(&self, route: WdaRoute) -> bool {
        ios_usb::mjpeg_route_is_valid(&self.udid, route)
    }
}

/// Marks the pipeline ended and stopped however the decode thread exits.
struct EndGuard(Arc<Pipeline>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        self.0.shut();
        self.0.ended.store(true, Ordering::Release);
    }
}

/// Start the reader on the shared runtime and the decode thread publishing
/// into `sink`.
pub(super) fn spawn(pipeline: Arc<Pipeline>, sink: FrameSink) {
    let reader = pipeline.clone();
    runtime::rt().spawn(async move {
        read_stream(&reader).await;
        reader.latest_jpeg.close();
    });
    std::thread::spawn(move || decode_loop(&EndGuard(pipeline), &sink));
}

fn decode_loop(guard: &EndGuard, sink: &FrameSink) {
    let p = &guard.0;
    while !p.stopped() {
        let Some(jpg) = p.latest_jpeg.take() else {
            break;
        };
        if p.stopped() {
            p.latest_jpeg.recycle_buf(jpg);
            break;
        }
        let cap = usize::try_from(p.max_dim.load(Ordering::Relaxed)).ok();
        let decoded = frame::decode_to_pixel_buffer(&jpg, cap);
        p.latest_jpeg.recycle_buf(jpg);
        match decoded {
            Ok((pb, _, _)) => {
                if !sink.publish(pb) {
                    break;
                }
                p.push_active.store(true, Ordering::Relaxed);
            }
            Err(err) => WARN.warn_steady("mjpeg-decode", || {
                format!(
                    "phone stream {}: WDA MJPEG frame decode failed: {err}",
                    sink.phone_id()
                )
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimeoutAction {
    Continue,
    MarkInactive,
    Break,
}

fn timeout_action(consecutive_timeouts: u32, push_active: bool) -> TimeoutAction {
    if consecutive_timeouts >= STALL_BREAK_TIMEOUTS {
        TimeoutAction::Break
    } else if consecutive_timeouts >= STALL_IDLE_TIMEOUTS && push_active {
        TimeoutAction::MarkInactive
    } else {
        TimeoutAction::Continue
    }
}

/// How one connection attempt went.
enum Connect {
    Ready(Box<dyn ReadWrite>, WdaRoute),
    Retry,
    Fail,
}

/// How one connection's read loop ended.
struct Session {
    route_changed: bool,
    published_any: bool,
}

/// Reconnect across USB route changes until stopped or the stream fails.
async fn read_stream(p: &Pipeline) {
    ios_usb::ensure_mjpeg_tuned_async(&p.udid).await;
    let mut empty_route_changes = 0u32;
    let mut chunk = vec![0u8; 128 * 1024];
    let mut parser = MjpegStreamParser::new();

    while !p.stopped() {
        let (socket, route) = match connect(p, &mut empty_route_changes).await {
            Connect::Ready(socket, route) => (socket, route),
            Connect::Retry => continue,
            Connect::Fail => return,
        };
        parser.reset(&p.latest_jpeg);
        let session = read_session(
            p,
            socket,
            route,
            &mut chunk,
            &mut parser,
            &mut empty_route_changes,
        )
        .await;
        parser.reset(&p.latest_jpeg);
        p.push_active.store(false, Ordering::Relaxed);
        if !session.route_changed {
            return;
        }
        if !session.published_any {
            empty_route_changes += 1;
            log::warn!(
                "phone stream {}: WDA MJPEG route changed before any frame ({empty_route_changes}/3)",
                p.udid
            );
            if empty_route_changes >= MAX_EMPTY_ROUTE_CHANGES {
                p.record_error("WDA MJPEG route changed repeatedly before first frame");
                return;
            }
        }
    }
}

/// Open the MJPEG socket and send the HTTP request.
async fn connect(p: &Pipeline, empty_route_changes: &mut u32) -> Connect {
    let udid = &p.udid;
    let (mut socket, route, host) =
        match ios_usb::open_mjpeg_socket(udid, Duration::from_millis(800)).await {
            Ok(conn) => conn,
            Err(err) => {
                log::warn!("phone stream {udid}: failed to open WDA MJPEG socket: {err}");
                p.record_error(err);
                return Connect::Fail;
            }
        };
    if !p.route_valid(route) {
        *empty_route_changes += 1;
        log::warn!(
            "phone stream {udid}: WDA MJPEG route invalidated before HTTP request ({empty_route_changes}/3)"
        );
        if *empty_route_changes >= MAX_EMPTY_ROUTE_CHANGES {
            p.record_error("WDA MJPEG route invalidated before HTTP request");
            return Connect::Fail;
        }
        return Connect::Retry;
    }
    let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: keep-alive\r\n\r\n");
    match tokio::time::timeout(READ_TIMEOUT, socket.write_all(req.as_bytes())).await {
        Ok(Ok(())) => Connect::Ready(socket, route),
        Ok(Err(err)) => {
            log::warn!("phone stream {udid}: WDA MJPEG HTTP request write failed: {err}");
            p.record_error(format!("MJPEG request write failed: {err}"));
            Connect::Fail
        }
        Err(_) => {
            log::warn!("phone stream {udid}: WDA MJPEG HTTP request write timed out after 500ms");
            p.record_error("WDA MJPEG HTTP request write timed out");
            Connect::Fail
        }
    }
}

/// Read one connection until it ends, stalls, or its USB route changes.
async fn read_session(
    p: &Pipeline,
    mut socket: Box<dyn ReadWrite>,
    route: WdaRoute,
    chunk: &mut [u8],
    parser: &mut MjpegStreamParser,
    empty_route_changes: &mut u32,
) -> Session {
    let udid = &p.udid;
    let mut consecutive_timeouts = 0u32;
    let mut session = Session {
        route_changed: false,
        published_any: false,
    };
    while !p.stopped() {
        if !p.route_valid(route) {
            session.route_changed = true;
            break;
        }
        let read_res = tokio::select! {
            biased;
            () = p.stop_notify.notified() => break,
            res = tokio::time::timeout(READ_TIMEOUT, socket.read(chunk)) => res,
        };
        match read_res {
            Ok(Ok(0)) => {
                session.route_changed |= !p.route_valid(route);
                if !p.stopped() {
                    log::warn!(
                        "phone stream {udid}: WDA MJPEG socket closed (EOF, route_changed={}, published_any={})",
                        session.route_changed,
                        session.published_any
                    );
                    p.record_error("WDA MJPEG socket closed (EOF)");
                }
                break;
            }
            Ok(Ok(n)) => {
                consecutive_timeouts = 0;
                if !p.route_valid(route) {
                    session.route_changed = true;
                    break;
                }
                let keep_going = parser.feed(&chunk[..n], &p.latest_jpeg, |jpg| {
                    if p.stopped() || !p.route_valid(route) {
                        p.latest_jpeg.recycle_buf(jpg);
                        return false;
                    }
                    if !p.latest_jpeg.publish(jpg) {
                        return false;
                    }
                    session.published_any = true;
                    *empty_route_changes = 0;
                    true
                });
                if !keep_going {
                    session.route_changed |= !p.route_valid(route);
                    break;
                }
            }
            Err(_) => {
                if !p.route_valid(route) {
                    session.route_changed = true;
                    break;
                }
                consecutive_timeouts += 1;
                if !on_timeout(p, consecutive_timeouts) {
                    break;
                }
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(Err(err)) => {
                session.route_changed |= !p.route_valid(route);
                if !p.stopped() {
                    log::warn!(
                        "phone stream {udid}: WDA MJPEG socket read error: {err} (route_changed={})",
                        session.route_changed
                    );
                    p.record_error(format!("WDA MJPEG read error: {err}"));
                }
                break;
            }
        }
    }
    session
}

/// Handle a read timeout. Returns `false` once the stream has stalled too long.
fn on_timeout(p: &Pipeline, consecutive_timeouts: u32) -> bool {
    match timeout_action(consecutive_timeouts, p.push_active.load(Ordering::Relaxed)) {
        TimeoutAction::Continue => true,
        TimeoutAction::MarkInactive => {
            log::warn!(
                "phone stream {}: WDA MJPEG stalled for ~4s; marking push stream inactive",
                p.udid
            );
            p.push_active.store(false, Ordering::Relaxed);
            true
        }
        TimeoutAction::Break => {
            log::warn!(
                "phone stream {}: WDA MJPEG stalled for ~10s; closing stream",
                p.udid
            );
            p.record_error("WDA MJPEG stream stalled for 10s");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mjpeg_timeout_action_clears_push_active_at_4s_and_breaks_at_10s_even_if_active() {
        assert_eq!(timeout_action(1, true), TimeoutAction::Continue);
        assert_eq!(timeout_action(7, true), TimeoutAction::Continue);
        assert_eq!(timeout_action(8, true), TimeoutAction::MarkInactive);
        assert_eq!(timeout_action(8, false), TimeoutAction::Continue);
        assert_eq!(timeout_action(19, false), TimeoutAction::Continue);
        assert_eq!(timeout_action(20, true), TimeoutAction::Break);
        assert_eq!(timeout_action(20, false), TimeoutAction::Break);
    }
}
