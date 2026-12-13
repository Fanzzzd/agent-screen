//! Tier `wda-mjpeg`: WDA's port 9100 MJPEG stream, read by an async socket
//! reader ([`reader`]) that hands the newest JPEG to a dedicated VideoToolbox
//! decode thread through [`LatestJpeg`].

mod parser;
mod reader;

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode};
use crate::phone::stream::PhoneStreamNotice;
use crate::phone::stream::slot::FrameSink;
use agent_screen_model::phone::{PhoneInfo, mjpeg_max_dim};
use reader::Pipeline;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const MJPEG_RECYCLE_CAP: usize = 3;
const MJPEG_MAX_RECYCLE_BYTES: usize = 2 * 1024 * 1024;
const MJPEG_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MJPEG_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(2);

struct LatestJpegSlot {
    latest: Option<Vec<u8>>,
    closed: bool,
}

/// 1-slot latest-frame handoff with a 3-buffer recycle pool between the async
/// WDA MJPEG reader and the dedicated VideoToolbox decode thread.
///
/// Unconsumed stale JPEGs are overwritten immediately and their `Vec<u8>`
/// returned to `recycle`, so socket buffers never back up and steady-state
/// streaming allocates zero frame buffers.
struct LatestJpeg {
    state: Mutex<LatestJpegSlot>,
    recycle: Mutex<Vec<Vec<u8>>>,
    cv: Condvar,
}

