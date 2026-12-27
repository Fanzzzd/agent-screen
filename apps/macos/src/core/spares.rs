use super::{Core, ParkScope, Spare, SpareSnapshot};
#[cfg(debug_assertions)]
use crate::mac::ax;
use crate::mac::colorsync;
use crate::mac::display::{self, VirtualDisplay};
use crate::mac::windows;
use crate::model::DisplayId;
use agent_screen_model::arrangement::OldSide;
use gpui::{App, AsyncApp, Context, Entity};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Adding or removing a display is a reconfiguration every app on the Mac
/// handles, and while a virtual display is connected each one leaves
/// ColorSync answering more requests from apps for minutes. Dozens in a
/// short while slow the whole Mac down. So an ended, empty display stays
/// connected as a spare for the next display of its size, up to `SPARES` of
/// them for `SPARE_LIFE`, and new displays are limited to `MADE` per
/// `MADE_WINDOW` for agents.
pub(super) const SPARES: usize = 3;
pub(super) const SPARE_LIFE: Duration = Duration::from_mins(10);
pub(super) const MADE: usize = 10;
/// Each display added or removed stops every window on the Mac from
/// drawing for 0.2 to 0.9 s, Core Animation's own animations too; keeping
/// or reusing a spare stops nothing. So displays are released, and the
/// spare that keeps the next "+" from adding one is made, only once the
/// user has been away from the keyboard and pointer for `IDLE`, checked
/// every `TIDY_EVERY`.
const IDLE: Duration = Duration::from_secs(60);
const TIDY_EVERY: Duration = Duration::from_secs(15);
/// While displays were used within `WARM`, the pool makes spares until
/// `READY` are ready, so that many "+" in a row add no display, and no
/// spare expires: up to `SPARES` stay, so idle tidy changes no display
/// that Universal Control would recompute and send to a linked Mac.
const WARM: Duration = Duration::from_hours(1);
const READY: usize = 2;
pub(super) const MADE_WINDOW: Duration = Duration::from_mins(10);

impl Core {
    /// Ids of unused spare displays kept for reuse.
    pub(crate) fn spare_ids(&self) -> Vec<DisplayId> {
        self.spares.iter().map(|s| s.handle.id).collect()
    }

    pub(super) fn online_unit_in(id: DisplayId, online: &[DisplayId]) -> Option<u32> {
        online
            .contains(&id)
            .then(|| crate::mac::cg::unit_number(id))
    }

    pub(super) fn spare_infos_with(
        spares: &[(DisplayId, (f64, f64), bool)],
        online: &[DisplayId],
        counts: &HashMap<DisplayId, usize>,
        physically_occupied: &HashSet<DisplayId>,
        old: &OldSide,
    ) -> Vec<agent_screen_model::spares::SpareInfo> {
        spares
            .iter()
            .map(
                |&(id, size, expired)| agent_screen_model::spares::SpareInfo {
                    size,
                    unit: Self::online_unit_in(id, online),
                    expired,
                    has_windows: counts.get(&id).copied().unwrap_or(0) > 0,
                    physically_covered: physically_occupied.contains(&id),
                    frozen: old.frozen(id),
                },
            )
            .collect()
    }

    /// What `probe_strays` counts, and the displays with a session as they
    /// are now, for the display worker's plan. The window query on unused
    /// displays runs only after a change of side: before one, nothing of
    /// ours sits on the other side.
    pub(crate) fn park_scope(&self) -> ParkScope {
        self.note_in_use();
        ParkScope {
            unused: self.side_switched.then(|| {
                self.spare_ids()
                    .into_iter()
                    .chain(self.retiring.iter().map(|d| d.id))
                    .collect()
            }),
        }
    }

    /// Tell the parking state which virtual displays have a session now. From the
    /// UI thread only, where `displays` changes.
    pub(super) fn note_in_use(&self) {
        display::set_in_use(self.displays.parkable_ids());
    }

