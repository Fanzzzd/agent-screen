//! Synchronous stream policy and transport state.

use crate::phone::stream::entry::SupervisorStatus;
use crate::phone::stream::slot::FrameSink;
use crate::phone::stream::tiers::{self, StreamHealth, StreamTransport};
use agent_screen_model::stream_policy::{TierAction, TierEvent, TierPolicy, TierState};
use std::time::Duration;

/// Which of the two transport places a slot fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// The transport currently delivering frames.
    Active,
    /// A higher tier being tried while the active one keeps streaming.
    Probe,
}

/// A transport the supervisor must open next.
pub(super) struct OpenRequest {
    pub(super) role: Role,
    pub(super) tier: usize,
    pub(super) generation: u64,
}

pub(super) struct TransportSlot {
    pub(super) tier_idx: usize,
    pub(super) tier_name: &'static str,
    pub(super) generation: u64,
    pub(super) transport: Option<Box<dyn StreamTransport>>,
    pub(super) sink: FrameSink,
    pub(super) live: bool,
}

impl TransportSlot {
    fn halt_and_take(&mut self) -> Option<Box<dyn StreamTransport>> {
        self.sink.halt();
        self.transport.take()
    }

    /// Halt the sink now and drop the transport on its own thread, since
    /// teardown may block on the device.
    pub(super) fn drop_background(mut self) {
        if let Some(transport) = self.halt_and_take() {
            std::thread::spawn(move || drop(transport));
        }
    }

    fn drop_inline(mut self) {
        drop(self.halt_and_take());
    }
}

impl Drop for TransportSlot {
    fn drop(&mut self) {
        if let Some(transport) = self.halt_and_take() {
            std::thread::spawn(move || drop(transport));
        }
    }
}

/// One route's tier state between supervisor rounds.
pub(super) struct TierRun {
    pub(super) policy: TierPolicy,
    pub(super) active: Option<TransportSlot>,
    pub(super) probe: Option<TransportSlot>,
    /// Drop transports on the calling thread (tests) instead of in the background.
    drop_inline: bool,
}

impl TierRun {
    pub(super) fn new(tier_count: usize) -> Self {
        Self {
            policy: TierPolicy::new(tier_count),
            active: None,
            probe: None,
            drop_inline: false,
        }
    }

    #[cfg(test)]
    pub(super) fn dropping_inline(mut self) -> Self {
        self.drop_inline = true;
        self
    }

    pub(super) fn discard(&self, slot: Option<TransportSlot>) {
        match slot {
            Some(slot) if self.drop_inline => slot.drop_inline(),
            Some(slot) => slot.drop_background(),
            None => {}
        }
    }

    pub(super) fn drop_active(&mut self) {
        let slot = self.active.take();
        self.discard(slot);
    }

    pub(super) fn drop_probe(&mut self) {
        let slot = self.probe.take();
        self.discard(slot);
    }

    pub(super) fn has_transport(&self) -> bool {
        self.active.is_some() || self.probe.is_some()
    }

    pub(super) fn reset(&mut self) {
        self.drop_active();
        self.drop_probe();
    }

    pub(super) fn step(&mut self, event: TierEvent, now: Duration) -> TierAction {
        self.policy.step(event, now)
    }

    pub(super) fn fault(&mut self, generation: u64, now: Duration) -> TierAction {
        self.step(TierEvent::Fault { generation }, now)
    }

    fn place(&mut self, role: Role, slot: TransportSlot) {
        match role {
            Role::Active => self.active = Some(slot),
            Role::Probe => self.probe = Some(slot),
        }
    }

    /// Install a transport reopened in place for a new surface mode; its
    /// health is polled on the next round.
    pub(super) fn reopened(&mut self, slot: TransportSlot) {
        self.active = Some(slot);
    }