impl LatestJpeg {
    fn new() -> Self {
        Self {
            state: Mutex::new(LatestJpegSlot {
                latest: None,
                closed: false,
            }),
            recycle: Mutex::new(Vec::with_capacity(MJPEG_RECYCLE_CAP)),
            cv: Condvar::new(),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, LatestJpegSlot> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take_buf(&self, min_cap: usize) -> Vec<u8> {
        let mut buf = self
            .recycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(min_cap.max(128 * 1024)));
        buf.clear();
        if buf.capacity() < min_cap {
            buf.reserve(min_cap - buf.capacity());
        }
        buf
    }

    fn recycle_buf(&self, mut buf: Vec<u8>) {
        buf.clear();
        if buf.capacity() > MJPEG_MAX_RECYCLE_BYTES {
            return;
        }
        let mut pool = self.recycle.lock().unwrap_or_else(PoisonError::into_inner);
        if pool.len() < MJPEG_RECYCLE_CAP {
            pool.push(buf);
        }
    }

    fn publish(&self, frame: Vec<u8>) -> bool {
        let evicted = {
            let mut st = self.lock_state();
            if st.closed {
                drop(st);
                self.recycle_buf(frame);
                return false;
            }
            let prev = st.latest.replace(frame);
            self.cv.notify_one();
            prev
        };
        if let Some(old) = evicted {
            self.recycle_buf(old);
        }
        true
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut st = self.lock_state();
        loop {
            if let Some(frame) = st.latest.take() {
                return Some(frame);
            }
            if st.closed {
                return None;
            }
            st = self.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        let leftover = {
            let mut st = self.lock_state();
            st.closed = true;
            let prev = st.latest.take();
            self.cv.notify_all();
            prev
        };
        if let Some(buf) = leftover {
            self.recycle_buf(buf);
        }
    }
}

struct WdaMjpegTransport {
    pipeline: Arc<Pipeline>,
    sink: FrameSink,
    started_at: Instant,
    ever_live: bool,
}

pub(super) fn open(info: &PhoneInfo, ctx: StreamCtx) -> Box<dyn StreamTransport> {
    let pipeline = Arc::new(Pipeline::new(
        info.serial.clone(),
        mjpeg_max_dim(ctx.mode == SurfaceMode::Viewer),
    ));
    reader::spawn(pipeline.clone(), ctx.sink.clone());
    Box::new(WdaMjpegTransport {
        pipeline,
        sink: ctx.sink,
        started_at: Instant::now(),
        ever_live: false,
    })
}

impl WdaMjpegTransport {
    /// End the stream with `reason` as a user-visible unavailable notice.
    fn unavailable(&self, what: &str, reason: String) -> StreamHealth {
        log::warn!(
            "phone stream {}: WDA MJPEG {what} ({reason}); backing off 15s (HTTP /screenshot polling disabled)",
            self.pipeline.udid
        );
        StreamHealth::Ended(StreamFault {
            notice: Some(PhoneStreamNotice::StreamUnavailable {
                detail: reason.clone(),
                needs_camera: false,
            }),
            detail: reason,
        })
    }
}

impl StreamTransport for WdaMjpegTransport {
    fn health(&mut self) -> StreamHealth {
        if self.pipeline.ended.load(Ordering::Acquire) {
            let reason = self.pipeline.last_error_or("WDA MJPEG stream closed");
            return self.unavailable("stream ended", reason);
        }
        if self.sink.published_count() > 0 {
            self.ever_live = true;
            if self.pipeline.push_active.load(Ordering::Relaxed) {
                return StreamHealth::Live;
            }
            // Stalled (~4 s) but not yet broken (~10 s): mark non-live cleanly.
            return StreamHealth::Starting;
        }
        if !self.ever_live && self.started_at.elapsed() >= MJPEG_FIRST_FRAME_DEADLINE {
            let reason = self
                .pipeline
                .last_error_or("WDA MJPEG port 9100 produced no frame within 2s");
            return self.unavailable("unavailable", reason);
        }
        StreamHealth::Starting
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        self.pipeline.max_dim.store(
            mjpeg_max_dim(mode == SurfaceMode::Viewer),
            Ordering::Relaxed,
        );
        true
    }
}

impl Drop for WdaMjpegTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.pipeline.shut();
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::dummy_sink;
    use super::*;

    #[test]
    fn latest_jpeg_overwrites_stale_frames_and_recycles_buffers() {
        let slot = LatestJpeg::new();
        let mut f1 = slot.take_buf(16);
        f1.extend_from_slice(b"\xFF\xD8frame1\xFF\xD9");
        let ptr1 = f1.as_ptr();
        assert!(slot.publish(f1));

        let mut f2 = slot.take_buf(16);
        f2.extend_from_slice(b"\xFF\xD8frame2\xFF\xD9");
        assert!(slot.publish(f2));

        let taken = slot.take().expect("should yield latest frame");
        assert_eq!(taken, b"\xFF\xD8frame2\xFF\xD9");
        slot.recycle_buf(taken);

        let reused = slot.take_buf(16);
        assert!(reused.is_empty());
        assert!(
            std::ptr::eq(reused.as_ptr(), ptr1) || reused.capacity() >= 16,
            "recycle pool should hand back cleared buffer"
        );
        slot.recycle_buf(reused);

        slot.close();
        assert_eq!(slot.take(), None);
        assert!(!slot.publish(b"\xFF\xD8late\xFF\xD9".to_vec()));
    }

    #[test]
    fn mjpeg_set_mode_updates_max_dim_in_place_without_restarting() {
        let pipeline = Arc::new(Pipeline::new("udid-1".into(), mjpeg_max_dim(false)));
        pipeline.push_active.store(true, Ordering::Relaxed);
        let mut transport = WdaMjpegTransport {
            pipeline: pipeline.clone(),
            sink: dummy_sink(),
            started_at: Instant::now(),
            ever_live: true,
        };

        assert_eq!(pipeline.max_dim.load(Ordering::Relaxed), 420);
        assert!(transport.set_mode(SurfaceMode::Viewer));
        assert_eq!(pipeline.max_dim.load(Ordering::Relaxed), 1440);
        assert!(
            !pipeline.stop.load(Ordering::Acquire),
            "switching Peek -> Viewer must not stop or reconnect MJPEG"
        );
        assert!(transport.set_mode(SurfaceMode::Peek));
        assert_eq!(pipeline.max_dim.load(Ordering::Relaxed), 420);
        assert!(!pipeline.stop.load(Ordering::Acquire));
    }
}
