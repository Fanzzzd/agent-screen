//! Latest-only frame slot shared by capture threads and GPUI's main thread,
//! and the per-transport [`FrameSink`] that publishes into it.

use super::WARN;
use agent_screen_model::phone::PhoneId;
use futures::channel::mpsc;
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use parking_lot::{Mutex, MutexGuard};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Owning wrapper to transfer an unlocked `CVPixelBuffer` across threads.
pub(crate) struct SendPixelBuffer(pub(crate) CFRetained<CVPixelBuffer>);

// SAFETY: `CVPixelBuffer` is reference-counted with atomic retain/release and
// is stored/transferred exclusively after writing completes.
unsafe impl Send for SendPixelBuffer {}
// SAFETY: shared access only clones the reference (atomic retain); the pixels
// are never written after publication.
unsafe impl Sync for SendPixelBuffer {}

/// Latest-only frame slot shared between capture threads and GPUI's main thread.
///
/// `epoch` is bumped atomically under `buffer` on [`Self::bump_epoch`] and
/// [`Self::clear`] so any in-flight decode or capture started before
/// unsubscribe, retry, or disconnect cannot write a stale frame afterward.
pub(crate) struct LatestSlot<T> {
    buffer: Mutex<Option<T>>,
    frame_count: AtomicU64,
    epoch: AtomicU64,
    control_epoch: AtomicU64,
    wake_pending: AtomicBool,
}

