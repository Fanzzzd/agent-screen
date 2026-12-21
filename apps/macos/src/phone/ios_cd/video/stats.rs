//! What a running stream counts: packets, feedback, decoded frames and
//! their rate, first-frame time, and what the phone answered at setup.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Live atomic metrics for a running [`super::CdVideoStream`].
pub(crate) struct VideoStats {
    started_at: Instant,
    pub frames_decoded: AtomicU64,
    pub decode_errors: AtomicU64,
    pub keyframe_requests: AtomicU64,
    pub rtp_packets: AtomicU64,
    pub rtcp_in: AtomicU64,
    pub rctl_sent: AtomicU64,
    pub frame_acks_sent: AtomicU64,
    dims: Mutex<Option<(u32, u32)>>,
    first_frame_us: AtomicU64,
    recent_frames: Mutex<VecDeque<Instant>>,
}

impl VideoStats {
    pub(crate) fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            frames_decoded: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            keyframe_requests: AtomicU64::new(0),
            rtp_packets: AtomicU64::new(0),
            rtcp_in: AtomicU64::new(0),
            rctl_sent: AtomicU64::new(0),
            frame_acks_sent: AtomicU64::new(0),
            dims: Mutex::new(None),
            first_frame_us: AtomicU64::new(0),
            recent_frames: Mutex::new(VecDeque::with_capacity(128)),
        }
    }

    pub(super) fn record_frame(&self, at: Instant, width: u32, height: u32) {
        self.frames_decoded.fetch_add(1, Ordering::Relaxed);
        *self.dims.lock() = (width > 0 && height > 0).then_some((width, height));
        if self.first_frame_us.load(Ordering::Relaxed) == 0 {
            let elapsed_us = at.saturating_duration_since(self.started_at).as_micros();
            let elapsed_us = u64::try_from(elapsed_us).unwrap_or(u64::MAX);
            if self
                .first_frame_us
                .compare_exchange(0, elapsed_us.max(1), Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                // Another frame won the race.
            }
        }
        let mut recent = self.recent_frames.lock();
        recent.push_back(at);
        let cutoff = at.checked_sub(Duration::from_secs(1)).unwrap_or(at);
        while recent.front().is_some_and(|&t| t < cutoff) {
            recent.pop_front();
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "frames in the last second fit an f64 exactly"
    )]
    pub(crate) fn fps(&self) -> f64 {
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        let mut recent = self.recent_frames.lock();
        while recent.front().is_some_and(|&t| t < cutoff) {
            recent.pop_front();
        }
        recent.len() as f64
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "microseconds to the first frame stay far below 2^52"
    )]
    pub(crate) fn first_frame_ms(&self) -> Option<f64> {
        let us = self.first_frame_us.load(Ordering::Acquire);
        (us > 0).then_some(us as f64 / 1000.0)
    }

    pub(crate) fn dims(&self) -> Option<(u32, u32)> {
        *self.dims.lock()
    }

    pub(super) fn clear_picture(&self) {
        *self.dims.lock() = None;
        self.recent_frames.lock().clear();
    }
}

/// Optional metadata captured from `DisplayServiceClient::start_media_stream` negotiation.
#[derive(Clone, Debug)]
pub(crate) struct StreamNegotiationMeta {
    pub audio_keys: Vec<String>,
    pub video_keys: Vec<String>,
    pub video_stream_groups: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_video_forgets_the_previous_orientation() {
        let stats = VideoStats::new(Instant::now());
        stats.record_frame(Instant::now(), 2816, 1296);
        assert_eq!(stats.dims(), Some((2816, 1296)));
        stats.clear_picture();
        assert_eq!(stats.dims(), None);
        assert!(stats.fps() < f64::EPSILON);
        stats.record_frame(Instant::now(), 1296, 2816);
        assert_eq!(stats.dims(), Some((1296, 2816)));
    }
}
