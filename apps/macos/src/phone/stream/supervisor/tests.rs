//! Drives [`TierRun`] synchronously with fake transports, the way the async
//! supervisor does, to pin fallback, promotion, retry and mode changes.

use super::run::{Role, TierRun, TransportSlot};
use crate::phone::stream::PhoneStreamNotice;
use crate::phone::stream::slot::tests::tiny_pixel_buffer;
use crate::phone::stream::slot::{FrameSink, LatestPhoneFrame};
use crate::phone::stream::tiers::{
    StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode,
};
use agent_screen_model::phone::PhoneId;
use agent_screen_model::stream_policy::{TierAction, TierEvent};
use futures::channel::mpsc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Controlled `StreamTransport` for deterministic supervisor tests.
struct FakeTransportHandle {
    health: Mutex<StreamHealth>,
    mode_accepts: AtomicBool,
    modes_seen: Mutex<Vec<SurfaceMode>>,
    dropped: AtomicBool,
    sink: FrameSink,
}

impl FakeTransportHandle {
    fn new(health: StreamHealth, mode_accepts: bool, sink: FrameSink) -> Arc<Self> {
        Arc::new(Self {
            health: Mutex::new(health),
            mode_accepts: AtomicBool::new(mode_accepts),
            modes_seen: Mutex::new(Vec::new()),
            dropped: AtomicBool::new(false),
            sink,
        })
    }

    fn set_health(&self, h: StreamHealth) {
        *self.health.lock().unwrap() = h;
    }

    fn emit_frame(&self) -> bool {
        self.sink.publish(tiny_pixel_buffer())
    }

    fn is_dropped(&self) -> bool {
        self.dropped.load(Ordering::Acquire)
    }

    fn modes_seen(&self) -> Vec<SurfaceMode> {
        self.modes_seen.lock().unwrap().clone()
    }
}

struct FakeStreamTransport {
    handle: Arc<FakeTransportHandle>,
}

impl StreamTransport for FakeStreamTransport {
    fn health(&mut self) -> StreamHealth {
        self.handle.health.lock().unwrap().clone()
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        self.handle.modes_seen.lock().unwrap().push(mode);
        self.handle.mode_accepts.load(Ordering::Acquire)
    }
}

impl Drop for FakeStreamTransport {
    fn drop(&mut self) {
        self.handle.sink.halt();
        self.handle.dropped.store(true, Ordering::Release);
    }
}

type FakeOpener = Box<dyn FnMut(usize, StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault>>;

/// Synchronous stand-in for the async supervisor: same [`TierRun`] calls,
/// with opens and health polls made inline.
struct TestSupervisor {
    tier_names: Vec<&'static str>,
    run: TierRun,
    latest: Arc<LatestPhoneFrame>,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    mode: SurfaceMode,
    opener: FakeOpener,
}

impl TestSupervisor {
    fn new(tier_names: Vec<&'static str>, opener: FakeOpener) -> Self {
        let (wake_tx, _rx) = mpsc::unbounded();
        Self {
            run: TierRun::new(tier_names.len()).dropping_inline(),
            tier_names,
            latest: Arc::new(LatestPhoneFrame::new()),
            wake_tx,
            mode: SurfaceMode::Viewer,
            opener,
        }
    }

    fn active_tier(&self) -> Option<&'static str> {
        self.run.active.as_ref().map(|s| s.tier_name)
    }

    /// Open `tier_idx` into a slot, or report its fault.
    fn open(&mut self, tier_idx: usize, generation: u64) -> Result<TransportSlot, StreamFault> {
        let sink = FrameSink::new(
            self.latest.clone(),
            self.latest.epoch(),
            self.wake_tx.clone(),
            "test:phone".into(),
        );
        let sink_handle = sink.clone();
        match (self.opener)(
            tier_idx,
            StreamCtx {
                sink,
                mode: self.mode,
            },
        ) {
            Ok(transport) => Ok(TransportSlot {
                tier_idx,
                tier_name: self.tier_names[tier_idx],
                generation,
                transport: Some(transport),
                sink: sink_handle,
                live: false,
            }),
            Err(fault) => {
                sink_handle.halt();
                Err(fault)
            }
        }
    }

    fn start(&mut self, now: Duration) {
        let act = self.run.step(TierEvent::Start, now);
        self.run_actions(act, now);
    }

    fn retry(&mut self, now: Duration) {
        self.run.reset();
        let act = self.run.step(TierEvent::Retry, now);
        self.run_actions(act, now);
    }

    fn set_mode(&mut self, mode: SurfaceMode, now: Duration) {
        self.mode = mode;
        let mut act = TierAction::None;
        if let Some(slot) = self.run.active.as_mut()
            && !slot.transport.as_mut().unwrap().set_mode(mode)
        {
            let (tier_idx, generation) = (slot.tier_idx, slot.generation);
            self.run.drop_active();
            match self.open(tier_idx, generation) {
                Ok(slot) => self.run.reopened(slot),
                Err(fault) => {
                    act = self
                        .run
                        .fault(Role::Active, tier_idx, generation, fault, now);
                }
            }
        }
        self.run_actions(act, now);
    }

    fn tick(&mut self, now: Duration) {
        let mut act = TierAction::None;
        for role in [Role::Active, Role::Probe] {
            if act != TierAction::None {
                break;
            }
            let slot = match role {
                Role::Active => self.run.active.as_mut(),
                Role::Probe => self.run.probe.as_mut(),
            };
            if let Some(slot) = slot {
                let health = slot.transport.as_mut().unwrap().health();
                act = self.run.polled(role, health, now);
            }
        }
        if act == TierAction::None {
            act = self.run.timer_action(true, now);
        }
        self.run_actions(act, now);
    }

    fn run_actions(&mut self, mut act: TierAction, now: Duration) {
        for _ in 0..self.tier_names.len().saturating_add(3) {
            let Some(req) = self.run.settle(act) else {
                break;
            };
            act = match self.open(req.tier, req.generation) {
                Ok(mut slot) => {
                    let health = slot.transport.as_mut().unwrap().health();
                    self.run.opened(req.role, slot, health, now)
                }
                Err(fault) => self
                    .run
                    .fault(req.role, req.tier, req.generation, fault, now),
            };
        }
    }
}