    /// Install a freshly opened `slot` given its first health poll.
    pub(super) fn opened(
        &mut self,
        role: Role,
        mut slot: TransportSlot,
        health: &StreamHealth,
        now: Duration,
    ) -> TierAction {
        let generation = slot.generation;
        match health {
            StreamHealth::Live => {
                slot.live = true;
                self.place(role, slot);
                self.step(TierEvent::Live { generation }, now)
            }
            StreamHealth::Starting => {
                self.place(role, slot);
                TierAction::None
            }
            StreamHealth::Ended(_) => {
                self.discard(Some(slot));
                self.fault(generation, now)
            }
        }
    }

    /// Apply a health poll of the installed `role` transport.
    pub(super) fn polled(
        &mut self,
        role: Role,
        health: &StreamHealth,
        now: Duration,
    ) -> TierAction {
        let slot = match role {
            Role::Active => self.active.as_mut(),
            Role::Probe => self.probe.as_mut(),
        };
        let Some(slot) = slot else {
            return TierAction::None;
        };
        let generation = slot.generation;
        match health {
            StreamHealth::Starting => {
                if role == Role::Active {
                    slot.live = false;
                }
                TierAction::None
            }
            StreamHealth::Live => {
                let was_live = std::mem::replace(&mut slot.live, true);
                match role {
                    Role::Active if was_live => TierAction::None,
                    Role::Active | Role::Probe => self.step(TierEvent::Live { generation }, now),
                }
            }
            StreamHealth::Ended(_) => {
                match role {
                    Role::Active => self.drop_active(),
                    Role::Probe => self.drop_probe(),
                }
                self.fault(generation, now)
            }
        }
    }

    /// The probe refused a surface-mode change: drop it and count it as a
    /// fault unless an action is already pending.
    pub(super) fn probe_refused_mode(&mut self, pending: TierAction, now: Duration) -> TierAction {
        let Some(generation) = self.probe.as_ref().map(|s| s.generation) else {
            return pending;
        };
        self.drop_probe();
        if pending == TierAction::None {
            self.step(TierEvent::Fault { generation }, now)
        } else {
            pending
        }
    }

    /// Drive the policy's timers (15 s promotion, unavailable retry), or
    /// start it if it is idle and the route has tiers.
    pub(super) fn timer_action(&mut self, has_tiers: bool, now: Duration) -> TierAction {
        let event = if self.policy.state() == TierState::Idle && has_tiers {
            TierEvent::Start
        } else {
            TierEvent::Tick
        };
        self.step(event, now)
    }

    /// Carry out `action`. Returns the transport to open next, if any; the
    /// caller opens it and reports back through [`Self::opened`] or
    /// [`Self::fault`].
    pub(super) fn settle(&mut self, action: TierAction) -> Option<OpenRequest> {
        match action {
            TierAction::None => None,
            TierAction::Open { tier, generation } => {
                self.drop_active();
                self.drop_probe();
                Some(OpenRequest {
                    role: Role::Active,
                    tier,
                    generation,
                })
            }
            TierAction::Promote { tier, generation } => {
                self.drop_probe();
                Some(OpenRequest {
                    role: Role::Probe,
                    tier,
                    generation,
                })
            }
            TierAction::CommitPromotion { .. } => {
                self.drop_active();
                self.active = self.probe.take();
                None
            }
            TierAction::DropActiveKeepProbe { .. } => {
                self.drop_active();
                self.active = self.probe.take();
                None
            }
            TierAction::Unavailable { .. } => {
                self.drop_active();
                self.drop_probe();
                None
            }
        }
    }

    pub(super) fn any_starting(&self) -> bool {
        self.active.as_ref().is_some_and(|s| !s.live)
            || self.probe.as_ref().is_some_and(|s| !s.live)
    }

    pub(super) fn status(&self) -> SupervisorStatus {
        SupervisorStatus {
            active_tier: self.active.as_ref().map(|s| s.tier_name),
            active_live: self
                .active
                .as_ref()
                .is_some_and(|s| s.live && tiers::is_push_tier(s.tier_name)),
            unavailable: self.policy.is_unavailable(),
        }
    }
}