    /// The old side as the displays stand now, which every release and
    /// hand-out path asks at the moment it acts, after any await (ADR
    /// 0026): the side, the sessions and the displays' places are read here,
    /// so a change of side during a probe freezes what the probe saw free.
    /// Only the window counts on unused displays come from the last probe,
    /// and one from before the change keeps the whole old side
    /// (`OldSide::unprobed`).
    pub(crate) fn old_side(&self) -> OldSide {
        self.note_in_use();
        display::old_side(&self.virtual_ids())
    }

    /// Count the windows on the unused displays, off the UI thread, for
    /// `old_side` and the display worker's plan.
    pub(crate) fn probe_strays(scope: &ParkScope) {
        let Some(unused) = &scope.unused else {
            return;
        };
        let (counts, _) = windows::counts_and_physical(unused);
        let with_windows = counts
            .into_iter()
            .filter(|&(_, n)| n > 0)
            .map(|(id, _)| id)
            .collect();
        display::set_strays(with_windows);
    }

    /// Gather online displays, window counts, physical occupancy and twin
    /// status off the UI thread for `take_spare_with` and `remove_with`
    /// (L3, L4), and count the old side's stray windows (`probe_strays`).
    pub(crate) fn probe_spares(ids: &[DisplayId], scope: &ParkScope) -> SpareSnapshot {
        let online = crate::mac::cg::active_displays();
        let (counts, physically_occupied) = windows::counts_and_physical(ids);
        let untwinned = ids
            .iter()
            .copied()
            .filter(|&id| online.contains(&id) && crate::mac::cg::unit_twin(id).is_none())
            .collect();
        Self::probe_strays(scope);
        SpareSnapshot {
            online,
            counts,
            physically_occupied,
            untwinned,
        }
    }

    /// A spare to use instead of a new display, with its name: one of
    /// `size` with the lowest unit number, or else the lowest-unit spare,
    /// which the caller resizes. Spares holding stray windows stay untouched
    /// so a new session never inherits another window; offline or twinned
    /// spares are released instead. Uses an off-thread `SpareSnapshot` (L3),
    /// and asks the old side now: a spare frozen since the probe stays.
    pub(crate) fn take_spare_with(
        &mut self,
        size: (f64, f64),
        snap: &SpareSnapshot,
    ) -> Option<(VirtualDisplay, String, bool)> {
        let old = self.old_side();
        loop {
            let raw: Vec<_> = self
                .spares
                .iter()
                .map(|s| (s.handle.id, s.size, false))
                .collect();
            let infos = Self::spare_infos_with(
                &raw,
                &snap.online,
                &snap.counts,
                &snap.physically_occupied,
                &old,
            );
            let index = agent_screen_model::spares::pick_spare(&infos, size)?;
            let spare = self.spares.remove(index);
            let id = spare.handle.id;
            if snap.untwinned.contains(&id) {
                let resize = spare.size != size;
                self.last_used = Some(Instant::now());
                crate::lifecycle::note(
                    "reused",
                    id,
                    &if resize {
                        format!("resizing to {}x{}", size.0, size.1)
                    } else {
                        String::new()
                    },
                );
                return Some((spare.handle, spare.name, resize));
            }
            crate::lifecycle::note("released", id, "spare unusable");
        }
    }

    /// Whether an agent may have a new display now; otherwise how long
    /// until it may.
    pub(crate) fn may_make(&mut self) -> Result<(), Duration> {
        // Test builds may raise it, as the fleet script does for its twelve.
        let limit = if cfg!(debug_assertions) {
            std::env::var("AGENTSCREEN_NEW_DISPLAYS")
                .ok()
                .and_then(|v| v.parse().ok())
        } else {
            None
        };
        self.made.allows(Instant::now(), limit)
    }

    /// An agent's display was made new.
    pub(crate) fn count_made(&mut self) {
        self.made.record(Instant::now());
    }

