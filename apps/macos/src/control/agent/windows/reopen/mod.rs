//! Tracks reopened windows and the user’s claim to them.

use super::super::access::request::same_lifetime_in;
use super::super::launch::watch::user_acted_in;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, cg, windows};
use crate::model::{DisplayId, WindowTarget};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

struct ReopenWatch {
    pid: i32,
    started_at: Instant,
    user_took: bool,
}

#[derive(Clone, Copy)]
struct ReopenEntry {
    token: u64,
    pid: i32,
    started_at: Instant,
    user_took: bool,
}

#[derive(Default)]
struct ReopenState {
    next_token: u64,
    watches: std::collections::HashMap<u64, ReopenWatch>,
    windows: std::collections::HashMap<u32, ReopenEntry>,
    /// Count of explicit Hand Overs currently in flight per window ID so an
    /// older reopen rollback never moves a window during a newer Hand Over (#413).
    in_flight_handover: std::collections::HashMap<u32, usize>,
    /// Timestamped window IDs clicked while at least one reopen watch or
    /// reopened window was active, resolved off the main thread under
    /// `REOPEN_CLICK_RESOLVE` so concurrent checks never bypass pending clicks
    /// and older clicks never latch newer watches (#413).
    pending_clicks: Vec<(Instant, u32)>,
}

impl ReopenState {
    fn begin_watch(&mut self, pid: i32, started_at: Instant) -> u64 {
        self.next_token += 1;
        let id = self.next_token;
        self.watches.insert(
            id,
            ReopenWatch {
                pid,
                started_at,
                user_took: false,
            },
        );
        id
    }

    fn note_pid_activated(&mut self, pid: i32) {
        for w in self.watches.values_mut() {
            if w.pid == pid {
                w.user_took = true;
            }
        }
        for e in self.windows.values_mut() {
            if e.pid == pid {
                e.user_took = true;
            }
        }
    }

    fn note_pid_clicked_at(&mut self, pid: i32, at: Instant) {
        for w in self.watches.values_mut() {
            if w.pid == pid && w.started_at <= at {
                w.user_took = true;
            }
        }
        for e in self.windows.values_mut() {
            if e.pid == pid && e.started_at <= at {
                e.user_took = true;
            }
        }
    }

    fn note_user_input(&mut self, towards: crate::mac::catch::Towards, at: Instant) {
        if self.watches.is_empty() && self.windows.is_empty() {
            return;
        }
        match towards {
            crate::mac::catch::Towards::App(pid) => self.note_pid_clicked_at(pid, at),
            crate::mac::catch::Towards::Window(wid, front) => {
                if let Some(entry) = self.windows.get_mut(&wid)
                    && entry.started_at <= at
                {
                    entry.user_took = true;
                }
                if let Some(pid) = front {
                    self.note_pid_clicked_at(pid, at);
                }
                let has_unlatched = self.watches.values().any(|w| !w.user_took)
                    || self.windows.values().any(|e| !e.user_took);
                if has_unlatched && self.pending_clicks.len() < 256 {
                    if let Some(existing) = self.pending_clicks.iter_mut().find(|(_, w)| *w == wid)
                    {
                        existing.0 = existing.0.max(at);
                    } else {
                        self.pending_clicks.push((at, wid));
                    }
                }
            }
            crate::mac::catch::Towards::Unknown => {}
        }
    }

    fn apply_resolved_clicks(&mut self, clicks: &[(Instant, i32)]) {
        for &(at, pid) in clicks {
            self.note_pid_clicked_at(pid, at);
        }
    }

    fn promote_watch(
        &mut self,
        watch_id: u64,
        target: WindowTarget,
        prune: Option<(&std::collections::HashSet<u32>, u64)>,
    ) -> Option<u64> {
        let watch = self.watches.remove(&watch_id)?;
        if watch.user_took || watch.pid != target.pid {
            return None;
        }
        if let Some((live, prune_before_token)) = prune {
            // Only prune entries whose token existed BEFORE the CG snapshot
            // started, so a concurrent promotion cannot be deleted by an older
            // snapshot (#413).
            self.windows.retain(|wid, entry| {
                *wid == target.window_id || entry.token > prune_before_token || live.contains(wid)
            });
        }
        self.next_token += 1;
        let token = self.next_token;
        self.windows.insert(
            target.window_id,
            ReopenEntry {
                token,
                pid: target.pid,
                started_at: watch.started_at,
                user_took: false,
            },
        );
        Some(token)
    }