impl<T> LatestSlot<T> {
    pub(crate) fn new() -> Self {
        Self {
            buffer: Mutex::new(None),
            frame_count: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            control_epoch: AtomicU64::new(0),
            wake_pending: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<T>> {
        self.buffer.lock()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub(crate) fn control_epoch(&self) -> u64 {
        self.control_epoch.load(Ordering::Acquire)
    }

    /// Publish `value` only while `halted` is false, optional `extra_broken`
    /// is false, and `epoch` still matches `expected_epoch`, synchronized under
    /// `self.buffer` so [`Self::halt`], [`Self::bump_epoch`], and
    /// [`Self::clear`] establish a strict happens-before barrier.
    pub(crate) fn store_if_active(
        &self,
        value: T,
        halted: &AtomicBool,
        extra_broken: Option<&AtomicBool>,
        expected_epoch: u64,
    ) -> bool {
        let mut guard = self.lock();
        if halted.load(Ordering::Acquire)
            || extra_broken.is_some_and(|b| b.load(Ordering::Acquire))
            || self.epoch.load(Ordering::Acquire) != expected_epoch
        {
            return false;
        }
        *guard = Some(value);
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Atomically flip `flag` to true under `self.buffer`, guaranteeing no
    /// concurrent capture callback holding this flag can publish afterward.
    pub(crate) fn halt(&self, flag: &AtomicBool) {
        let _guard = self.lock();
        flag.store(true, Ordering::Release);
    }

    /// Bump `epoch` under `self.buffer` while preserving any cached frame
    /// (used on unsubscribe or retry so stale captures cannot publish).
    pub(crate) fn bump_epoch(&self) {
        let _guard = self.lock();
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Bump `epoch` and `control_epoch` under `self.buffer` (used when a phone
    /// is dropped or revoked so neither frames nor control input may continue).
    pub(crate) fn revoke(&self) {
        let _guard = self.lock();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.control_epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Bump `epoch` and `control_epoch` and clear the cached frame under
    /// `self.buffer` (used when a phone transitions `available: true -> false`).
    pub(crate) fn clear(&self) {
        let mut guard = self.lock();
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.control_epoch.fetch_add(1, Ordering::AcqRel);
        *guard = None;
    }

    pub(crate) fn count(&self) -> u64 {
        self.frame_count.load(Ordering::Relaxed)
    }

    /// Let the next stored frame wake the main thread again.
    pub(super) fn wake_handled(&self) {
        self.wake_pending.store(false, Ordering::Release);
    }

    /// Wake the main thread for `id` unless a wake is already in flight,
    /// coalescing bursts of frames into one GPUI notification.
    pub(super) fn wake(
        &self,
        tx: &mpsc::UnboundedSender<PhoneId>,
        id: &PhoneId,
    ) -> Result<(), mpsc::TrySendError<PhoneId>> {
        if self
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return Ok(());
        }
        tx.unbounded_send(id.clone())
            .inspect_err(|_| self.wake_handled())
    }

    #[cfg(test)]
    pub(super) fn get_copy(&self) -> Option<T>
    where
        T: Copy,
    {
        *self.lock()
    }
}

pub(crate) type LatestPhoneFrame = LatestSlot<SendPixelBuffer>;

impl LatestPhoneFrame {
    pub(super) fn get(&self) -> Option<CFRetained<CVPixelBuffer>> {
        self.lock().as_ref().map(|b| b.0.clone())
    }
}

static NEXT_SINK_ID: AtomicU64 = AtomicU64::new(1);

/// Per-transport frame publishing handle enforcing epoch + halt barriers and
/// coalesced GPUI wake notifications.
#[derive(Clone)]
pub(crate) struct FrameSink {
    id: u64,
    latest: Arc<LatestPhoneFrame>,
    expected_epoch: u64,
    expected_control_epoch: u64,
    halted: Arc<AtomicBool>,
    published: Arc<AtomicU64>,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    phone_id: PhoneId,
}

impl FrameSink {
    pub(crate) fn new(
        latest: Arc<LatestPhoneFrame>,
        expected_epoch: u64,
        wake_tx: mpsc::UnboundedSender<PhoneId>,
        phone_id: PhoneId,
    ) -> Self {
        let expected_control_epoch = latest.control_epoch();
        Self {
            id: NEXT_SINK_ID.fetch_add(1, Ordering::Relaxed),
            latest,
            expected_epoch,
            expected_control_epoch,
            halted: Arc::new(AtomicBool::new(false)),
            published: Arc::new(AtomicU64::new(0)),
            wake_tx,
            phone_id,
        }
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn published_count(&self) -> u64 {
        self.published.load(Ordering::Acquire)
    }

    pub(crate) fn is_halted(&self) -> bool {
        self.halted.load(Ordering::Acquire) || self.latest.epoch() != self.expected_epoch
    }

    pub(crate) fn is_control_revoked(&self) -> bool {
        self.latest.control_epoch() != self.expected_control_epoch
    }

    /// Halt this transport's sink under the `LatestSlot` mutex barrier. Once
    /// this returns, no clone of this sink can publish another frame.
    pub(crate) fn halt(&self) {
        self.latest.halt(&self.halted);
    }

    /// Halt an auxiliary per-capture flag (for example during in-place
    /// `WindowCapture` replacement) under the same `LatestSlot` mutex barrier.
    pub(crate) fn halt_flag(&self, flag: &AtomicBool) {
        self.latest.halt(flag);
    }

    pub(crate) fn publish(&self, pb: CFRetained<CVPixelBuffer>) -> bool {
        self.publish_inner(pb, None)
    }

    pub(crate) fn publish_if_not_broken(
        &self,
        pb: CFRetained<CVPixelBuffer>,
        broken: &AtomicBool,
    ) -> bool {
        self.publish_inner(pb, Some(broken))
    }

    fn publish_inner(&self, pb: CFRetained<CVPixelBuffer>, broken: Option<&AtomicBool>) -> bool {
        let stored = self.latest.store_if_active(
            SendPixelBuffer(pb),
            &self.halted,
            broken,
            self.expected_epoch,
        );
        if !stored {
            return false;
        }
        self.published.fetch_add(1, Ordering::Release);
        if let Err(err) = self.latest.wake(&self.wake_tx, &self.phone_id) {
            WARN.warn_steady("wake-closed", || {
                format!(
                    "phone stream {}: wake channel send failed ({err})",
                    self.phone_id
                )
            });
        }
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::phone::stream::tiers::{StreamHealth, StreamTransport};
    use objc2_core_video::{
        CVPixelBufferCreate, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVReturnSuccess,
    };
    use std::ptr::NonNull;

    pub(in crate::phone::stream) fn tiny_pixel_buffer() -> CFRetained<CVPixelBuffer> {
        let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: `raw` is a valid out-pointer; `kCVReturnSuccess` guarantees a
        // +1 owned `CVPixelBuffer` is written to it.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                2,
                2,
                kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                None,
                NonNull::from(&mut raw),
            )
        };
        assert_eq!(status, kCVReturnSuccess, "allocate 2x2 CVPixelBuffer");
        // SAFETY: non-null +1 pixel buffer owned by us.
        unsafe { CFRetained::from_raw(NonNull::new(raw).expect("non-null CVPixelBuffer")) }
    }

    #[test]
    fn drop_stops_publishing_under_concurrent_producer_thread() {
        struct ThreadedTransport {
            sink: FrameSink,
        }
        impl StreamTransport for ThreadedTransport {
            fn health(&mut self) -> StreamHealth {
                StreamHealth::Live
            }
        }
        impl Drop for ThreadedTransport {
            fn drop(&mut self) {
                self.sink.halt();
            }
        }

        let latest = Arc::new(LatestPhoneFrame::new());
        let (tx, _rx) = mpsc::unbounded();
        let sink = FrameSink::new(latest.clone(), latest.epoch(), tx, "test:concurrent".into());
        let (started, first) = std::sync::mpsc::sync_channel(0);
        let (stopped, after_drop) = std::sync::mpsc::channel();
        let sink_worker = sink.clone();

        let transport = Box::new(ThreadedTransport { sink });
        let worker = std::thread::spawn(move || {
            let frame = tiny_pixel_buffer();
            assert!(sink_worker.publish(frame.clone()));
            started.send(()).unwrap();
            while matches!(
                after_drop.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            ) {
                sink_worker.publish(frame.clone());
                std::thread::yield_now();
            }
            assert!(!sink_worker.publish(frame));
        });
        first.recv().unwrap();
        assert!(latest.count() > 0);
        drop(transport);
        let count_after_drop = latest.count();
        stopped.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(
            latest.count(),
            count_after_drop,
            "zero frames may publish after StreamTransport::drop returns"
        );
    }

    #[test]
    fn latest_slot_rejects_stale_epoch_stores_after_clear_and_bump() {
        let slot = LatestSlot::<u32>::new();
        let e0 = slot.epoch();
        let halted = AtomicBool::new(false);
        assert!(slot.store_if_active(10, &halted, None, e0));
        assert_eq!(slot.get_copy(), Some(10));
        assert_eq!(slot.count(), 1);

        slot.bump_epoch();
        assert_eq!(slot.get_copy(), Some(10));
        let e1 = slot.epoch();
        assert_ne!(e0, e1);
        assert!(!slot.store_if_active(99, &halted, None, e0));

        slot.clear();
        assert_eq!(slot.get_copy(), None);
        let e2 = slot.epoch();
        assert_ne!(e1, e2);

        assert!(!slot.store_if_active(88, &halted, None, e1));
        assert!(slot.store_if_active(42, &halted, None, e2));
        assert_eq!(slot.get_copy(), Some(42));
        assert_eq!(slot.count(), 2);

        slot.halt(&halted);
        assert!(!slot.store_if_active(77, &halted, None, e2));
        assert_eq!(slot.get_copy(), Some(42));
    }

    #[test]
    fn frame_sink_is_halted_after_clear_and_bump_epoch() {
        let latest = Arc::new(LatestPhoneFrame::new());
        let (tx, _rx) = mpsc::unbounded();
        let sink = FrameSink::new(
            latest.clone(),
            latest.epoch(),
            tx.clone(),
            "test:epoch".into(),
        );
        assert!(!sink.is_halted());
        assert!(!sink.is_control_revoked());
        latest.clear();
        assert!(sink.is_halted());
        assert!(sink.is_control_revoked());

        let sink2 = FrameSink::new(
            latest.clone(),
            latest.epoch(),
            tx.clone(),
            "test:epoch".into(),
        );
        assert!(!sink2.is_halted());
        assert!(!sink2.is_control_revoked());
        latest.bump_epoch();
        assert!(sink2.is_halted());
        assert!(!sink2.is_control_revoked());

        let sink3 = FrameSink::new(latest.clone(), latest.epoch(), tx, "test:epoch".into());
        assert!(!sink3.is_halted());
        assert!(!sink3.is_control_revoked());
        latest.revoke();
        assert!(sink3.is_halted());
        assert!(sink3.is_control_revoked());
    }
}
