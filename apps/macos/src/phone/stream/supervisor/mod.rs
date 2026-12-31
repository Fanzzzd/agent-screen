//! One async supervisor per wanted phone: each round it reads the phone's
//! entry, polls its transports off the main thread, feeds the results to
//! [`TierRun`], opens whatever tier the policy asks for, and publishes the
//! outcome back onto the entry.

mod run;
#[cfg(test)]
mod tests;

use super::entry::{Snapshot, SupervisorStatus, ValidCheck};
use super::slot::FrameSink;
use super::streams::PhoneStreams;
use super::tiers::{self, StreamCtx, StreamFault, StreamHealth, StreamTier, SurfaceMode};
use agent_screen_model::phone::{PhoneId, PhoneRoute};
use agent_screen_model::stream_policy::{TierAction, TierEvent, TierState};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{AsyncApp, Context, WeakEntity};
use run::{Role, TierRun, TransportSlot};
use std::pin::pin;
use std::time::{Duration, Instant};

const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(40);
const LIVE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const UNAVAILABLE_WAIT_INTERVAL: Duration = Duration::from_millis(500);

/// How a round ends.
enum Flow {
    /// Publish status and sleep until the next round.
    Next,
    /// The entry changed under an open: start the round over at once.
    Restart,
    /// The entry is gone or owned by a newer supervisor.
    Exit,
}

/// Start the supervisor for phone `id` as `generation`. It exits on its own
/// once the entry is dropped or handed to a newer generation.
pub(super) fn spawn(
    id: PhoneId,
    generation: u64,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    signal_rx: mpsc::UnboundedReceiver<()>,
    cx: &mut Context<PhoneStreams>,
) {
    cx.spawn(async move |this, cx| {
        let supervisor = Supervisor {
            this,
            id,
            generation,
            wake_tx,
            started_at: Instant::now(),
            run: TierRun::new(0),
            route: None,
            mode: SurfaceMode::Peek,
            seen_recovery_seq: None,
            was_unavailable: false,
        };
        supervisor.drive(signal_rx, cx).await;
    })
    .detach();
}

struct Supervisor {
    this: WeakEntity<PhoneStreams>,
    id: PhoneId,
    generation: u64,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    started_at: Instant,
    run: TierRun,
    route: Option<PhoneRoute>,
    mode: SurfaceMode,
    seen_recovery_seq: Option<u64>,
    was_unavailable: bool,
}

impl Supervisor {
    fn now(&self) -> Duration {
        self.started_at.elapsed()
    }

    async fn drive(mut self, mut signal_rx: mpsc::UnboundedReceiver<()>, cx: &mut AsyncApp) {
        loop {
            let snapshot = self
                .this
                .read_with(cx, |streams, _| {
                    streams
                        .entry(&self.id)
                        .and_then(|e| e.snapshot(self.generation))
                })
                .ok()
                .flatten();
            let Some(snap) = snapshot else {
                break;
            };
            if !snap.info.available {
                self.idle_while_unavailable(cx);
                wait_for_signal_or_timer(&mut signal_rx, UNAVAILABLE_WAIT_INTERVAL, cx).await;
                continue;
            }
            match self.round(&snap, cx).await {
                Flow::Exit => break,
                Flow::Restart => continue,
                Flow::Next => {}
            }
            match self.stale_flow(&snap, cx) {
                Some(Flow::Exit) => break,
                Some(Flow::Restart) => continue,
                Some(Flow::Next) | None => {}
            }
            if !self.publish(self.run.status(), cx) {
                break;
            }
            let sleep = if self.run.any_starting() {
                STARTING_POLL_INTERVAL
            } else {
                LIVE_POLL_INTERVAL
            };
            wait_for_signal_or_timer(&mut signal_rx, sleep, cx).await;
        }
        self.run.reset();
    }

    /// Stop streaming while the phone is unavailable.
    fn idle_while_unavailable(&mut self, cx: &mut AsyncApp) {
        self.was_unavailable = true;
        if !self.run.has_transport() && self.run.policy.state() == TierState::Idle {
            return;
        }
        self.run.reset();
        let now = self.now();
        self.run.step(TierEvent::Stop, now);
        let cleared = SupervisorStatus {
            active_tier: None,
            active_live: false,
            unavailable: false,
        };
        // A lost entry ends the supervisor at the next round's snapshot.
        self.publish(cleared, cx);
    }