    /// While the user is idle: release what waited for it, spares kept
    /// longer than `SPARE_LIFE` once displays went unused for `WARM` among
    /// them, and make spares when displays were used lately and fewer than
    /// `READY` are ready. Window and display
    /// queries run off the UI thread.
    fn tidy(&mut self, cx: &mut Context<Self>) {
        self.drain_dropped_launches();
        if !self.tidy_may_change() {
            return;
        }
        let spare_ids = self.spare_ids();
        let live_ids = self.displays.parkable_ids();
        let scope = self.park_scope();
        let geometry = self.input_queue.display_geometry();
        cx.spawn(async move |this, cx| {
            let (online, counts, physical, awake_and_unlocked) = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return (Vec::new(), HashMap::new(), HashSet::new(), false);
                    }
                    let Some(change) = geometry.begin_change() else {
                        return (Vec::new(), HashMap::new(), HashSet::new(), false);
                    };
                    evacuate_spare_windows(&spare_ids);
                    drop(change);
                    let online = crate::mac::cg::active_displays();
                    let (counts, physical) = windows::counts_and_physical(&spare_ids);
                    Self::probe_strays(&scope);
                    let ready = crate::mac::cg::users_awake() && !crate::mac::cg::screen_locked();
                    // A fresh check of the tap for the idle read below.
                    crate::mac::real_input::check_tap_health();
                    (online, counts, physical, ready)
                })
                .await;
            this.update(cx, |core, cx| {
                // The user may have come back, an app may have started or
                // the screen may have locked while the windows were probed:
                // leave virtual displays untouched (#123, #423, #505).
                if !awake_and_unlocked || !core.tidy_may_change() {
                    return;
                }
                // The old side goes as one: all of it released when only
                // stray windows keep it, none of it while a display there is
                // busy, and all of it parked anew once nothing is (ADR 0026).
                // Asked now, after the probe: the user may have changed the
                // side meanwhile.
                let old = core.old_side();
                let mut released = false;
                core.retiring.retain(|display| {
                    if old.stays(display.id) {
                        return true;
                    }
                    crate::lifecycle::note("released", display.id, "ended, released while idle");
                    released = true;
                    false
                });
                core.spares.retain(|spare| {
                    if !old.releases(spare.handle.id) {
                        return true;
                    }
                    crate::lifecycle::note("released", spare.handle.id, "old side, windows left");
                    released = true;
                    false
                });
                let warm = core.last_used.is_some_and(|t| t.elapsed() < WARM);
                let raw: Vec<_> = core
                    .spares
                    .iter()
                    .map(|s| (s.handle.id, s.size, s.since.elapsed() >= SPARE_LIFE))
                    .collect();
                let infos = Self::spare_infos_with(&raw, &online, &counts, &physical, &old);
                let live_units: Vec<u32> = live_ids
                    .iter()
                    .filter_map(|&id| Self::online_unit_in(id, &online))
                    .collect();
                let keep =
                    agent_screen_model::spares::keep_spares(&infos, warm, SPARES, &live_units);
                let mut kept = Vec::new();
                let mut kept_infos = Vec::new();
                for ((spare, info), stay) in std::mem::take(&mut core.spares)
                    .into_iter()
                    .zip(infos)
                    .zip(keep)
                {
                    if stay {
                        kept.push(spare);
                        kept_infos.push(info);
                    } else {
                        crate::lifecycle::note("released", spare.handle.id, "spare unused");
                        released = true;
                    }
                }
                core.spares = kept;
                if !warm
                    && core.displays.virtual_displays().next().is_none()
                    && core.spares.is_empty()
                {
                    released |= display::release_fillers(&old);
                }
                if released {
                    core.reclaim_soon(cx);
                } else if old.thawed() {
                    core.repark(cx);
                }
                // One at a time, a tidy apart. A frozen spare is no spare.
                if warm
                    && agent_screen_model::spares::pool(&kept_infos) < READY
                    && !core.warming
                    && display::creation_refusal().is_none()
                    && core.budget_allows().is_ok()
                {
                    core.make_spare(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether the tidy may change displays now
    /// (`spares::tidy_may_change`). The idle read makes no WindowServer
    /// call (#495). A display change while an app starts makes Chrome lose
    /// the place it was told to open its window at, and open it on the
    /// user's screen (#123). While the user's displays sleep or the screen
    /// is locked, creating or releasing virtual displays can fail to park
    /// or stall CoreDisplay/WindowServer (#286, #423).
    fn tidy_may_change(&self) -> bool {
        agent_screen_model::spares::tidy_may_change(
            crate::mac::ime::tidy_user_idle(),
            idle().as_secs_f64(),
            self.launches.has_in_flight(),
            self.input_queue.holds_geometry(),
            || crate::mac::cg::users_awake() && !crate::mac::cg::screen_locked(),
        )
    }

    /// Whether a spare display is being made, which changes the displays.
    pub(crate) fn making_spare(&self) -> bool {
        self.warming
    }

    /// Make a spare of the size "+" makes, parked like any display.
    fn make_spare(&mut self, cx: &mut Context<Self>) {
        self.warming = true;
        // When the tidy decided, before the display comes: `idlespare`
        // times the idle threshold from this line.
        crate::lifecycle::line("making a spare while idle");
        let size = crate::model::DEFAULT_SIZE;
        let (serial, name, slot) =
            self.next_name_held((crate::num::trunc_u32(size.0), crate::num::trunc_u32(size.1)));
        let others = self.virtual_ids();
        let geometry = self.input_queue.display_geometry();
        cx.spawn(async move |this, cx| {
            let _slot = slot;
            let spare_name = name.clone();
            let made = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return None;
                    }
                    display::create_spare_parked(
                        spare_name,
                        crate::num::trunc_u32(size.0),
                        crate::num::trunc_u32(size.1),
                        serial,
                        others,
                        geometry,
                        || crate::mac::ime::tidy_user_idle() >= idle().as_secs_f64(),
                    )
                    .await
                    .ok()
                })
                .await;
            this.update(cx, |core, cx| {
                core.warming = false;
                let Some(handle) = made else {
                    return;
                };
                crate::lifecycle::note("kept", handle.id, "spare made while idle");
                if let Some((serial, slot)) = handle.serial() {
                    colorsync::remember(serial, slot, handle.id);
                }
                core.spares.push(Spare {
                    handle,
                    name,
                    size,
                    since: Instant::now(),
                });
                core.reclaim_soon(cx);
            })
            .ok();
        })
        .detach();
    }

    /// `next_name`, with a slot that counts the display toward the budget
    /// while it is being made.
    pub(crate) fn next_name_held(
        &mut self,
        size: (u32, u32),
    ) -> (display::Serial, String, agent_screen_model::budget::Slot) {
        let (serial, name) = Self::next_name(size);
        let slot = self.making.reserve(serial.get());
        (serial, name, slot)
    }

    /// The serial and name for the next display, of `size` in points. A
    /// test instance's displays must not pass for the user's.
    fn next_name(size: (u32, u32)) -> (display::Serial, String) {
        let instance = agent_screen_mcp::endpoint::instance();
        let first = if instance.is_some() { 10_001 } else { 1 };
        let serial = display::Serial::lease(first, size);
        let number = serial.get() + 1 - first;
        let nonce = crate::mac::omniwm::nonce();
        let name = display_name(instance.as_deref(), number, &nonce);
        (serial, name)
    }
}

fn display_name(instance: Option<&str>, number: u32, nonce: &str) -> String {
    match instance {
        Some(instance) => format!("Agent Screen {instance} {number} {nonce}"),
        None => format!("Agent Screen {number} {nonce}"),
    }
}

/// A display of `size` for the caller to adopt: a spare first, which costs
/// macOS nothing, else a new one, which every app on the Mac reconfigures
/// for, so only within the display budget. Err with why when a new one is
/// refused; Ok(None) when macOS couldn't make one.
pub(crate) async fn make_display(
    core: &Entity<Core>,
    size: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<Option<(VirtualDisplay, String)>, String> {
    let (width, height) = (crate::num::trunc_u32(size.0), crate::num::trunc_u32(size.1));
    let (spare_ids, scope) = core.read_with(cx, |c, _| (c.spare_ids(), c.park_scope()));
    let snap = cx
        .background_executor()
        .spawn(async move { Core::probe_spares(&spare_ids, &scope) })
        .await;
    if let Some((handle, name, resize)) = core.update(cx, |c, _| c.take_spare_with(size, &snap)) {
        let others = core.read_with(cx, |c, _| c.virtual_ids());
        if let Some(handle) = display::reuse_parked(handle, width, height, resize, others).await {
            return Ok(Some((handle, name)));
        }
    }
    // A new display landed on the user's screen, or parking kept failing:
    // another try would change the user's screen again.
    if let Some(why) = display::creation_refusal() {
        return Err(why);
    }
    core.update(cx, |c, _| c.budget_allows())?;
    if let Err(wait) = core.update(cx, |c, _| c.may_make()) {
        return Err(format!(
            "Agent Screen made many displays in the last minutes, and each one makes every app on this Mac reconfigure its screens. Keep using the display you have, or call create_display again in {} s.",
            wait.as_secs().max(1)
        ));
    }
    core.update(cx, |c, _| c.count_made());
    // macOS takes 300 to 500 ms to make the display: off the main thread,
    // so Peek and the Viewer keep drawing meanwhile. Its slot counts it
    // toward the budget till then, and goes when creation returns, made or
    // not (#477).
    let (serial, name, _slot) = core.update(cx, |c, _| c.next_name_held((width, height)));
    let others = core.read_with(cx, |c, _| c.virtual_ids());
    let made = cx
        .background_executor()
        .spawn(display::create_parked(
            name.clone(),
            width,
            height,
            serial,
            others,
        ))
        .await;
    match made {
        Ok(made) => Ok(Some((made, name))),
        // A display landed on the user's screen, or would.
        Err(Some(why)) => Err(why),
        Err(None) => Ok(None),
    }
}

/// How long the user must be away before displays change: `IDLE`, or
/// `AGENTSCREEN_IDLE_SECS` in a test build.
fn idle() -> Duration {
    if cfg!(debug_assertions)
        && let Some(secs) = std::env::var("AGENTSCREEN_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        return Duration::from_secs(secs);
    }
    IDLE
}

/// `TIDY_EVERY`, or `AGENTSCREEN_TIDY_SECS` in a test build of the isolated
/// e2e instance.
fn tidy_every() -> Duration {
    if cfg!(debug_assertions)
        && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e")
        && let Some(secs) = std::env::var("AGENTSCREEN_TIDY_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        return Duration::from_secs(secs);
    }
    TIDY_EVERY
}

/// Releases and the ready spare wait for the user to be idle (`tidy`).
/// Each round also checks claims stranded on the user's screen, idle or not.
/// Before each tidy, one check of the input observer's tap off the main
/// thread, so the tidy's idle read trusts the observer without asking
/// WindowServer itself (`tap_health`). A check that stalls past
/// `tap_health::MAX_AGE_US` vouches for nothing, and the tidy falls back
/// to the system's idle timer.
pub(crate) fn watch_idle(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(tidy_every()).await;
            cx.background_executor()
                .spawn(async { crate::mac::real_input::check_tap_health() })
                .await;
            heal_claims(&core, cx).await;
            core.update(cx, Core::tidy);
        }
    })
    .detach();
}