    /// Read-only lookup: never deletes an entry owned by a different PID so a
    /// stale guard holding a recycled window ID cannot erase a newer window's
    /// valid token (#413).
    fn token_for(&self, target: WindowTarget) -> Option<u64> {
        self.windows
            .get(&target.window_id)
            .filter(|e| e.pid == target.pid)
            .map(|e| e.token)
    }

    fn handover_in_flight(&self, window: u32) -> bool {
        self.in_flight_handover.get(&window).copied().unwrap_or(0) > 0
    }

    fn forget(&mut self, window: u32) {
        self.windows.remove(&window);
        if self.watches.is_empty() && self.windows.is_empty() {
            self.pending_clicks.clear();
        }
    }

    fn forget_for_pid(&mut self, target: WindowTarget) {
        if self
            .windows
            .get(&target.window_id)
            .is_some_and(|e| e.pid == target.pid)
        {
            self.forget(target.window_id);
        }
    }

    fn forget_if_token(&mut self, target: WindowTarget, token: u64) {
        if self
            .windows
            .get(&target.window_id)
            .is_some_and(|e| e.pid == target.pid && e.token == token)
        {
            self.forget(target.window_id);
        }
    }
}

/// Active windowless-reopen watches and reopened windows (#413).
/// User activation and input events permanently latch `user_took = true` so
/// neither transient activation nor `USER_INPUT` pruning can lose user intent.
static REOPEN: std::sync::LazyLock<std::sync::Mutex<ReopenState>> =
    std::sync::LazyLock::new(Default::default);

/// Serializes off-thread resolution of `pending_clicks` so a concurrent move
/// cannot observe an empty queue while an earlier resolver is still looking up
/// window owners (#413).
static REOPEN_CLICK_RESOLVE: std::sync::LazyLock<std::sync::Mutex<()>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) struct ReopenHandoverGuard {
    window: u32,
}

impl Drop for ReopenHandoverGuard {
    fn drop(&mut self) {
        let mut state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = state.in_flight_handover.get_mut(&self.window) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.in_flight_handover.remove(&self.window);
            }
        }
    }
}

pub(crate) fn begin_reopen_handover(window: u32) -> ReopenHandoverGuard {
    let mut state = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *state.in_flight_handover.entry(window).or_insert(0) += 1;
    ReopenHandoverGuard { window }
}

pub(in crate::control::agent) struct ReopenWatchGuard {
    pub(in crate::control::agent) id: u64,
}

impl Drop for ReopenWatchGuard {
    fn drop(&mut self) {
        let mut state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.watches.remove(&self.id);
        if state.watches.is_empty() && state.windows.is_empty() {
            state.pending_clicks.clear();
        }
    }
}

pub(in crate::control::agent) fn begin_reopen_watch(pid: i32) -> ReopenWatchGuard {
    let id = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .begin_watch(pid, Instant::now());
    ReopenWatchGuard { id }
}

/// An app came to the front. While a reopen of it is watched, only the
/// user's own Dock click or launcher key latches the watch: an app that
/// shows its reopened window may activate itself, as WeChat does, and that
/// is no sign the user took it (#413).
pub(crate) fn note_reopen_pid_activated(pid: i32) {
    let watched = {
        let state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.watches.values().any(|w| w.pid == pid) || state.windows.values().any(|e| e.pid == pid)
    };
    if !watched {
        return;
    }
    let front = crate::mac::catch::activation_front(pid);
    if !matches!(
        front,
        agent_screen_model::transit::Front::UserGesture { .. }
    ) {
        log::info!("reopen: pid {pid} came to the front by itself ({front:?}); still the agent's");
        return;
    }
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_pid_activated(pid);
}

/// The steps of a background reopen after the reopen event (#413).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control::agent) enum ReopenStep {
    /// `open -g`, which LaunchServices turns into its own reopen.
    OpenInBackground,
    /// The app's Window menu item for its main window.
    WindowMenu,
    /// No step showed a window.
    GiveUp,
}