    /// Decide this round's first policy action, then carry it out.
    async fn round(&mut self, snap: &Snapshot, cx: &mut AsyncApp) -> Flow {
        let route = snap.info.route;
        let route_tiers = tiers::tiers(route);
        let now = self.now();
        let pending = if self.route != Some(route) {
            self.route = Some(route);
            self.run = TierRun::new(route_tiers.len());
            self.mode = snap.mode;
            self.was_unavailable = false;
            self.seen_recovery_seq = Some(snap.recovery_seq);
            self.run.step(TierEvent::Start, now)
        } else if self.was_unavailable
            || self
                .seen_recovery_seq
                .is_some_and(|prev| prev != snap.recovery_seq)
        {
            self.was_unavailable = false;
            self.seen_recovery_seq = Some(snap.recovery_seq);
            self.mode = snap.mode;
            self.run.reset();
            self.run.step(TierEvent::Retry, now)
        } else {
            self.seen_recovery_seq = Some(snap.recovery_seq);
            match self.observe(snap, route_tiers, cx).await {
                Ok(pending) => pending,
                Err(flow) => return flow,
            }
        };
        self.execute(pending, snap, route_tiers, cx).await
    }

    /// Apply a surface-mode change, then poll the active and probe
    /// transports and the policy timers until one yields an action.
    async fn observe(
        &mut self,
        snap: &Snapshot,
        route_tiers: &[StreamTier],
        cx: &mut AsyncApp,
    ) -> Result<TierAction, Flow> {
        let mut pending = TierAction::None;
        if snap.mode != self.mode {
            pending = self.change_mode(snap, route_tiers, cx).await?;
        }
        for role in [Role::Active, Role::Probe] {
            if pending != TierAction::None {
                break;
            }
            let slot = match role {
                Role::Active => self.run.active.as_mut(),
                Role::Probe => self.run.probe.as_mut(),
            };
            if let Some(slot) = slot {
                let tier_name = slot.tier_name;
                let health = poll_health(slot, cx).await;
                if let Some(flow) = self.stale_flow(snap, cx) {
                    return Err(flow);
                }
                self.log_ended(role, tier_name, &health, "ended");
                pending = self.run.polled(role, &health, self.now());
            }
        }
        if pending == TierAction::None {
            pending = self.run.timer_action(!route_tiers.is_empty(), self.now());
        }
        Ok(pending)
    }

    /// Switch both transports to `snap.mode` in place, reopening the active
    /// tier if it cannot switch.
    async fn change_mode(
        &mut self,
        snap: &Snapshot,
        route_tiers: &[StreamTier],
        cx: &mut AsyncApp,
    ) -> Result<TierAction, Flow> {
        self.mode = snap.mode;
        let mut pending = TierAction::None;

        if let Some(slot) = self.run.active.as_mut() {
            let (tier_idx, generation) = (slot.tier_idx, slot.generation);
            let ok = apply_set_mode(slot, self.mode, cx).await;
            if let Some(flow) = self.stale_flow(snap, cx) {
                return Err(flow);
            }
            if !ok {
                // The transport asked to reopen for the new mode.
                self.run.drop_active();
                if let Some(tier) = route_tiers.get(tier_idx).copied() {
                    let opened = self.open(tier, snap, cx).await;
                    if let Some(flow) = self.stale_flow(snap, cx) {
                        if let Ok(opened) = opened {
                            opened.discard();
                        }
                        return Err(flow);
                    }
                    match opened {
                        Ok(sink_and_transport) => {
                            let slot =
                                sink_and_transport.into_slot(tier_idx, tier.name, generation);
                            self.run.reopened(slot);
                        }
                        Err(fault) => {
                            tracing::debug!(
                                "phone stream {}: tier {} reopen fault: {}",
                                self.id,
                                tier.name,
                                fault.detail
                            );
                            pending = self.run.fault(generation, self.now());
                        }
                    }
                }
            }
        }

        if let Some(slot) = self.run.probe.as_mut() {
            let ok = apply_set_mode(slot, self.mode, cx).await;
            if let Some(flow) = self.stale_flow(snap, cx) {
                return Err(flow);
            }
            if !ok {
                pending = self.run.probe_refused_mode(pending, self.now());
            }
        }
        Ok(pending)
    }

    /// Carry out policy actions, opening tier after tier without sleeping
    /// when several fail in a row.
    async fn execute(
        &mut self,
        mut pending: TierAction,
        snap: &Snapshot,
        route_tiers: &[StreamTier],
        cx: &mut AsyncApp,
    ) -> Flow {
        for _ in 0..route_tiers.len().saturating_add(3) {
            let Some(req) = self.run.settle(pending) else {
                break;
            };
            let Some(tier) = route_tiers.get(req.tier).copied() else {
                break;
            };
            if let Some(flow) = self.stale_flow(snap, cx) {
                return flow;
            }
            let opened = self.open(tier, snap, cx).await;
            if let Some(flow) = self.stale_flow(snap, cx) {
                if let Ok(opened) = opened {
                    opened.discard();
                }
                return flow;
            }
            pending = match opened {
                Ok(opened) => {
                    let mut slot = opened.into_slot(req.tier, tier.name, req.generation);
                    let health = poll_health(&mut slot, cx).await;
                    self.log_ended(req.role, tier.name, &health, "ended immediately after open");
                    self.run.opened(req.role, slot, &health, self.now())
                }
                Err(fault) => {
                    tracing::debug!(
                        "phone stream {}: {} {} open fault: {}",
                        self.id,
                        role_label(req.role),
                        tier.name,
                        fault.detail
                    );
                    self.run.fault(req.generation, self.now())
                }
            };
        }
        Flow::Next
    }