/// Sample during regather and tidy. A window recorded or put in Transit
/// between the two looks keeps its claim even if its frame hasn't moved.
pub(crate) async fn heal_claims(core: &Entity<Core>, cx: &mut AsyncApp) {
    use agent_screen_model::stranding::Held;
    let mut held = core.read_with(cx, |c, _| Held::of(&c.displays));
    let observation = cx
        .background_executor()
        .spawn(async move {
            held.launching = crate::mac::catch::launching_pids();
            crate::mac::claims::observe(&held)
        })
        .await;
    let Some(observation) = observation else {
        return;
    };
    let mut held = core.read_with(cx, |c, _| Held::of(&c.displays));
    cx.background_executor()
        .spawn(async move {
            held.launching = crate::mac::catch::launching_pids();
            observation.confirm(&held);
        })
        .await;
}

/// Return an unowned window that strayed onto a spare or newly created virtual
/// display back to the user's screen (or the user stand-in stage in debug e2e
/// runs). Returns `true` when the window moved. Blocking.
pub(crate) fn evacuate_window_to_user(
    target: crate::model::WindowTarget,
    app: &str,
    from: DisplayId,
    what: &str,
) -> bool {
    #[cfg(debug_assertions)]
    if let Some(stage) = crate::mac::cg::user_stage() {
        if crate::mac::claims::claim_confirmed(target.window_id, stage)
            && ax::move_into(target, crate::mac::cg::display_bounds(stage)).is_ok()
        {
            tracing::info!(
                "moved stray window {} ({app}) off {what} {from} to user stage {stage}",
                target.window_id
            );
            return true;
        }
        return false;
    }
    if crate::dismissal::give_back(target, None, None) {
        tracing::info!(
            "moved stray window {} ({app}) off {what} {from} to the user's screen",
            target.window_id
        );
        return true;
    }
    false
}