fn denied(detail: &str) -> StreamFault {
    StreamFault {
        notice: Some(PhoneStreamNotice::CameraPermissionDenied),
        detail: detail.into(),
    }
}

type TierHandles = Arc<Mutex<Vec<(usize, Arc<FakeTransportHandle>)>>>;

/// Opener whose tier 0 is denied on its first two opens; every open that
/// succeeds records its handle in `handles`.
fn flaky_tier0_opener(handles: TierHandles, tier0_opens: Arc<AtomicUsize>) -> FakeOpener {
    Box::new(move |tier, ctx| {
        if tier == 0 {
            match tier0_opens.fetch_add(1, Ordering::SeqCst) {
                // First open: Camera permission denied.
                0 => return Err(denied("denied")),
                // First 15 s promotion probe: still denied.
                1 => return Err(denied("still denied")),
                _ => {}
            }
        }
        let h = FakeTransportHandle::new(StreamHealth::Starting, true, ctx.sink);
        handles.lock().unwrap().push((tier, h.clone()));
        Ok(Box::new(FakeStreamTransport { handle: h }))
    })
}

/// Steps 1-3: tier 0 is denied, tier 1 streams with the degraded notice,
/// takes a mode change in place, and survives a failed promotion probe.
fn fall_back_and_probe(
    sup: &mut TestSupervisor,
    handles: &TierHandles,
    tier0_opens: &AtomicUsize,
) -> Arc<FakeTransportHandle> {
    // 1) Start at t=0s: tier 0 fails -> tier 1 opens immediately with degraded notice.
    sup.start(Duration::from_secs(0));
    assert_eq!(sup.active_tier(), Some("wda-mjpeg"));
    assert_eq!(
        sup.run.notice,
        Some(PhoneStreamNotice::CameraPermissionDenied)
    );
    let tier1_h = handles.lock().unwrap()[0].1.clone();
    assert!(tier1_h.emit_frame());
    tier1_h.set_health(StreamHealth::Live);
    sup.tick(Duration::from_secs(1));
    assert!(sup.run.active.as_ref().unwrap().live);
    assert_eq!(sup.latest.count(), 1);

    // 2) Mode change applies in place without restarting tier 1.
    sup.set_mode(SurfaceMode::Peek, Duration::from_secs(2));
    assert_eq!(tier1_h.modes_seen(), vec![SurfaceMode::Peek]);
    assert!(!tier1_h.is_dropped());

    // 3) At t=15s: promotion probe fails -> tier 1 keeps streaming seamlessly.
    sup.tick(Duration::from_secs(15));
    assert_eq!(tier0_opens.load(Ordering::SeqCst), 2);
    assert_eq!(sup.active_tier(), Some("wda-mjpeg"));
    assert!(!tier1_h.is_dropped());
    assert!(tier1_h.emit_frame());
    assert_eq!(sup.latest.count(), 2);
    tier1_h
}