    fn log_ended(&self, role: Role, tier_name: &str, health: &StreamHealth, what: &str) {
        if let StreamHealth::Ended(fault) = health {
            tracing::debug!(
                "phone stream {}: {} {tier_name} {what}: {}",
                self.id,
                role_label(role),
                fault.detail
            );
        }
    }

    /// Open `tier` off the main thread with a fresh sink for this round's epoch.
    async fn open(
        &self,
        tier: StreamTier,
        snap: &Snapshot,
        cx: &mut AsyncApp,
    ) -> Result<Opened, StreamFault> {
        let info = snap.info.clone();
        let mode = self.mode;
        let sink = FrameSink::new(
            snap.latest.clone(),
            snap.expected_epoch,
            self.wake_tx.clone(),
            self.id.clone(),
        );
        let sink_handle = sink.clone();
        let open_fn = tier.open;
        let res = cx
            .background_executor()
            .spawn(async move {
                if sink.is_halted() {
                    return Err(StreamFault::plain("stream invalidated before open"));
                }
                (open_fn)(&info, StreamCtx { sink, mode })
            })
            .await;
        match res {
            Ok(transport) => Ok(Opened {
                transport,
                sink: sink_handle,
            }),
            Err(fault) => {
                sink_handle.halt();
                Err(fault)
            }
        }
    }

    fn stale_flow(&self, snap: &Snapshot, cx: &mut AsyncApp) -> Option<Flow> {
        match self.validity(snap, cx) {
            ValidCheck::Valid => None,
            ValidCheck::Changed => Some(Flow::Restart),
            ValidCheck::Gone => Some(Flow::Exit),
        }
    }

    fn validity(&self, snap: &Snapshot, cx: &mut AsyncApp) -> ValidCheck {
        self.this
            .read_with(cx, |streams, _| match streams.entry(&self.id) {
                Some(entry) => {
                    entry.validity(self.generation, snap.expected_epoch, snap.info.route)
                }
                None => ValidCheck::Gone,
            })
            .unwrap_or(ValidCheck::Gone)
    }

    /// Publish `status` onto the entry. Returns `false` if this supervisor
    /// generation is no longer active.
    fn publish(&self, status: SupervisorStatus, cx: &mut AsyncApp) -> bool {
        self.this
            .update(cx, |streams, _| {
                streams
                    .entry_mut(&self.id)
                    .is_some_and(|entry| entry.apply_status(self.generation, status))
            })
            .unwrap_or(false)
    }
}

/// A transport that opened, before it is placed in a slot.
struct Opened {
    transport: Box<dyn tiers::StreamTransport>,
    sink: FrameSink,
}

impl Opened {
    fn into_slot(self, tier_idx: usize, tier_name: &'static str, generation: u64) -> TransportSlot {
        TransportSlot {
            tier_idx,
            tier_name,
            generation,
            transport: Some(self.transport),
            sink: self.sink,
            live: false,
        }
    }

    /// Stop publishing now and drop the transport on its own thread.
    fn discard(self) {
        self.sink.halt();
        let transport = self.transport;
        std::thread::spawn(move || drop(transport));
    }
}

fn role_label(role: Role) -> &'static str {
    match role {
        Role::Active => "tier",
        Role::Probe => "promotion probe",
    }
}

async fn poll_health(slot: &mut TransportSlot, cx: &mut AsyncApp) -> StreamHealth {
    let Some(mut transport) = slot.transport.take() else {
        return StreamHealth::Ended(StreamFault {
            detail: "stream transport missing".into(),
        });
    };
    let (transport, health) = cx
        .background_executor()
        .spawn(async move {
            let health = transport.health();
            (transport, health)
        })
        .await;
    slot.transport = Some(transport);
    health
}

async fn apply_set_mode(slot: &mut TransportSlot, mode: SurfaceMode, cx: &mut AsyncApp) -> bool {
    let Some(mut transport) = slot.transport.take() else {
        return false;
    };
    let (transport, ok) = cx
        .background_executor()
        .spawn(async move {
            let ok = transport.set_mode(mode);
            (transport, ok)
        })
        .await;
    slot.transport = Some(transport);
    ok
}

async fn wait_for_signal_or_timer(
    signal_rx: &mut mpsc::UnboundedReceiver<()>,
    dur: Duration,
    cx: &mut AsyncApp,
) {
    let timer = pin!(cx.background_executor().timer(dur));
    let sig = pin!(signal_rx.next());
    // Either a wake signal or the timer ends the wait; which one does not matter.
    futures::future::select(sig, timer).await;
    while signal_rx.try_recv().is_ok() {}
}