/// A window centered on a display: its middle is the display's, so this
/// asks whether some user display's middle is clear.
const CLEAR_CENTER: agent_screen_model::stranding::Placement =
    agent_screen_model::stranding::Placement::Centered {
        size: (800.0, 600.0),
        near: None,
    };

pub(super) fn evacuate_spare_windows(spares: &[DisplayId]) {
    static BACKOFF: std::sync::LazyLock<parking_lot::Mutex<FxHashMap<u32, (u32, Instant)>>> =
        std::sync::LazyLock::new(|| parking_lot::Mutex::new(FxHashMap::default()));
    // With no display of the user's active, as with the lid closed, macOS
    // makes a spare the main display and puts the user's windows on it.
    // They are no strays then, and there is nowhere of the user's to send
    // them: they wait until a user display is back.
    #[cfg(debug_assertions)]
    let stage = crate::mac::cg::user_stage().is_some();
    #[cfg(not(debug_assertions))]
    let stage = false;
    if !stage
        && crate::mac::cg::return_to(CLEAR_CENTER) == agent_screen_model::stranding::Return::Stay
    {
        return;
    }
    let now = Instant::now();
    let mut present = FxHashSet::default();
    for &spare in spares {
        for window in windows::on_display(spare) {
            let wid = window.target.window_id;
            present.insert(wid);
            let skip = BACKOFF
                .lock()
                .get(&wid)
                .copied()
                .is_some_and(|(_, retry_at)| retry_at > now);
            if skip {
                continue;
            }
            if evacuate_window_to_user(window.target, &window.app, spare, "spare") {
                BACKOFF.lock().remove(&wid);
            } else {
                let mut g = BACKOFF.lock();
                let failures = g.get(&wid).map_or(0, |(f, _)| *f).saturating_add(1);
                let secs = 2u64.saturating_pow(failures.min(5)).min(60);
                g.insert(wid, (failures, now + Duration::from_secs(secs)));
                if failures == 1 {
                    tracing::warn!(
                        "spare {spare}: failed to return stray window {wid} ({}) to the user's screen; backing off {secs}s",
                        window.app
                    );
                }
            }
        }
    }
    BACKOFF.lock().retain(|wid, _| present.contains(wid));
}

#[cfg(test)]
mod tests {
    use super::display_name;

    #[test]
    fn a_display_name_keeps_the_prefix_and_adds_the_fresh_nonce() {
        assert_eq!(display_name(None, 2, "7C4BE19A"), "Agent Screen 2 7C4BE19A");
        assert_eq!(
            display_name(Some("e2e"), 12, "7C4BE19A"),
            "Agent Screen e2e 12 7C4BE19A"
        );
    }
}