/// Give the user's front app back when the app a reopen asked activated
/// itself, as WeChat does as it shows its window (ADR 0001, #413): only
/// while that app is still in front and the user hasn't acted in it since
/// the reopen began, and neither its sticky watch nor its promoted token
/// (`user_took`) ever saw the user step in. On every way a reopen ends: its
/// window placed or not, the user stepping in, or no window coming.
pub(in crate::control::agent) async fn restore_reopen_front(
    pid: i32,
    name: &str,
    cascade: Option<&ReopenCascade>,
    user_took: bool,
    cx: &mut AsyncApp,
) {
    let Some(cascade) = cascade else { return };
    // The sticky watch or the promoted token saw the user step in: the app
    // is theirs to have in front, even once the recent input aged out.
    if user_took {
        return;
    }
    let Some(front) = cascade.front_before.filter(|&front| front != pid) else {
        return;
    };
    let started = cascade.started;
    // Keys typed to the app since don't count: they went to it because it
    // came to the front. NSRunningApplication's activate from a background
    // app is only a request: WindowServer's front process goes back first.
    let restored = off(cx, move || {
        app::frontmost_pid() == Some(pid)
            && !crate::mac::catch::user_brought_forward(pid, started)
            && crate::mac::launch_front::give_back(pid, front, started)
    })
    .await;
    if restored {
        log::info!(
            "launch: {name} activated itself during its reopen; the user's front app {front} is back"
        );
    }
}

/// Where a background reopen is (#413): the reopen event went at `started`;
/// `open -g` follows 800 ms on, the Window menu 1.5 s after that, and it
/// gives up 1.5 s later.
pub(in crate::control::agent) struct ReopenCascade {
    started: Instant,
    next: usize,
    /// The user's front app before the reopen, given back if the app
    /// activates itself as its window shows.
    front_before: Option<i32>,
}

impl ReopenCascade {
    const STEPS: [(u64, ReopenStep); 3] = [
        (800, ReopenStep::OpenInBackground),
        (2_300, ReopenStep::WindowMenu),
        (3_800, ReopenStep::GiveUp),
    ];

    pub(in crate::control::agent) fn new(front_before: Option<i32>) -> Self {
        Self {
            started: Instant::now(),
            next: 0,
            front_before,
        }
    }

    /// The step due now, once each.
    pub(in crate::control::agent) fn due(&mut self) -> Option<ReopenStep> {
        let (at, step) = *Self::STEPS.get(self.next)?;
        if self.started.elapsed() < Duration::from_millis(at) {
            return None;
        }
        self.next += 1;
        Some(step)
    }
}

pub(crate) fn note_reopen_user_input(towards: crate::mac::catch::Towards) {
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .note_user_input(towards, Instant::now());
}

fn flush_pending_reopen_clicks() {
    let _resolve_guard = REOPEN_CLICK_RESOLVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let clicks = {
        let mut state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.pending_clicks.is_empty() {
            return;
        }
        std::mem::take(&mut state.pending_clicks)
    };
    let resolved: Vec<(Instant, i32)> = clicks
        .into_iter()
        .filter_map(|(at, wid)| cg::listed(wid).map(|w| (at, w.pid)))
        .collect();
    if !resolved.is_empty() {
        REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .apply_resolved_clicks(&resolved);
    }
}

pub(in crate::control::agent) fn reopen_watch_user_took(watch_id: u64) -> bool {
    flush_pending_reopen_clicks();
    let check = {
        let state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(watch) = state.watches.get(&watch_id) else {
            return true;
        };
        if watch.user_took {
            return true;
        }
        (watch.pid, watch.started_at)
    };
    // Only the user's own input counts: an app that shows its reopened
    // window may activate itself, as WeChat does (#413).
    if user_acted_in(check.0, check.1) {
        let mut state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(watch) = state.watches.get_mut(&watch_id) {
            watch.user_took = true;
        }
        return true;
    }
    // Recheck after OS probes so a transient activation or resolved click
    // latched during the probe is never missed (#413).
    flush_pending_reopen_clicks();
    let state = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.watches.get(&watch_id).is_none_or(|w| w.user_took)
}

pub(in crate::control::agent) fn promote_reopen_watch(
    watch_id: u64,
    target: WindowTarget,
) -> Option<u64> {
    if reopen_watch_user_took(watch_id) {
        REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .watches
            .remove(&watch_id);
        return None;
    }
    let prune_before_token = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .next_token;
    let live_ids = cg::all_ids();
    flush_pending_reopen_clicks();
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .promote_watch(watch_id, target, Some((&live_ids, prune_before_token)))
}

pub(crate) fn forget_reopened(window: u32) {
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget(window);
}

pub(crate) fn forget_reopened_for_pid(target: WindowTarget) {
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_for_pid(target);
}

pub(in crate::control::agent) fn forget_reopened_if_token(target: WindowTarget, token: u64) {
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_if_token(target, token);
}