#[test]
fn supervisor_fault_fallback_promotion_retry_and_drop_stops_publishing() {
    let handles: TierHandles = Arc::default();
    let tier0_opens = Arc::new(AtomicUsize::new(0));
    let mut sup = TestSupervisor::new(
        vec!["cmio", "wda-mjpeg"],
        flaky_tier0_opener(handles.clone(), tier0_opens.clone()),
    );
    let tier1_h = fall_back_and_probe(&mut sup, &handles, &tier0_opens);

    // 4) At t=30s: second promotion probe opens tier 0 (Starting) while tier 1 stays live.
    sup.tick(Duration::from_secs(30));
    assert_eq!(tier0_opens.load(Ordering::SeqCst), 3);
    assert!(sup.run.probe.is_some());
    assert!(!tier1_h.is_dropped());
    let tier0_h = handles.lock().unwrap()[1].1.clone();

    // Tier 0 delivers a frame and goes Live -> promotion commits, tier 1 drops, notice clears.
    assert!(tier0_h.emit_frame());
    tier0_h.set_health(StreamHealth::Live);
    sup.tick(Duration::from_secs(31));
    assert_eq!(sup.active_tier(), Some("cmio"));
    assert!(sup.run.probe.is_none());
    assert_eq!(sup.run.notice, None);
    assert!(tier1_h.is_dropped());

    // Drop-stops-publishing invariant: dropped tier 1 cannot publish any further frames.
    let count_before = sup.latest.count();
    assert!(!tier1_h.emit_frame());
    assert_eq!(sup.latest.count(), count_before);

    // 5) Explicit retry drops current tier 0 and reopens tier 0 fresh.
    sup.retry(Duration::from_secs(32));
    assert!(tier0_h.is_dropped());
    assert!(!tier0_h.emit_frame());
    assert_eq!(tier0_opens.load(Ordering::SeqCst), 4);
    assert_eq!(sup.active_tier(), Some("cmio"));
}

#[test]
fn supervisor_set_mode_false_reopens_current_tier_and_all_tiers_failed_combines_notice() {
    let opens = Arc::new(AtomicUsize::new(0));
    let opens_in = opens;
    let handles: Arc<Mutex<Vec<Arc<FakeTransportHandle>>>> = Arc::default();
    let handles_in = handles.clone();

    let mut sup = TestSupervisor::new(
        vec!["cmio", "wda-mjpeg"],
        Box::new(move |tier, ctx| {
            if opens_in.fetch_add(1, Ordering::SeqCst) == 0 {
                let h = FakeTransportHandle::new(StreamHealth::Live, false, ctx.sink);
                handles_in.lock().unwrap().push(h.clone());
                return Ok(Box::new(FakeStreamTransport { handle: h }));
            }
            if tier == 0 {
                return Err(denied("denied"));
            }
            Err(StreamFault {
                notice: Some(PhoneStreamNotice::StreamUnavailable {
                    detail: "port 9100 refused".into(),
                    needs_camera: false,
                }),
                detail: "port 9100 refused".into(),
            })
        }),
    );

    sup.start(Duration::from_secs(0));
    assert_eq!(sup.active_tier(), Some("cmio"));

    // set_mode returns false -> reopens tier 0 -> fails (CameraDenied) ->
    // falls back to tier 1 -> fails (port 9100 refused) -> Unavailable with needs_camera=true.
    sup.set_mode(SurfaceMode::Peek, Duration::from_secs(1));
    assert!(handles.lock().unwrap()[0].is_dropped());
    assert!(sup.run.policy.is_unavailable());
    assert_eq!(
        sup.run.notice,
        Some(PhoneStreamNotice::StreamUnavailable {
            detail: "port 9100 refused".into(),
            needs_camera: true,
        })
    );
}

#[test]
fn status_reports_live_push_tier_and_starting_slots() {
    let mut sup = TestSupervisor::new(
        vec!["scrcpy", "poll"],
        Box::new(|_, ctx| {
            let h = FakeTransportHandle::new(StreamHealth::Starting, true, ctx.sink);
            Ok(Box::new(FakeStreamTransport { handle: h }))
        }),
    );
    sup.start(Duration::from_secs(0));
    assert!(sup.run.any_starting());
    let status = sup.run.status();
    assert_eq!(status.active_tier, Some("scrcpy"));
    assert!(!status.active_live);
    assert!(!status.unavailable);
}
