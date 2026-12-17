//! Self-activation watches and keyboard delivery. Times share a monotonic origin.
#![forbid(unsafe_code)]

use crate::autonomy::{FLAG_COMMAND, FLAG_CONTROL, stop_chord};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::{collections::VecDeque, sync::Arc};
use core::time::Duration;

mod events;
mod replay;
#[cfg(test)]
mod tests;

pub const MAX_HOLD: Duration = Duration::from_secs(2);
pub const ECHO_TIMEOUT: Duration = Duration::from_millis(100);
const QUARANTINE: Duration = Duration::from_secs(2);
const ARMED_FOR: Duration = Duration::from_secs(3);
const MAX_EVENTS: usize = 512;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct ArmGen(pub u64);
type Generation = (i32, ArmGen);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressId(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub code: u16,
    pub modifier: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Down,
    Repeat,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    Switch,
    Stop,
}

pub fn shortcut(code: u16, flags: u64) -> Option<Shortcut> {
    if stop_chord(code, flags) {
        Some(Shortcut::Stop)
    } else if flags & FLAG_COMMAND != 0 && (code == 48 || code == 49 && flags & FLAG_CONTROL == 0) {
        Some(Shortcut::Switch)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Armed,
    Holding,
    Verifying,
    Draining,
    Tail,
}

pub type Role = (String, Option<String>);

#[derive(Clone, Debug)]
pub struct Watch {
    pub id: Generation,
    pub existed: Arc<Vec<u32>>,
    pub armed_at: Duration,
    pub user_acted: u64,
    pub epoch: (u64, u64),
    pub user: i32,
    pub window: u32,
    pub activations: u64,
    pub source: String,
    pub role: Option<Role>,
}

#[derive(Clone, Copy)]
pub struct Context {
    pub now: Duration,
    pub epoch: Option<(u64, u64)>,
    pub front: Option<i32>,
    pub previous: i32,
    pub activations: u64,
    pub user_acted: u64,
}

impl Watch {
    pub fn verify_keys(
        &self,
        ctx: Context,
        front: Option<i32>,
        focused: Option<i32>,
        window: Option<u32>,
        role: Option<&Role>,
        source: Option<&str>,
    ) -> Result<(), &'static str> {
        if !self.returned(ctx) {
            return Err("activation changed during AX");
        }
        if front != Some(self.user) {
            return Err("WindowServer front changed");
        }
        if focused != Some(self.user) {
            return Err("AX focused app changed");
        }
        if window != Some(self.window) {
            return Err("AX window changed or missing");
        }
        if self.role.is_some() && self.role.as_ref() != role {
            return Err("AX role changed");
        }
        if source != Some(self.source.as_str()) {
            return Err("input source changed");
        }
        Ok(())
    }

    pub fn returned(&self, ctx: Context) -> bool {
        ctx.epoch == Some(self.epoch)
            && ctx.front == Some(self.user)
            && ctx.previous == self.id.0
            && ctx.activations == self.activations + 2
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Pass,
    Drop,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mouse {
    Down(i64, u32),
    Drag(i64),
    Up(i64),
    Scroll,
}

#[derive(Default)]
pub struct Stats {
    pub armed: u64,
    pub held: u64,
    pub replayed: u64,
    pub rejected: u64,
    pub quarantined: u64,
    pub discarded_keys: u64,
    pub suppressed_clicks: u64,
    pub suppressed_scrolls: u64,
    pub cancelled: u64,
    pub tap_broken: u64,
    pub last_end_reason: Option<&'static str>,
}

struct QueuedKey<E> {
    key: Key,
    press: Option<PressId>,
    edge: Edge,
    event: E,
}

struct HoldSession<E> {
    watch: Watch,
    deadline: Duration,
    aborted: bool,
    saw_user_click: bool,
    open: Vec<(Key, PressId)>,
    batch: VecDeque<QueuedKey<E>>,
    post_close_live: VecDeque<QueuedKey<E>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Pending,
    Accepted,
    Rejected,
}

struct InFlight<E> {
    seq: u32,
    item: QueuedKey<E>,
    outcome: Outcome,
}

struct QuarantinedPress<E> {
    seq: u32,
    press: Option<PressId>,
    buffered_up: Option<E>,
}

struct StopChordGrace {
    until: Duration,
    consume: bool,
}

pub enum Release<E> {
    Route(Option<i32>, E),
    Synthesize(i32, Key),
}

pub struct TopState<E> {
    watches: Vec<Watch>,
    active_workers: Vec<Generation>,
    cancelled_gens: Vec<(Generation, Duration)>,
    last_key_target: Option<(i32, u64, Duration)>,
    down_keys: Vec<(Key, i32)>,
    hold: Option<HoldSession<E>>,
    closing: Option<Phase>,
    next_press_id: u64,
    last_seq: u32,
    in_flight: Option<InFlight<E>>,
    suppressed: Vec<(Key, PressId)>,
    accepted: Vec<(Key, PressId, i32)>,
    suppressed_buttons: Vec<(i64, PressId)>,
    quarantined: Vec<QuarantinedPress<E>>,
    quarantine_until: Option<Duration>,
    grace: Option<StopChordGrace>,
    pub releases: Vec<Release<E>>,
    pub stats: Stats,
}

impl<E> Default for TopState<E> {
    fn default() -> Self {
        Self {
            watches: Vec::new(),
            active_workers: Vec::new(),
            cancelled_gens: Vec::new(),
            last_key_target: None,
            down_keys: Vec::new(),
            hold: None,
            closing: None,
            next_press_id: 0,
            last_seq: 0,
            in_flight: None,
            suppressed: Vec::new(),
            accepted: Vec::new(),
            suppressed_buttons: Vec::new(),
            quarantined: Vec::new(),
            quarantine_until: None,
            grace: None,
            releases: Vec::new(),
            stats: Stats::default(),
        }
    }
}

impl<E> TopState<E> {
    pub fn phase(&self) -> Phase {
        if self.hold.is_some() {
            self.closing.unwrap_or(Phase::Holding)
        } else if !self.watches.is_empty() {
            Phase::Armed
        } else if self.needs_tail() {
            Phase::Tail
        } else {
            Phase::Idle
        }
    }

    pub fn tail_counts(&self) -> [usize; 6] {
        let mods = self.suppressed.iter().filter(|(k, _)| k.modifier).count();
        let accepted_mods = self.accepted.iter().filter(|(k, ..)| k.modifier).count();
        [
            self.suppressed.len() - mods,
            mods,
            self.suppressed_buttons.len(),
            self.accepted.len() - accepted_mods,
            accepted_mods,
            self.quarantined.len(),
        ]
    }

    fn needs_tail(&self) -> bool {
        !self.suppressed.is_empty()
            || !self.accepted.is_empty()
            || !self.suppressed_buttons.is_empty()
            || self.quarantine_until.is_some()
            || self.grace.is_some()
    }

    fn press(&mut self) -> PressId {
        self.next_press_id += 1;
        PressId(self.next_press_id)
    }

    pub fn reusable(&self, pid: i32, existed: &[u32], ctx: Context) -> bool {
        self.hold.is_none()
            && self.latest(pid).is_some_and(|w| {
                ctx.now < w.armed_at + Duration::from_millis(100)
                    && Some(w.epoch) == ctx.epoch
                    && Some(w.user) == ctx.front
                    && w.activations == ctx.activations
                    && w.user_acted == ctx.user_acted
                    && w.existed.as_slice() == existed
                    && !self.user_switched(w.id)
            })
    }

    pub fn arm(&mut self, watch: Watch, ctx: Context) -> bool {
        if self.last_seq == u32::MAX
            || ctx.epoch != Some(watch.epoch)
            || ctx.front != Some(watch.user)
            || ctx.activations != watch.activations
            || watch.user == watch.id.0
            || watch.window == 0
            || ctx.now >= watch.armed_at + ARMED_FOR
            || self.user_switched(watch.id)
        {
            return false;
        }
        if self.reusable(watch.id.0, &watch.existed, ctx) {
            return false;
        }
        let mut same_pid = self
            .watches
            .iter()
            .enumerate()
            .filter(|(_, w)| w.id.0 == watch.id.0);
        if let Some((first, _)) = same_pid.next()
            && same_pid.count() >= 15
        {
            self.watches.remove(first);
        }
        self.watches.push(watch);
        self.stats.armed += 1;
        true
    }

    fn trigger(&mut self, id: Generation, previous: Option<i32>, ctx: Context) -> bool {
        if let Some(h) = &self.hold {
            return h.watch.id == id;
        }
        let Some(w) = self.watches.iter().find(|w| w.id == id) else {
            return false;
        };
        if self.user_switched(id)
            || ctx.now >= w.armed_at + ARMED_FOR
            || ctx.epoch != Some(w.epoch)
            || previous.is_some_and(|p| p != w.user)
            || !(ctx.front == Some(w.user) && ctx.activations == w.activations
                || ctx.front == Some(id.0) && ctx.activations == w.activations + 1)
            || self.last_key_target.is_some_and(|(pid, activations, at)| {
                pid != w.user
                    && activations == w.activations
                    && ctx.now < at + Duration::from_secs(5)
            })
        {
            return false;
        }
        self.hold = Some(HoldSession {
            watch: w.clone(),
            deadline: ctx.now + MAX_HOLD,
            aborted: false,
            saw_user_click: false,
            batch: VecDeque::new(),
            post_close_live: VecDeque::new(),
            open: Vec::new(),
        });
        true
    }

    pub fn activated(&mut self, id: Generation, previous: i32, ctx: Context) {
        if let Some(h) = &self.hold
            && h.watch.id == id
        {
            if previous != h.watch.user || ctx.epoch != Some(h.watch.epoch) {
                self.abort("focus mismatch");
            }
        } else if !self.trigger(id, Some(previous), ctx) && self.hold.is_none() {
            self.watches.retain(|w| w.id != id);
        }
    }

    pub fn register_worker(&mut self, id: Generation) {
        self.active_workers.push(id);
    }
    pub fn user_switched(&self, id: Generation) -> bool {
        self.cancelled_gens.iter().any(|(g, _)| *g == id)
    }

    pub fn give_back_ended(&mut self, id: Generation) {
        self.active_workers.retain(|g| *g != id);
        let keep = |g: Generation| g.0 != id.0 || g.1 > id.1;
        self.watches.retain(|w| keep(w.id));
        self.cancelled_gens
            .retain(|(g, _)| keep(*g) || self.active_workers.contains(g));
        if self.phase() == Phase::Holding
            && self
                .hold
                .as_ref()
                .is_some_and(|h| !keep(h.watch.id) && !self.active_workers.contains(&h.watch.id))
        {
            self.closing = Some(Phase::Verifying);
        }
    }

    pub fn cancel(&mut self, reason: &'static str) {
        for id in self
            .watches
            .iter()
            .map(|w| w.id)
            .chain(self.hold.iter().map(|h| h.watch.id))
            .chain(self.active_workers.iter().copied())
        {
            if !self.cancelled_gens.iter().any(|(g, _)| *g == id) {
                let end = self.watches.iter().find(|w| w.id == id).map_or_else(
                    || self.hold.as_ref().map_or(Duration::ZERO, |h| h.deadline),
                    |w| w.armed_at + ARMED_FOR,
                );
                self.cancelled_gens.push((id, end));
                self.stats.cancelled += 1;
            }
        }
        self.watches.clear();
        self.abort(reason);
    }

    pub fn abort(&mut self, reason: &'static str) {
        self.watches.clear();
        self.abort_current(reason);
    }

    fn abort_current(&mut self, reason: &'static str) {
        if let Some(h) = &mut self.hold {
            if !h.aborted {
                self.stats.last_end_reason = Some(reason);
            }
            h.aborted = true;
            if self.in_flight.is_none() {
                self.discard_remaining();
                self.end();
            }
        }
    }

    pub fn shortcut(
        &mut self,
        chord: Shortcut,
        hid: bool,
        registered: bool,
        now: Duration,
    ) -> Action {
        let consume = self.hold.is_some()
            || registered
            || self
                .grace
                .as_ref()
                .is_some_and(|g| g.until > now && g.consume);
        if chord == Shortcut::Stop {
            self.grace = (hid && self.phase() != Phase::Idle).then_some(StopChordGrace {
                until: now + Duration::from_millis(100),
                consume,
            });
        }
        self.cancel("shortcut");
        if chord == Shortcut::Stop && consume && !hid {
            Action::Stop
        } else {
            Action::Pass
        }
    }

    pub fn next_deadline(&self) -> Option<Duration> {
        self.watches
            .iter()
            .map(|w| w.armed_at + ARMED_FOR)
            .chain(self.hold.iter().filter(|h| !h.aborted).map(|h| h.deadline))
            .chain(self.quarantine_until)
            .chain(self.grace.iter().map(|g| g.until))
            .chain(
                self.cancelled_gens
                    .iter()
                    .filter(|(id, _)| !self.active_workers.contains(id))
                    .map(|(_, t)| *t),
            )
            .min()
    }

    pub fn expire(&mut self, now: Duration) -> bool {
        let changed = self.next_deadline().is_some_and(|at| at <= now);
        self.watches.retain(|w| now < w.armed_at + ARMED_FOR);
        self.cancelled_gens
            .retain(|(id, t)| now < *t || self.active_workers.contains(id));
        if self.grace.as_ref().is_some_and(|g| now >= g.until) {
            self.grace = None;
        }
        if self.quarantine_until.is_some_and(|t| now >= t) {
            self.quarantined.clear();
            self.quarantine_until = None;
        }
        if self
            .hold
            .as_ref()
            .is_some_and(|h| !h.aborted && now >= h.deadline)
        {
            self.abort_current("deadline");
        }
        if self.phase() == Phase::Idle
            && (!self.down_keys.is_empty() || self.last_key_target.is_some())
        {
            self.down_keys.clear();
            self.last_key_target = None;
            return true;
        }
        changed
    }
}