pub(crate) fn reopened_token(target: WindowTarget) -> Option<u64> {
    REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .token_for(target)
}

/// Whether `token` still identifies `target`'s active reopen AND no explicit
/// Hand Over is currently in flight for `target.window_id` (#413).
pub(crate) fn reopened_can_return(target: WindowTarget, token: u64) -> bool {
    let state = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.token_for(target) == Some(token) && !state.handover_in_flight(target.window_id)
}

/// Whether `target` is tracked by `REOPEN` (matching `expected_token` if set)
/// and the user has activated or used its app since the reopen started.
/// Blocking; latches `user_took = true` permanently on first observation.
pub(crate) fn reopened_user_took_for(target: WindowTarget, expected_token: Option<u64>) -> bool {
    flush_pending_reopen_clicks();
    let entry = {
        let state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = state.windows.get(&target.window_id).copied() else {
            return false;
        };
        if entry.pid != target.pid {
            return false;
        }
        if expected_token.is_some_and(|tok| entry.token != tok) {
            return false;
        }
        if entry.user_took {
            return true;
        }
        entry
    };
    if user_acted_in(entry.pid, entry.started_at) {
        let mut state = REOPEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(current) = state.windows.get_mut(&target.window_id)
            && current.token == entry.token
            && current.pid == entry.pid
        {
            current.user_took = true;
        }
        return true;
    }
    // Recheck after OS probes so a transient activation or resolved click
    // latched during the probe is never missed (#413).
    flush_pending_reopen_clicks();
    let state = REOPEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state
        .windows
        .get(&target.window_id)
        .is_some_and(|cur| cur.token == entry.token && cur.pid == entry.pid && cur.user_took)
}

/// The user stepped in on a reopened window: it is theirs, as if they took
/// it back, so no display of the session places it again and Autonomy Mode
/// treats it as a Kept Window (#413).
pub(crate) fn keep_reopened_with_user(c: &mut Core, id: DisplayId, target: WindowTarget) {
    forget_reopened(target.window_id);
    let _ = c.displays.give_back(id, target);
    c.autonomy.keep(target.window_id);
}

/// A reopen's window did not settle on display `id`: let `id`'s claim on
/// `window` go when it is still the one this settle made, and put every
/// stale record the claim took over back as it was, disposition and `left`
/// included, unless some display records the window again.
pub(in crate::control::agent) fn release_reopen_claim(
    c: &mut Core,
    id: DisplayId,
    initial: (crate::model::DisplayKind, u64),
    window: u32,
    claimed_serial: Option<u64>,
    moved_stale: &[(DisplayId, crate::model::Record)],
) {
    if same_lifetime_in(c, id, Some(initial))
        && c.displays
            .get(id)
            .is_some_and(|d| d.record_serial(window) == claimed_serial)
    {
        c.displays.forget_on_if(id, window, claimed_serial);
    }
    // Decided once, before any restore: restoring the first record makes the
    // window recorded again, which must not skip the rest.
    let no_other_owner = c
        .displays
        .get(id)
        .is_none_or(|x| !x.records.contains_key(&window))
        && c.displays.recorded_display_of(window).is_none();
    if !no_other_owner {
        return;
    }
    for (d, r) in moved_stale {
        let wid = r.target.window_id;
        if !c
            .displays
            .get(*d)
            .is_some_and(|x| x.records.contains_key(&wid))
        {
            c.displays.restore_record(*d, r.clone());
        }
    }
}

/// The user took a reopened window but it was not kept with them (hidden,
/// minimized or closed meanwhile): unless it sits on display `id`, the
/// provisional claim goes and the stale records it took over come back.
#[expect(
    clippy::too_many_arguments,
    reason = "claim rollback threads display, session, target, and displaced claim records"
)]
pub(in crate::control::agent) async fn release_user_took_claim(
    core: &Entity<Core>,
    id: DisplayId,
    initial: (crate::model::DisplayKind, u64),
    target: WindowTarget,
    tok: u64,
    claimed_serial: Option<u64>,
    moved_stale: &[(DisplayId, crate::model::Record)],
    cx: &mut AsyncApp,
) {
    if off(cx, move || windows::physically_on_display(id, target)).await {
        return;
    }
    forget_reopened_if_token(target, tok);
    core.update(cx, |c, cx| {
        release_reopen_claim(
            c,
            id,
            initial,
            target.window_id,
            claimed_serial,
            moved_stale,
        );
        cx.notify();
    });
}

#[cfg(test)]
mod reopen_state_tests;
