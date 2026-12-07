//! The app's state on the main thread: Agent Displays with their platform
//! handles, input queues and the latest element trees.

use crate::mac::ax;
use crate::mac::colorsync;
use crate::mac::display::{self, VirtualDisplay};
use crate::mac::input::Forwarder;
use crate::mac::windows;
use crate::model::{DisplayId, Displays, EndReason, Owner, WindowId};
use crate::numbers::Numbers;
use agent_screen_model::arrangement::OldSide;
use agent_screen_model::budget::{ColorState, Keeper, Keeps, MadeLimit};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhonePlatform, Phones};
use agent_screen_model::phone_tree::PhoneTree;
use agent_screen_model::request::{Answer, Effect, Kind, RequestId, Unanswered};
use agent_screen_model::retry::Backoff;
use gpui::{App, AsyncApp, Context, Entity, Task};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Adding or removing a display is a reconfiguration every app on the Mac
/// handles, and while a virtual display is connected each one leaves
/// ColorSync answering more requests from apps for minutes. Dozens in a
/// short while slow the whole Mac down. So an ended, empty display stays
/// connected as a spare for the next display of its size, up to `SPARES` of
/// them for `SPARE_LIFE`, and new displays are limited to `MADE` per
/// `MADE_WINDOW` for agents.
const SPARES: usize = 3;
const SPARE_LIFE: Duration = Duration::from_secs(10 * 60);
const MADE: usize = 10;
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
const WARM: Duration = Duration::from_secs(60 * 60);
const READY: usize = 2;
const MADE_WINDOW: Duration = Duration::from_secs(10 * 60);
const DISCONNECT_GRACE: Duration = Duration::from_millis(2000);

fn disconnect_grace() -> Duration {
    if cfg!(debug_assertions)
        && let Some(ms) = std::env::var("AGENTSCREEN_DISCONNECT_GRACE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    DISCONNECT_GRACE
}

/// Off-thread snapshot of online displays, window counts, and unit-twin status
/// for `take_spare_with` and `remove_with` (L3).
pub struct SpareSnapshot {
    pub online: Vec<DisplayId>,
    pub counts: HashMap<DisplayId, usize>,
    pub physically_occupied: HashSet<DisplayId>,
    pub untwinned: HashSet<DisplayId>,
}

/// The unused displays whose windows `Core::probe_strays` counts off the UI
/// thread for the old side: spares and ended displays. None before any
/// change of side, when nothing of ours sits on the other side.
pub struct ParkScope {
    unused: Option<Vec<DisplayId>>,
}

/// An ended display kept connected for the next one of its size. Nothing
/// shows it: it isn't an Agent Display until it's taken.
pub struct Spare {
    handle: VirtualDisplay,
    name: String,
    size: (f64, f64),
    since: Instant,
}

/// Backing handle for an entry in `Core::displays`: either a virtual
/// display created by Agent Screen or a physical User Display attached
/// through `use_display`.
pub enum DisplayHandle {
    Virtual(VirtualDisplay),
    User,
}

pub struct Core {
    pub displays: Displays<DisplayHandle>,
    /// Connected physical and simulated phones (Android ADB, iPhone USB/WDA,
    /// iPhone Mirroring, iOS Simulator).
    pub phones: Phones,
    /// Last UI accessibility tree read per phone, used by `elementAction` on a phone handle.
    pub phone_trees: HashMap<PhoneId, PhoneTree>,
    /// Pending user approval cards for `useDisplay` with `phone`, keyed by request id.
    phone_access_waiters: HashMap<u64, futures::channel::oneshot::Sender<bool>>,
    /// Agent calls waiting in `waitForControl` on a phone handle.
    phone_control_waiters:
        HashMap<PhoneId, Vec<futures::channel::oneshot::Sender<serde_json::Value>>>,
    pub input_queue: crate::input_queue::InputQueue,
    /// The user's Autonomy Mode and the Kept Windows (ADR 0025).
    pub autonomy: crate::autonomy::Autonomy,
    /// Window Requests waiting in Auto for a window In Use, by display.
    pub window_waits: HashMap<DisplayId, crate::autonomy::WindowWait>,
    window_wait_serial: u64,
    /// Per-display monotonic sequence for active Window Requests / Auto waits
    /// so an older withdrawn request never replaces a newer card (#414).
    window_request_seq: HashMap<DisplayId, u64>,
    window_request_atomics: HashMap<DisplayId, std::sync::Arc<std::sync::atomic::AtomicU64>>,
    next_window_request_seq: u64,
    /// Why the mode left a display's Window Request to the user, for its
    /// card's line.
    pub window_notes: HashMap<DisplayId, crate::autonomy::CardNote>,
    /// Open Window Request tasks waiting to re-evaluate if the user switches
    /// Autonomy Mode or toggles `unrestricted` (#414).
    autonomy_waiters: Vec<futures::channel::oneshot::Sender<()>>,
    /// Ref-counted in-flight Handover returns (`return_handovers` /
    /// `send_home_from`), keyed by `(display, lifetime, window)` so stranded
    /// Review Display recovery never races an active return (#414).
    returning_handovers: HashMap<(DisplayId, u64, WindowId), u32>,
    /// Handovers whose end-of-display return was deferred only because a
    /// Window Turn was still due or in flight (#414). Removed one-shot once
    /// attempted so failed returns stay for dismissal and are never retried.
    deferred_end_handovers: HashSet<(DisplayId, u64, WindowId)>,
    /// Handovers on an ended display whose automatic end-of-display return has
    /// already been attempted (`give_back` ran) so a failed return stays for
    /// dismissal and is never retried across later rollbacks or ticks (#414).
    attempted_end_handovers: HashSet<(DisplayId, u64, WindowId)>,
    forwarders: HashMap<DisplayId, Forwarder>,
    /// Lifetime-scoped live flags flipped permanently to `false` the moment a
    /// display ends, enters Review, or is removed, so off-thread placement,
    /// frame, and AX writes abort right before OS mutation even if a Spare
    /// later reclaims the same `DisplayId`.
    live_flags: HashMap<(DisplayId, u64), std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The numbered elements of each window an agent has looked at, by
    /// display. Dropped with the display.
    pub elements: HashMap<(DisplayId, WindowId), Numbers<ax::Element>>,
    /// Connections that have closed. A request from one can still be queued
    /// behind its close, and must not create a display nobody owns.
    pub closed: HashSet<u64>,
    closed_order: std::collections::VecDeque<u64>,
    /// The Agent Session each connection created or reused a display for.
    /// A connection may only use displays its session owns.
    pub sessions: HashMap<u64, String>,
    /// Displays moved to where they stay. Until then a new display can sit
    /// over one of the user's windows parked off screen.
    pub tucked: HashSet<DisplayId>,
    /// Last verified global bounds of each adopted display, so windows left
    /// behind at an old viewport follow when a display moves (#204).
    /// Serialized repark state and last verified global rect of each adopted
    /// display, so overlapping `ScreensChanged` notifications never shift
    /// unrecorded windows twice or overwrite newer baselines (H1).
    repark_state: agent_screen_model::arrangement::ReparkState,
    /// Failed tries at parking a moved display again, since it was last in
    /// place, and when the next is due (#286).
    reparks: Backoff<DisplayId>,
    /// Failed tries at giving a display its size back, since it last ran
    /// at it, and when the next is due.
    remodes: Backoff<DisplayId>,
    /// A later `repark` or `hold_modes` is set for a retry that waits.
    retry_set: (bool, bool),
    /// Apps an Agent Session is launching. Two launches of one app at once
    /// can't tell their new windows apart, so they take turns.
    pub launching: HashSet<std::path::PathBuf>,
    /// Catches on apps launch_app started, kept while their display lives:
    /// a window such an app opens later, as TextEdit does for a second
    /// `open`, goes to the agent's display instead of the user's screen.
    pub kept_catches: Vec<(DisplayId, crate::mac::catch::Catch)>,
    /// For apps the user took back: returns their new windows that open on
    /// the display by themselves.
    pub returning: Vec<(DisplayId, crate::mac::catch::Catch)>,
    /// Take-backs whose returning catch is still to be armed, once the
    /// window is back. A Handover, a later Take Back or the display's
    /// removal meanwhile cancels it.
    pub pending_returns: agent_screen_model::returns::Returns,
    /// Files a running app is still opening, by pid, each watched once.
    pub watching: HashSet<(i32, std::path::PathBuf)>,
    /// Undecided windows of the kept catches already reported to an agent.
    pub told: HashSet<(DisplayId, u32)>,
    /// Windows `adopt_opened` left on the user's screen because the user
    /// had just acted on the app, by display, until reported.
    pub left_alone: Vec<(DisplayId, u32)>,
    /// Ended displays kept for reuse.
    spares: Vec<Spare>,
    /// Ended displays to release once the user is idle.
    retiring: Vec<VirtualDisplay>,
    /// The user changed the side Agent Displays park on in this run: each
    /// display that ends may now cross to it (ADR 0026).
    side_switched: bool,
    /// The side setting: Auto follows Universal Control, Manual is the
    /// user's pick (ADR 0026). Its `side` is the side in effect.
    park: agent_screen_model::arrangement::ParkSetting,
    /// The side Universal Control's stored links ask for, from the last
    /// read; None when no link gives one.
    pub uc_recommended: Option<agent_screen_model::arrangement::Side>,
    /// A read of Universal Control's links is under way, and another was
    /// asked for meanwhile.
    uc_reading: (bool, bool),
    /// Monotonic origin for session activity and disconnect grace timestamps.
    started_at: Instant,
    /// In-flight calls whose `handle` future dropped mid-await (L8).
    pub dropped_calls: std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>,
    /// When a display was last taken on, new or spare.
    last_used: Option<Instant>,
    /// A spare is being made while the user is idle.
    warming: bool,
    /// When agents' displays were made new, within `MADE_WINDOW`.
    made: MadeLimit,
    reclaim: Reclaim,
    /// The Transit Display is being made: a second return waits for it
    /// (ADR 0031).
    pub transit_making: bool,
}

/// Runs of the ColorSync helper (ADR 0009): one at a time, those asked for
/// meanwhile merged into one after it.
#[derive(Default)]
struct Reclaim {
    due: bool,
    running: bool,
    again: bool,
    /// Display records ColorSync keeps, from the last run or count.
    records: Option<usize>,
    helper: Option<colorsync::Helper>,
}

/// A new display waits this long for its record, and merges with others.
const RECLAIM_DELAY: Duration = Duration::from_secs(3);
const RECLAIM_EVERY: Duration = Duration::from_secs(30 * 60);

fn dismissed_phones_path() -> std::path::PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("dismissed-phones-{instance}.json"))
}

fn load_dismissed_phones_into(phones: &mut Phones) {
    if let Ok(text) = std::fs::read_to_string(dismissed_phones_path()) {
        phones.load_dismissed_json(&text);
    }
}

fn save_dismissed_phones(phones: &Phones) {
    let path = dismissed_phones_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    let body = phones.dismissed_to_json().to_string();
    if let Err(err) = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
        let _ = std::fs::remove_file(&tmp);
        log::warn!("phones: {}: {err}", path.display());
    }
}

impl Core {
    pub fn new() -> Self {
        let park = crate::park_side::load();
        display::set_side(park.side);
        let mut displays = Displays::default();
        displays.bind_recorded_owners(windows::recorded_owners_handle());
        displays.bind_space_eligible(windows::space_eligible_handle());
        displays.bind_record_serials(windows::record_serials_handle());
        displays.transit = agent_screen_model::transit::Transit::new(crate::transit::load());
        let mut phones = Phones::default();
        load_dismissed_phones_into(&mut phones);
        Core {
            displays,
            phones,
            phone_trees: HashMap::new(),
            phone_access_waiters: HashMap::new(),
            phone_control_waiters: HashMap::new(),
            input_queue: Default::default(),
            autonomy: crate::autonomy::Autonomy::load(),
            window_waits: HashMap::new(),
            window_wait_serial: 0,
            window_request_seq: HashMap::new(),
            window_request_atomics: HashMap::new(),
            next_window_request_seq: 0,
            window_notes: HashMap::new(),
            autonomy_waiters: Vec::new(),
            returning_handovers: HashMap::new(),
            deferred_end_handovers: HashSet::new(),
            attempted_end_handovers: HashSet::new(),
            forwarders: HashMap::new(),
            live_flags: HashMap::new(),
            elements: HashMap::new(),
            closed: HashSet::new(),
            closed_order: std::collections::VecDeque::new(),
            sessions: HashMap::new(),
            tucked: HashSet::new(),
            repark_state: Default::default(),
            reparks: Backoff::default(),
            remodes: Backoff::default(),
            retry_set: (false, false),
            launching: HashSet::new(),
            kept_catches: Vec::new(),
            returning: Vec::new(),
            pending_returns: Default::default(),
            watching: HashSet::new(),
            told: HashSet::new(),
            left_alone: Vec::new(),
            spares: Vec::new(),
            retiring: Vec::new(),
            side_switched: false,
            park,
            uc_recommended: None,
            uc_reading: (false, false),
            started_at: Instant::now(),
            dropped_calls: Default::default(),
            last_used: None,
            warming: false,
            made: MadeLimit::new(MADE, MADE_WINDOW),
            reclaim: Reclaim::default(),
            transit_making: false,
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub fn started_at_instant(&self) -> Instant {
        self.started_at
    }

    pub fn drain_dropped_calls(&mut self) {
        if let Ok(mut guard) = self.dropped_calls.lock() {
            for (key, at_ms) in guard.drain(..) {
                self.displays.sessions.note_call_end(&key, at_ms);
            }
        }
    }

    /// Run the ColorSync helper soon. Without it, count the records.
    pub fn reclaim_soon(&mut self, cx: &mut Context<Self>) {
        if self.reclaim.running {
            self.reclaim.again = true;
            return;
        }
        if self.reclaim.due {
            return;
        }
        self.reclaim.due = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECLAIM_DELAY).await;
            let _ = this.update(cx, |core, _| {
                core.reclaim.due = false;
                core.reclaim.running = true;
            });
            let (helper, result) = cx
                .background_executor()
                .spawn(async move {
                    let helper = colorsync::helper();
                    let result = match helper {
                        colorsync::Helper::Ready => colorsync::reclaim(),
                        _ => Ok(colorsync::Report {
                            records: colorsync::count_records(),
                            ..Default::default()
                        }),
                    };
                    (helper, result)
                })
                .await;
            let _ = this.update(cx, |core, cx| {
                core.reclaim.running = false;
                core.reclaim.helper = Some(helper);
                match result {
                    Ok(report) => {
                        core.reclaim.records = Some(report.records);
                        if helper == colorsync::Helper::Ready {
                            crate::lifecycle::line(&format!("colorsync {}", report.line));
                        } else {
                            crate::lifecycle::line(&format!(
                                "colorsync helper {helper:?}; {} display records",
                                report.records
                            ));
                        }
                    }
                    Err(error) => {
                        log::warn!("ColorSync helper: {error}");
                        crate::lifecycle::line(&format!("colorsync failed: {error}"));
                    }
                }
                if std::mem::take(&mut core.reclaim.again) {
                    core.reclaim_soon(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The helper's state from the last run, if one ran.
    pub fn colorsync_helper(&self) -> Option<colorsync::Helper> {
        self.reclaim.helper
    }

    /// Whether one display more keeps WindowServer's color request in
    /// time (ADR 0009). Releases spares when that is what it takes.
    /// A display frozen on the old side stays (ADR 0026): the freeze is
    /// asked here, as the displays go, never taken from an earlier probe.
    pub fn budget_allows(&mut self) -> Result<(), String> {
        let old = self.old_side();
        let state = ColorState {
            records: self.reclaim.records,
            helper_ready: self.reclaim.helper == Some(colorsync::Helper::Ready),
        };
        let online = crate::mac::cg::online().len();
        // Retiring displays are ended ones that wait for the user to be idle
        // before they go: they cost the budget as much as spares (#286).
        let retiring: Vec<DisplayId> = self.retiring.iter().map(|d| d.id).collect();
        match state.release_for_one_more(online, &retiring, &self.spare_ids(), &old) {
            Ok(release) => {
                self.retiring.retain(|display| {
                    let keep = !release.contains(&display.id);
                    if !keep {
                        crate::lifecycle::note("released", display.id, "retiring, over budget");
                    }
                    keep
                });
                self.spares.retain(|spare| {
                    let keep = !release.contains(&spare.handle.id);
                    if !keep {
                        crate::lifecycle::note("released", spare.handle.id, "spare over budget");
                    }
                    keep
                });
                Ok(())
            }
            Err(refused) => Err(agent_screen_model::budget::refusal(
                online,
                &refused,
                &self.keepers(&old),
            )),
        }
    }

    /// The displays that keep the old side frozen, as a refusal names them
    /// to an agent: a Review Display waits for the user, any other for its
    /// session.
    fn keepers(&self, old: &OldSide) -> Vec<Keeper> {
        old.busy_ids()
            .into_iter()
            .filter_map(|id| self.displays.get(id))
            .map(|d| Keeper {
                id: d.id,
                label: d.label(),
                keeps: if d.is_ended() {
                    Keeps::Review
                } else {
                    Keeps::Session
                },
            })
            .collect()
    }

    /// Ids of every virtual display of this app, spares included: they
    /// take room where displays park. Physical User Displays are excluded.
    pub fn virtual_ids(&self) -> Vec<DisplayId> {
        self.displays
            .parkable_ids()
            .into_iter()
            .chain(self.spares.iter().map(|s| s.handle.id))
            .chain(self.retiring.iter().map(|d| d.id))
            .chain(display::filler_ids())
            .collect()
    }

    /// The screens changed: give each virtual display its desktop picture where it
    /// has none yet. One that has it costs a look and is left alone.
    pub fn relabel(&self) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        for display in self.displays.virtual_displays() {
            crate::mac::app::label_display(display.id, mtm);
        }
    }

    /// Ids of unused spare displays kept for reuse.
    pub fn spare_ids(&self) -> Vec<DisplayId> {
        self.spares.iter().map(|s| s.handle.id).collect()
    }

    fn online_unit_in(id: DisplayId, online: &[DisplayId]) -> Option<u32> {
        online
            .contains(&id)
            .then(|| crate::mac::cg::unit_number(id))
    }

    fn spare_infos_with(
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
    pub fn park_scope(&self) -> ParkScope {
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
    fn note_in_use(&self) {
        display::set_in_use(self.displays.parkable_ids());
    }

    /// The old side as the displays stand now, which every release and
    /// hand-out path asks at the moment it acts, after any await (ADR
    /// 0026): the side, the sessions and the displays' places are read here,
    /// so a change of side during a probe freezes what the probe saw free.
    /// Only the window counts on unused displays come from the last probe,
    /// and one from before the change keeps the whole old side
    /// (`OldSide::unprobed`).
    pub fn old_side(&self) -> OldSide {
        self.note_in_use();
        display::old_side(&self.virtual_ids())
    }

    /// Count the windows on the unused displays, off the UI thread, for
    /// `old_side` and the display worker's plan.
    pub fn probe_strays(scope: &ParkScope) {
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
    pub fn probe_spares(ids: &[DisplayId], scope: &ParkScope) -> SpareSnapshot {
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
    pub fn take_spare_with(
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
    pub fn may_make(&mut self) -> Result<(), Duration> {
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
    pub fn count_made(&mut self) {
        self.made.record(Instant::now());
    }

    /// While the user is idle: release what waited for it, spares kept
    /// longer than `SPARE_LIFE` once displays went unused for `WARM` among
    /// them, and make spares when displays were used lately and fewer than
    /// `READY` are ready. Window and display
    /// queries run off the UI thread.
    fn tidy(&mut self, cx: &mut Context<Self>) {
        if crate::mac::ime::user_idle() < idle().as_secs_f64() {
            return;
        }
        // A display change while an app starts makes Chrome lose the place
        // it was told to open its window at, and open it on the user's
        // screen (#123). The next tidy comes soon enough.
        if !self.launching.is_empty() {
            return;
        }
        // Display sleep comes after a minute of idle too. While the user's
        // displays sleep or the screen is locked, creating or releasing
        // virtual displays can fail to park or stall CoreDisplay/WindowServer
        // (#286, #423).
        if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
            return;
        }
        let spare_ids = self.spare_ids();
        let live_ids = self.displays.parkable_ids();
        let scope = self.park_scope();
        cx.spawn(async move |this, cx| {
            let (online, counts, physical, awake_and_unlocked) = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return (
                            Vec::new(),
                            std::collections::HashMap::new(),
                            std::collections::HashSet::new(),
                            false,
                        );
                    }
                    evacuate_spare_windows(&spare_ids);
                    let online = crate::mac::cg::active_displays();
                    let (counts, physical) = windows::counts_and_physical(&spare_ids);
                    Self::probe_strays(&scope);
                    let ready = crate::mac::cg::users_awake() && !crate::mac::cg::screen_locked();
                    (online, counts, physical, ready)
                })
                .await;
            let _ = this.update(cx, |core, cx| {
                // An app may have started or the screen may have locked while
                // the windows were probed: leave virtual displays untouched
                // until awake and unlocked (#123, #423).
                if !awake_and_unlocked
                    || !core.launching.is_empty()
                    || !crate::mac::cg::users_awake()
                    || crate::mac::cg::screen_locked()
                {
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
            });
        })
        .detach();
    }

    /// Whether a spare display is being made, which changes the displays.
    pub fn making_spare(&self) -> bool {
        self.warming
    }

    /// Make a spare of the size "+" makes, parked like any display.
    fn make_spare(&mut self, cx: &mut Context<Self>) {
        self.warming = true;
        let size = crate::model::DEFAULT_SIZE;
        let (serial, name) = self.next_name((size.0 as u32, size.1 as u32));
        let others = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let spare_name = name.clone();
            let made = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return None;
                    }
                    display::create_spare_parked(
                        spare_name,
                        size.0 as u32,
                        size.1 as u32,
                        serial,
                        others,
                    )
                    .await
                    .ok()
                })
                .await;
            let _ = this.update(cx, |core, cx| {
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
            });
        })
        .detach();
    }

    /// The user left the Viewer: each display hands key focus back to the
    /// user's windows its keys took it from.
    pub fn hand_back_keys(&self) {
        for forwarder in self.forwarders.values() {
            forwarder.hand_back();
        }
    }

    /// The display's input queue, if it has one yet.
    pub fn existing_forwarder(&self, id: DisplayId) -> Option<Forwarder> {
        self.forwarders.get(&id).cloned()
    }

    /// One input queue per display, so each display remembers its own
    /// focused window. The Viewer and the Agent Session of a display share it.
    pub fn forwarder(&mut self, id: DisplayId) -> Forwarder {
        self.forwarders
            .entry(id)
            .or_insert_with(|| Forwarder::for_display(id))
            .clone()
    }

    /// Lifetime-scoped atomic flag that stays `true` only while `(id, lifetime)`
    /// remains the same live display (never turned back on if the display ends,
    /// enters Review, or is replaced by a Spare with the same `DisplayId`).
    pub fn live_flag(
        &mut self,
        id: DisplayId,
        lifetime: u64,
    ) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        if !self.displays.is_same_live_display(id, lifetime) {
            return None;
        }
        Some(
            self.live_flags
                .entry((id, lifetime))
                .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)))
                .clone(),
        )
    }

    fn stop_live_flags(&mut self, id: DisplayId) {
        self.live_flags.retain(|&(d, _), flag| {
            if d == id {
                flag.store(false, std::sync::atomic::Ordering::Release);
                false
            } else {
                true
            }
        });
    }

    /// The serial and name for the next display, of `size` in points. A
    /// test instance's displays must not pass for the user's.
    pub fn next_name(&mut self, size: (u32, u32)) -> (display::Serial, String) {
        let instance = agent_screen_mcp::endpoint::instance();
        let first = if instance.is_some() { 10_001 } else { 1 };
        let serial = display::Serial::lease(first, size);
        let number = serial.get() + 1 - first;
        let name = match instance {
            Some(instance) => format!("Agent Screen {instance} {number}"),
            None => format!("Agent Screen {number}"),
        };
        (serial, name)
    }

    /// Take on a display only after its position is verified. New displays
    /// arrive parked; a reused or resized spare must still be safe.
    pub fn adopt(
        &mut self,
        handle: VirtualDisplay,
        name: String,
        size: (f64, f64),
        owner: Option<Owner>,
        cx: &mut Context<Self>,
    ) -> Option<DisplayId> {
        let id = handle.id;
        let mut virtual_ids = self.virtual_ids();
        virtual_ids.push(id);
        if !display::is_tucked(id, &virtual_ids) {
            log::warn!("display {id}: refusing to adopt an unverified position");
            crate::lifecycle::note("released", id, "unsafe at adoption");
            return None;
        }
        if let Some((serial, slot)) = handle.serial() {
            colorsync::remember(serial, slot, id);
        }
        if let Some(owner) = &owner {
            self.input_queue.register(id, owner);
        }
        self.displays
            .add(id, name, size, owner, DisplayHandle::Virtual(handle));
        if let Some(display) = self.displays.get(id) {
            let _ = crate::web::register_display(id, display.label(), size);
        }
        self.last_used = Some(Instant::now());
        // Its record is new and has all 39 names.
        self.reclaim_soon(cx);
        label_soon(id, cx);
        self.tucked.insert(id);
        self.repark_state
            .note_adopted(id, crate::mac::cg::display_bounds(id));
        cx.notify();
        Some(id)
    }

    /// Attach a physical User Display (`use_display`) for `owner`. Returns
    /// `Ok(true)` if the same session already holds it (reused), `Ok(false)`
    /// if newly attached, or `Err` if another session holds it.
    #[allow(clippy::too_many_arguments)]
    pub fn attach_user_display(
        &mut self,
        id: DisplayId,
        name: String,
        size: (f64, f64),
        owner: Owner,
        purpose: Option<String>,
        expect_secs: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        if let Some(existing) = self.displays.get(id) {
            if existing.is_user_display()
                && existing.is_live()
                && existing.session() == Some(owner.session_key.as_str())
            {
                let connection = owner.connection;
                let session_key = owner.session_key.clone();
                if !self.input_queue.rebind_owner(id, &owner) {
                    return Err("the connection closed".into());
                }
                for token in self.input_queue.drain_retired_element_tokens() {
                    crate::loan::release_direct_element(token);
                }
                if let Some(d) = self.displays.get_mut(id) {
                    d.name = name;
                    d.width = size.0;
                    d.height = size.1;
                    d.disconnected_at_ms = None;
                    if purpose.is_some() {
                        d.purpose = purpose;
                    }
                    if expect_secs.is_some() {
                        d.expect_secs = expect_secs;
                    }
                    if let Some(o) = &mut d.owner {
                        o.connection = connection;
                        o.title = owner.title.clone();
                        o.client = owner.client.clone();
                    }
                }
                self.displays
                    .sessions
                    .note_connection(&session_key, connection);
                cx.notify();
                return Ok(true);
            }
            let holder = existing.label();
            let detail = match (existing.purpose.as_deref(), existing.expect_secs) {
                (Some(p), Some(s)) => format!(" ({p}, ~{s}s)"),
                (Some(p), None) => format!(" ({p})"),
                (None, Some(s)) => format!(" (~{s}s)"),
                (None, None) => String::new(),
            };
            return Err(format!(
                "screen \"{name}\" (screen_id={id}) is currently attached to {holder}{detail}; wait and retry, or work on your own virtual display from create_display"
            ));
        }
        self.input_queue.register(id, &owner);
        self.displays
            .add_user(id, name.clone(), size, owner, DisplayHandle::User);
        if let Some(d) = self.displays.get_mut(id) {
            d.purpose = purpose;
            d.expect_secs = expect_secs;
        }
        crate::lifecycle::note("attached", id, &format!("user display {name}"));
        cx.notify();
        Ok(false)
    }

    /// Rebind any disconnected displays of `key` to open `connection` and
    /// register their new `InputQueue` owners (`H1`, `M1`, `L3`).
    pub(crate) fn rebind_session_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut crate::input_queue::InputQueue,
        closed: &HashSet<u64>,
        key: &str,
        connection: u64,
        now_ms: u64,
    ) -> Vec<DisplayId> {
        if closed.contains(&connection) {
            return Vec::new();
        }
        let rebound = displays.rebind_disconnected(key, connection, now_ms);
        displays.register_queue_owners(&mut input_queue.queue, &rebound);
        rebound
    }

    /// Track an incoming non-debug request on `connection`, rebinding any
    /// disconnect-grace displays when `named_key` is given while rejecting
    /// closed connections (`M1`, `L3`). Returns `(resolved_key, rebound_any)`.
    pub fn begin_session_call(
        &mut self,
        connection: u64,
        named_key: Option<&str>,
        shown: Option<DisplayId>,
        now_ms: u64,
    ) -> (Option<String>, bool) {
        Self::begin_session_call_in(
            &mut self.displays,
            &mut self.input_queue,
            &self.closed,
            &mut self.sessions,
            connection,
            named_key,
            shown,
            now_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_session_call_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut crate::input_queue::InputQueue,
        closed: &HashSet<u64>,
        sessions: &mut HashMap<u64, String>,
        connection: u64,
        named_key: Option<&str>,
        shown: Option<DisplayId>,
        now_ms: u64,
    ) -> (Option<String>, bool) {
        if closed.contains(&connection) {
            return (None, false);
        }
        let mut rebound = false;
        if let Some(k) = named_key {
            sessions.insert(connection, k.to_string());
            rebound =
                !Self::rebind_session_in(displays, input_queue, closed, k, connection, now_ms)
                    .is_empty();
        }
        let key = named_key
            .map(String::from)
            .or_else(|| shown.and_then(|id| displays.get(id)?.session().map(String::from)))
            .or_else(|| sessions.get(&connection).cloned());
        if let Some(ref k) = key {
            displays.sessions.note_call_start(k, now_ms);
        }
        (key, rebound)
    }

    /// Look up and rebind `key`'s latest live display for `createDisplay`
    /// reuse on open `connection`, rejecting closed connections (`M1`, `L3`).
    pub fn reuse_session_display(
        &mut self,
        connection: u64,
        key: &str,
        now_ms: u64,
    ) -> Option<DisplayId> {
        Self::reuse_session_display_in(
            &mut self.displays,
            &mut self.input_queue,
            &self.closed,
            connection,
            key,
            now_ms,
        )
    }

    pub(crate) fn reuse_session_display_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut crate::input_queue::InputQueue,
        closed: &HashSet<u64>,
        connection: u64,
        key: &str,
        now_ms: u64,
    ) -> Option<DisplayId> {
        if closed.contains(&connection) {
            return None;
        }
        let id = displays.for_session(key)?.id;
        Self::rebind_session_in(displays, input_queue, closed, key, connection, now_ms);
        Some(id)
    }

    /// The displays changed. Park any display of ours that left its verified
    /// arrangement immediately without waiting for in-flight Accessibility
    /// window writes (`M3`), then run a serialized window-shift pass (`H1`, `L2`).
    pub fn repark(&mut self, cx: &mut Context<Self>) {
        let virtual_ids = self.virtual_ids();
        // After a change of side, the old side stays frozen while a display
        // there has a session or windows (`arrangement::OldSide`).
        let scope = self.park_scope();
        let now = mono_ms();
        // Every display of ours that was parked: spares and retiring ones
        // too, which no session uses but which still take the pointer if
        // macOS reattaches them next to the user's screen (#286). One whose
        // last try failed waits its turn.
        let parked: Vec<DisplayId> = self
            .displays
            .parkable_ids()
            .into_iter()
            .filter(|id| self.tucked.contains(id))
            .chain(self.spares.iter().map(|s| s.handle.id))
            .chain(self.retiring.iter().map(|d| d.id))
            .collect();
        self.reparks.retain(|id| parked.contains(id));
        let candidates: Vec<(DisplayId, bool)> = parked
            .into_iter()
            .map(|id| (id, self.reparks.due(&id, now)))
            .collect();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                        return None;
                    }
                    Self::probe_strays(&scope);
                    display::configure(move || {
                        // With the user's displays asleep or the screen locked,
                        // no spot can be verified out of their way and
                        // reconfiguring displays can stall CoreDisplay (#286, #423).
                        if !crate::mac::cg::users_awake() || crate::mac::cg::screen_locked() {
                            return None;
                        }
                        park_fillers(&virtual_ids);
                        let mut connected = display::arrangement_connected(&virtual_ids);
                        let mut tucked_ok = Vec::new();
                        let mut retried = Vec::new();
                        for &(id, due) in &candidates {
                            if display::is_tucked(id, &virtual_ids) && connected {
                                tucked_ok.push(id);
                            } else if due {
                                let parked = display::tuck_away(id, &virtual_ids);
                                connected = display::arrangement_connected(&virtual_ids);
                                log::debug!("display {id} was moved; parked again: {parked}");
                                if parked && connected {
                                    tucked_ok.push(id);
                                } else {
                                    retried.push(id);
                                }
                            }
                        }
                        Some((tucked_ok, retried))
                    })
                    .await
                })
                .await;
            let Some((tucked_ok, retried)) = outcome else {
                // Parking was deferred while asleep or locked: do not re-arm
                // the retry timer in a 50 ms loop; wake/unlock handlers call
                // `repark` once the screen is back (#423).
                return;
            };
            let _ = this.update(cx, |core, cx| {
                for id in tucked_ok {
                    core.reparks.succeeded(&id);
                }
                let now = mono_ms();
                for id in retried {
                    core.reparks.failed(id, now);
                    log::info!(
                        "display {id}: parking again failed {} times in a row; tries again in {} ms",
                        core.reparks.failures(&id),
                        core.reparks.next_in(now).unwrap_or(0)
                    );
                }
                core.retry_later(true, cx);
                core.run_repark_shifts(cx);
            });
        })
        .detach();
    }

    /// Run `repark` (`parking`) or `hold_modes` again once the soonest retry
    /// that waits is due: a failure is retried without waiting for the next
    /// display change.
    fn retry_later(&mut self, parking: bool, cx: &mut Context<Self>) {
        let backoff = if parking {
            &self.reparks
        } else {
            &self.remodes
        };
        let set = if parking {
            &mut self.retry_set.0
        } else {
            &mut self.retry_set.1
        };
        let Some(wait) = backoff.next_in(mono_ms()) else {
            return;
        };
        if *set {
            return;
        }
        *set = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait.max(50)))
                .await;
            let _ = this.update(cx, |core, cx| {
                if parking {
                    core.retry_set.0 = false;
                    core.repark(cx);
                } else {
                    core.retry_set.1 = false;
                    core.hold_modes(cx);
                }
            });
        })
        .detach();
    }

    /// Run one serialized pass of window-shift planning and bounded AX writes
    /// (`M3`, `L2`). Overlapping requests coalesce into `rerun`, slow/hung PIDs
    /// skip after their first AX timeout, total write time per pass is capped,
    /// and failed moves retry on subsequent passes.
    fn run_repark_shifts(&mut self, cx: &mut Context<Self>) {
        let adopted = self.displays.parkable_ids();
        let has_retries = self.repark_state.has_pending_retries(&adopted);
        let Some((generation, recorded)) = self.repark_state.begin(&adopted) else {
            return;
        };
        let virtual_ids = self.virtual_ids();
        cx.spawn(async move |this, cx| {
            let (settled_rects, stationary, raw_windows) = cx
                .background_executor()
                .spawn(async move {
                    let (settled_rects, stationary, any_moved) = display::configure(move || {
                        let online = crate::mac::cg::active_displays();
                        let mut settled_rects = Vec::new();
                        let mut any_moved = false;
                        for &(id, old) in &recorded {
                            if display::is_tucked(id, &virtual_ids) {
                                let now = crate::mac::cg::display_bounds(id);
                                if now.width > 0.0
                                    && ((now.x - old.x).abs() > 0.5 || (now.y - old.y).abs() > 0.5)
                                {
                                    any_moved = true;
                                }
                                settled_rects.push((id, now));
                            }
                        }
                        let stationary: Vec<crate::model::Rect> = online
                            .into_iter()
                            .filter(|d| !recorded.iter().any(|(rid, _)| rid == d))
                            .map(crate::mac::cg::display_bounds)
                            .collect();
                        (settled_rects, stationary, any_moved)
                    })
                    .await;
                    let raw_windows = if any_moved || has_retries {
                        windows::all()
                    } else {
                        Vec::new()
                    };
                    (settled_rects, stationary, raw_windows)
                })
                .await;
            #[derive(Clone, Copy)]
            struct ShiftGuard {
                owner: Option<(DisplayId, u64, u64, Option<u64>)>,
                reopen_token: Option<u64>,
                /// Where the window was when this pass sampled it.
                from: Option<crate::model::Rect>,
            }
            let user_areas = stationary.clone();
            let Ok((shifts, shift_guards)) = this.update(cx, |core, _| {
                let live_adopted = core.displays.parkable_ids();
                let owners = core.displays.recorded_owners();
                // `raw_windows` was sampled before `owners`: a Take Back or
                // Keep in between cleared the record but left stale
                // geometry. A window that is the user's never shifts, and a
                // pending retry for it drops (its window is missing below).
                // An unrecorded window already on a User Display stays
                // there (#413).
                let annotated: Vec<_> = raw_windows
                    .iter()
                    .filter(|w| !windows::is_users(w.target.window_id))
                    .filter(|w| {
                        owners.contains_key(&w.target.window_id)
                            || !stationary.iter().any(|r| r.contains(w.bounds.mid()))
                    })
                    .map(|w| {
                        (
                            w.target,
                            w.bounds,
                            owners.get(&w.target.window_id).copied(),
                        )
                    })
                    .collect();
                let (shifts, active_moves) = core.repark_state.plan_shifts(
                    generation,
                    &live_adopted,
                    &settled_rects,
                    &stationary,
                    &annotated,
                );
                let shift_guards: std::collections::HashMap<u32, ShiftGuard> = shifts
                    .iter()
                    .map(|(target, _)| {
                        let wid = target.window_id;
                        let owner = owners.get(&wid).copied().and_then(|owner_id| {
                            let d = core.displays.get(owner_id)?;
                            let ser = d.record_serial(wid)?;
                            Some((owner_id, d.lifetime, ser, d.handing_over_serial(wid)))
                        });
                        let reopen_token = crate::control::agent::reopened_token(*target);
                        let from = raw_windows
                            .iter()
                            .find(|w| w.target == *target)
                            .map(|w| w.bounds);
                        (
                            wid,
                            ShiftGuard {
                                owner,
                                reopen_token,
                                from,
                            },
                        )
                    })
                    .collect();
                for (id, old, now) in active_moves {
                    let on_old = raw_windows
                        .iter()
                        .filter(|w| old.contains(w.bounds.mid()))
                        .count();
                    let on_now = raw_windows
                        .iter()
                        .filter(|w| now.contains(w.bounds.mid()))
                        .count();
                    log::info!(
                        "display {id}: parked origin moved ({:.0},{:.0}) -> ({:.0},{:.0}); windows centered on old={on_old}, new={on_now}, planned shifts={}",
                        old.x,
                        old.y,
                        now.x,
                        now.y,
                        shifts.len()
                    );
                }
                (shifts, shift_guards)
            }) else {
                return;
            };
            let failed = if shifts.is_empty() {
                Vec::new()
            } else {
                cx.background_executor()
                    .spawn(async move {
                        let start = Instant::now();
                        execute_repark_writes(
                            &shifts,
                            Duration::from_millis(1000),
                            || start.elapsed(),
                            |target, next| {
                                let Some(guard) = shift_guards.get(&target.window_id).copied()
                                else {
                                    return Ok(());
                                };
                                // Serialize repark writes in the per-window
                                // move lane and revalidate before every AX
                                // write, retries included, so a Keep commit
                                // or Take Back is never undone (#413). A
                                // skipped write counts as done: its pending
                                // retry drops.
                                windows::in_window_lane(target.window_id, || {
                                    let still_valid = || {
                                        !windows::is_users(target.window_id)
                                            && guard.owner.is_none_or(|(owner_id, lt, ser, ho)| {
                                                windows::has_record_serial(
                                                    owner_id,
                                                    lt,
                                                    target.window_id,
                                                    ser,
                                                    ho,
                                                )
                                            })
                                            && guard.reopen_token.is_none_or(|t| {
                                                crate::control::agent::reopened_can_return(
                                                    target, t,
                                                )
                                            })
                                    };
                                    if !still_valid() {
                                        return Ok(());
                                    }
                                    // The window must still be where this pass
                                    // saw it: one that left meanwhile, such as
                                    // going home, isn't brought back. An
                                    // unrecorded one now on a User Display
                                    // stays there.
                                    let Some(live) = windows::find(target.window_id) else {
                                        return Ok(());
                                    };
                                    let moved_since = guard.from.is_none_or(|from| {
                                        !agent_screen_model::arrangement::same_frame(
                                            &live.bounds,
                                            &from,
                                        )
                                    });
                                    let on_users = guard.owner.is_none()
                                        && user_areas.iter().any(|r| r.contains(live.bounds.mid()));
                                    if moved_since || on_users || !still_valid() {
                                        return Ok(());
                                    }
                                    ax::set_frame_repark_if(target, next, 0.25, still_valid)
                                })
                            },
                        )
                    })
                    .await
            };
            let _ = this.update(cx, |core, cx| {
                let (rerun, first_failures) =
                    core.repark_state.finish_with_failures(generation, &failed);
                for target in first_failures {
                    log::warn!(
                        "repark: window {} (pid {}) failed to shift to its moved display; queued for retry",
                        target.window_id,
                        target.pid
                    );
                }
                let live_adopted = core.displays.parkable_ids();
                if rerun {
                    core.run_repark_shifts(cx);
                } else if core.repark_state.has_pending_retries(&live_adopted) {
                    let max_f = core.repark_state.max_pending_failures(&live_adopted);
                    if max_f < agent_screen_model::arrangement::MAX_PENDING_SHIFT_FAILURES {
                        let secs = 2u64.saturating_pow(max_f.saturating_sub(1).min(4)).min(30);
                        cx.spawn(async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_secs(secs))
                                .await;
                            let _ = this.update(cx, |core, cx| core.run_repark_shifts(cx));
                        })
                        .detach();
                    }
                }
            });
        })
        .detach();
    }

    /// Give each display and spare its size back if it runs at another (issue
    /// #33). WindowServer can switch a virtual display to another of the modes
    /// macOS lists for it, or recall an old mode stored for its serial, such
    /// as 800×500; screenshots and windows on it then no longer fit.
    pub fn hold_modes(&mut self, cx: &mut Context<Self>) {
        let candidates: Vec<(DisplayId, u32, u32)> = self
            .displays
            .virtual_displays()
            .map(|d| (d.id, d.width as u32, d.height as u32))
            .chain(
                self.spares
                    .iter()
                    .map(|s| (s.handle.id, s.size.0 as u32, s.size.1 as u32)),
            )
            .collect();
        let live: Vec<DisplayId> = candidates.iter().map(|c| c.0).collect();
        self.remodes.retain(|id| live.contains(id));
        if candidates.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (matched, wrong) = cx
                .background_executor()
                .spawn(async move {
                    let mut matched = Vec::new();
                    let mut wrong = Vec::new();
                    for (id, width, height) in candidates {
                        let now = crate::mac::cg::display_bounds(id);
                        if (now.width as u32, now.height as u32) == (width, height) {
                            matched.push(id);
                        } else {
                            wrong.push((id, width, height));
                        }
                    }
                    (matched, wrong)
                })
                .await;
            let restore: Vec<(DisplayId, u32, u32)> = this
                .update(cx, |core, cx| {
                    for id in matched {
                        core.remodes.succeeded(&id);
                    }
                    // A wrong mode is tried again after a wait, however
                    // often it came back, until the display runs at its size.
                    let now = mono_ms();
                    let mut out = Vec::new();
                    for (id, width, height) in wrong {
                        if !core.remodes.due(&id, now) {
                            continue;
                        }
                        core.remodes.failed(id, now);
                        out.push((id, width, height));
                    }
                    // Look again once the next try is due, to see whether
                    // this one held.
                    core.retry_later(false, cx);
                    out
                })
                .unwrap_or_default();
            if restore.is_empty() {
                return;
            }
            cx.background_executor()
                .spawn(display::configure(move || {
                    for (id, width, height) in restore {
                        let was = crate::mac::cg::display_bounds(id);
                        let back = display::restore_mode(id, width, height);
                        crate::lifecycle::note(
                            "mode",
                            id,
                            &format!(
                                "ran at {}x{}, wants {width}x{height}, back: {back}",
                                was.width, was.height
                            ),
                        );
                    }
                }))
                .await;
        })
        .detach();
    }

    /// The Agent Session stops using display `id`: by end_display, or the
    /// user closing it. Its other displays go on.
    pub fn end(&mut self, id: DisplayId, reason: EndReason, cx: &mut Context<Self>) {
        if self.displays.end(id, reason) {
            self.finished(&[id], cx);
        }
    }

    /// What the platform does once for each display the model just ended,
    /// whichever way it ended: end_display, the user closing it, or the
    /// session's connection closing, which ends all of its displays
    /// (ADR 0004, ADR 0016).
    fn finished(&mut self, ended: &[DisplayId], cx: &mut Context<Self>) {
        if ended.is_empty() {
            return;
        }
        for &id in ended {
            let enters_review = self
                .displays
                .get(id)
                .is_none_or(|d| d.kind.capabilities().enters_review);
            if let Some(d) = self.displays.get(id)
                && let Some(reason) = d.ended
            {
                let key = d.owner.as_ref().map(|o| o.session_key.as_str());
                crate::lifecycle::ended(id, d.kind, reason, key);
            }
            #[cfg(debug_assertions)]
            crate::mac::cg::clear_user_stage(id);
            crate::web::expire_display(id);
            self.input_queue.end_display(id);
            for token in self.input_queue.drain_retired_element_tokens() {
                crate::loan::release_direct_element(token);
            }
            self.stop_live_flags(id);
            if let Some(forwarder) = self.forwarders.get(&id) {
                forwarder.stop_agent(true);
            }
            crate::control::agent::release_hold(id);
            crate::control::agent::forget_display(id);
            stop_recording(id, cx);
            if !enters_review {
                // Physical User Displays detach cleanly without Review Display,
                // window moves, spares, or ColorSync reclaim.
                if let Some(forwarder) = self.forwarders.remove(&id) {
                    forwarder.stop_agent(true);
                }
                self.displays.remove(id);
                self.elements.retain(|(display, _), _| *display != id);
                continue;
            }
            // An ended display takes no more windows, from catches either.
            // An app it handed to a live display of the session is caught
            // there instead.
            let mut handed: std::collections::BTreeMap<DisplayId, Vec<i32>> = Default::default();
            for (display, catch) in &self.kept_catches {
                if *display == id
                    && let Some(to) = self.displays.starter_of(catch.pid())
                {
                    handed.entry(to).or_default().push(catch.pid());
                }
            }
            self.kept_catches.retain(|(display, _)| *display != id);
            for (to, pids) in handed {
                crate::control::agent::catch_again(cx.entity(), to, pids, cx);
            }
            // A window it took on a visit goes back, and one a session
            // waits for goes on, instead of home (ADR 0030).
            let moving = crate::control::turn::display_ended(self, id);
            if !moving.is_empty() {
                let core = cx.entity();
                cx.spawn(async move |_, cx| crate::control::turn::kick(&core, cx))
                    .detach();
            }
            self.return_handovers(id, &moving, cx);
            crate::control::turn::reconcile_ended_handovers(self, cx);
        }
        cx.notify();
        schedule_sweep(cx);
    }

    /// The user's windows go home as the agent stops using display `id`
    /// (#161), one at a time, as window_access return sends them, each
    /// given back right before its move. With the Transit Display's setting
    /// on, they wait there instead (ADR 0031). Only a window still on the
    /// display moves: one that already left, as one its app put back on the
    /// user's screen, stays where the user has it. A window that can't
    /// leave stays a Handover there, for the dismissal to return. The
    /// display closes once none is left.
    pub(crate) fn defer_end_handover(&mut self, id: DisplayId, window: WindowId) {
        if let Some(d) = self.displays.get(id)
            && d.ended
                .is_some_and(agent_screen_model::model::EndReason::returns_handovers)
            && !self
                .attempted_end_handovers
                .contains(&(id, d.lifetime, window))
        {
            self.deferred_end_handovers.insert((id, d.lifetime, window));
        }
    }

    /// One-shot return for a specific Handover on ended display `id` ONLY if
    /// its end-of-display return was deferred by Window Turn and never yet
    /// attempted (#414).
    pub(crate) fn return_deferred_end_handover(
        &mut self,
        id: DisplayId,
        window: WindowId,
        cx: &mut Context<Self>,
    ) {
        let Some(lt) = self
            .displays
            .get(id)
            .filter(|d| d.is_ended())
            .map(|d| d.lifetime)
        else {
            return;
        };
        if !self.deferred_end_handovers.remove(&(id, lt, window)) {
            return;
        }
        if self.attempted_end_handovers.contains(&(id, lt, window))
            || self.is_returning_handover(id, lt, window)
        {
            return;
        }
        let Some(target) = self
            .displays
            .handovers_at_end(id)
            .into_iter()
            .find(|t| t.window_id == window)
        else {
            return;
        };
        self.return_handover_targets(id, lt, vec![target], cx);
    }

    /// One-shot return for Handovers whose end-of-display return was deferred
    /// only because a Window Turn was still due or in flight (#414). Checks
    /// `turn_leaving` before `handovers_at_end` so an in-flight transfer whose
    /// source record was temporarily removed is never pruned before rollback.
    pub(crate) fn return_deferred_end_handovers(&mut self, cx: &mut Context<Self>) {
        if self.deferred_end_handovers.is_empty() {
            return;
        }
        let pending: Vec<(DisplayId, u64, WindowId)> =
            self.deferred_end_handovers.iter().copied().collect();
        let mut ready: HashMap<(DisplayId, u64), Vec<crate::model::WindowTarget>> = HashMap::new();
        for (id, lt, w) in pending {
            let still_ended = self
                .displays
                .get(id)
                .is_some_and(|d| d.lifetime == lt && d.is_ended());
            if !still_ended {
                self.deferred_end_handovers.remove(&(id, lt, w));
                continue;
            }
            if self.displays.turn_leaving(id).contains(&w) {
                continue;
            }
            self.deferred_end_handovers.remove(&(id, lt, w));
            if self.attempted_end_handovers.contains(&(id, lt, w))
                || self.is_returning_handover(id, lt, w)
            {
                continue;
            }
            if let Some(target) = self
                .displays
                .handovers_at_end(id)
                .into_iter()
                .find(|t| t.window_id == w)
            {
                ready.entry((id, lt)).or_default().push(target);
            }
        }
        for ((id, lt), targets) in ready {
            self.return_handover_targets(id, lt, targets, cx);
        }
    }

    pub(crate) fn return_handovers(
        &mut self,
        id: DisplayId,
        moving: &[u32],
        cx: &mut Context<Self>,
    ) {
        let Some(d) = self.displays.get(id) else {
            return;
        };
        let from_lifetime = d.lifetime;
        let returns = d
            .ended
            .is_some_and(agent_screen_model::model::EndReason::returns_handovers);
        if returns {
            // Defer every Window Turn window leaving or arriving on `id` now,
            // including one whose record was temporarily moved off `id` while
            // its transfer is in flight (`Displays::transfer`), so a rollback
            // onto ended `id` still knows its return was never attempted (#414).
            for &w in moving {
                if !self
                    .attempted_end_handovers
                    .contains(&(id, from_lifetime, w))
                {
                    self.deferred_end_handovers.insert((id, from_lifetime, w));
                }
            }
        }
        let all = self.displays.handovers_at_end(id);
        let mut targets = Vec::new();
        for target in all {
            if moving.contains(&target.window_id) {
                if !self
                    .attempted_end_handovers
                    .contains(&(id, from_lifetime, target.window_id))
                {
                    self.deferred_end_handovers
                        .insert((id, from_lifetime, target.window_id));
                }
            } else if !self
                .attempted_end_handovers
                .contains(&(id, from_lifetime, target.window_id))
                && !self.is_returning_handover(id, from_lifetime, target.window_id)
            {
                self.deferred_end_handovers
                    .remove(&(id, from_lifetime, target.window_id));
                targets.push(target);
            }
        }
        if targets.is_empty() {
            return;
        }
        self.return_handover_targets(id, from_lifetime, targets, cx);
    }

    fn return_handover_targets(
        &mut self,
        id: DisplayId,
        from_lifetime: u64,
        targets: Vec<crate::model::WindowTarget>,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::transit::{Dest, ReturnCause, dest};
        let Some(shell) = crate::ui::shell::current() else {
            return;
        };
        if targets.is_empty() {
            return;
        }
        let wants_transit = self.displays.transit.enabled
            && targets.iter().any(|t| {
                let home = self
                    .displays
                    .get(id)
                    .and_then(|d| d.records.get(&t.window_id))
                    .and_then(|r| r.home.as_ref());
                dest(true, ReturnCause::SessionStopped, home, true) == Dest::Transit
            });
        let from_label = self.displays.get(id).map(|d| d.label()).unwrap_or_default();
        // After this update: sending a window home updates Core too.
        cx.spawn(async move |this, cx| {
            let Some(core) = this.upgrade() else {
                return;
            };
            let transit = if wants_transit {
                crate::transit::open(&core, cx).await
            } else {
                None
            };
            for target in targets {
                let window = target.window_id;
                // Only one still a Handover: the user may have taken it
                // back while an earlier window moved, and a second give-back
                // would race their move.
                let Ok(given) = this.update(cx, |core, _| {
                    let same_display = core
                        .displays
                        .get(id)
                        .is_some_and(|d| d.lifetime == from_lifetime);
                    if same_display && core.displays.turn_leaving(id).contains(&window) {
                        // A Window Turn transfer (or late waiter) claimed this
                        // window while an earlier window returned; defer it even
                        // if `Displays::transfer` temporarily moved its record
                        // off `id` so rollback still returns it once (#414).
                        core.defer_end_handover(id, window);
                        return None;
                    }
                    let eligible = core.displays.get(id).is_some_and(|d| {
                        d.lifetime == from_lifetime && d.handovers().contains(&target)
                    });
                    let given = eligible
                        .then(|| core.displays.give_back(id, target))
                        .flatten();
                    if given.is_some() {
                        core.attempted_end_handovers
                            .insert((id, from_lifetime, window));
                        core.begin_returning_handover(id, from_lifetime, window);
                    }
                    given
                }) else {
                    return;
                };
                let Some(given) = given else {
                    continue;
                };
                let home = given.home();
                // Read again for each window: the user may turn the setting
                // off while an earlier one moves (rule 10).
                let enabled = core.read_with(cx, |c, _| c.displays.transit.enabled);
                if let Some(to) = transit
                    && dest(enabled, ReturnCause::SessionStopped, home.as_ref(), true)
                        == Dest::Transit
                {
                    match crate::transit::send(&core, to, target, home, &from_label, cx).await {
                        crate::transit::Sent::Waits => {
                            let _ = this.update(cx, |core, _| {
                                core.end_returning_handover(id, from_lifetime, window);
                            });
                            log::info!("display {id}: window {window} waits on the Transit Display as the display ended");
                            continue;
                        }
                        crate::transit::Sent::Home(back) => {
                            let Ok(task) = shell
                                .update(cx, |shell, cx| shell.send_home(target, to, Some(*back), cx))
                            else {
                                let _ = this.update(cx, |core, _| {
                                    core.end_returning_handover(id, from_lifetime, window);
                                });
                                return;
                            };
                            let home = task.await;
                            let _ = this.update(cx, |core, _| {
                                core.end_returning_handover(id, from_lifetime, window);
                            });
                            log::info!("display {id}: window {window} went home from the Transit Display as its setting went off: {home}");
                            continue;
                        }
                        crate::transit::Sent::Failed => {}
                    }
                }
                let Ok(task) = shell.update(cx, |shell, cx| {
                    shell.send_home_if_there(target, id, Some(given), cx)
                }) else {
                    let _ = this.update(cx, |core, _| {
                        core.end_returning_handover(id, from_lifetime, window);
                    });
                    return;
                };
                let left = task.await;
                let _ = this.update(cx, |core, _| {
                    core.end_returning_handover(id, from_lifetime, window);
                });
                if left {
                    log::info!("display {id}: window {window} went back to the user as the display ended");
                } else {
                    log::warn!("display {id}: window {window} didn't leave the ended display; it stays a Handover there");
                }
            }
            if transit.is_some() {
                crate::transit::arrived(&core, cx);
            }
            let _ = this.update(cx, |core, cx| core.sweep_ended(cx));
        })
        .detach();
    }

    /// The user takes the display over: by their first input in the
    /// Viewer, Take Over, or by telling the agent in chat. The agent's
    /// input stops and Window Access pauses. False when nothing changed.
    /// The user picked an Autonomy Mode, in Settings or the menu: Ask or
    /// Auto at once, YOLO from the confirmation only (ADR 0025).
    pub fn choose_autonomy(
        &mut self,
        mode: agent_screen_model::autonomy::Mode,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.choose(mode, source);
        if changed {
            self.autonomy_changed(cx);
        }
        changed
    }

    pub fn set_user_displays(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.set_user_displays(on, source);
        if changed {
            if !on {
                let ids: Vec<DisplayId> = self
                    .displays
                    .list
                    .iter()
                    .filter(|d| d.is_user_display())
                    .map(|d| d.id)
                    .collect();
                for id in ids {
                    self.end(id, EndReason::ClosedByUser, cx);
                }
            }
            cx.notify();
        }
        changed
    }

    pub fn set_unrestricted(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.set_unrestricted(on, source);
        if changed {
            self.wake_autonomy_waiters();
            cx.notify();
        }
        changed
    }

    /// Receive a wakeup when the user changes Autonomy Mode or `unrestricted`
    /// while a Window Request card is open (#414).
    pub fn watch_autonomy(&mut self) -> futures::channel::oneshot::Receiver<()> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.autonomy_waiters.push(tx);
        rx
    }

    pub fn begin_returning_handover(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        *self
            .returning_handovers
            .entry((display, lifetime, window))
            .or_insert(0) += 1;
    }

    pub fn end_returning_handover(&mut self, display: DisplayId, lifetime: u64, window: WindowId) {
        if let Some(count) = self
            .returning_handovers
            .get_mut(&(display, lifetime, window))
        {
            if *count <= 1 {
                self.returning_handovers
                    .remove(&(display, lifetime, window));
            } else {
                *count -= 1;
            }
        }
    }

    pub fn is_returning_handover(
        &self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) -> bool {
        self.returning_handovers
            .contains_key(&(display, lifetime, window))
    }

    fn wake_autonomy_waiters(&mut self) {
        for tx in self.autonomy_waiters.drain(..) {
            let _ = tx.send(());
        }
    }

    /// Move the user's displays to `origins` in one display change from
    /// the Displays window, this instance's displays parked off the new
    /// arrangement in the same change (`display::arrange`). Windows on a
    /// display of ours that moved follow it, as after any display change.
    pub fn arrange(
        &mut self,
        tiles: Vec<agent_screen_model::display_drag::Tile>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), display::ArrangeError>> {
        let virtual_ids = self.virtual_ids();
        self.note_in_use();
        cx.spawn(async move |this, cx| {
            let result = display::configure(move || display::arrange(&tiles, &virtual_ids)).await;
            let _ = this.update(cx, |core, cx| core.repark(cx));
            result
        })
    }

    /// The side setting as Settings and the Displays window show it.
    pub fn park_setting(&self) -> agent_screen_model::arrangement::ParkSetting {
        self.park
    }

    /// The user picked Auto, Left or Right (ADR 0026). Left and Right are
    /// kept as the user's pick; Auto takes the side away from Universal
    /// Control's peer, or keeps the side in effect when no link gives
    /// one. True when the setting changed.
    pub fn choose_park(
        &mut self,
        choice: agent_screen_model::arrangement::ParkChoice,
        cx: &mut Context<Self>,
    ) -> bool {
        let next = self.park.chosen(choice, self.uc_recommended);
        if next == self.park {
            return false;
        }
        self.set_park(next, cx);
        if choice == agent_screen_model::arrangement::ParkChoice::Auto {
            self.read_uc(cx);
        }
        true
    }

    /// Keep `next` and park on its side. New displays go there at once,
    /// and the old side's displays too unless one of them has a session
    /// or windows: then the old side stays as it is until none has
    /// (`arrangement::OldSide`).
    fn set_park(
        &mut self,
        next: agent_screen_model::arrangement::ParkSetting,
        cx: &mut Context<Self>,
    ) {
        let moved = next.side != display::side();
        self.park = next;
        crate::park_side::save(next);
        if moved {
            display::switch_side(next.side);
            log::info!(
                "Agent Displays park on the {} now ({})",
                next.side.as_str(),
                next.mode.as_str()
            );
            self.side_switched = true;
            self.repark(cx);
        }
        cx.notify();
    }

    /// Read Universal Control's stored links off the main thread and, in
    /// Auto, follow them: at launch, after a display change, and every
    /// `UC_EVERY`, since a link is stored with no display change. Reads
    /// asked for during one merge into one after it.
    pub fn read_uc(&mut self, cx: &mut Context<Self>) {
        if self.uc_reading.0 {
            self.uc_reading.1 = true;
            return;
        }
        self.uc_reading = (true, false);
        cx.spawn(async move |this, cx| {
            let recommended = cx
                .background_executor()
                .spawn(async move { crate::park_side::recommended() })
                .await;
            let _ = this.update(cx, |core, cx| {
                let again = core.uc_reading.1;
                core.uc_reading = (false, false);
                core.follow_uc(recommended, cx);
                if again {
                    core.read_uc(cx);
                }
            });
        })
        .detach();
    }

    /// What a read of Universal Control's links found. In Auto, the side
    /// moves away from the peer, and the file is written the first time a
    /// peer side is known, so AeroSpace's closet follows. Manual stays;
    /// the Displays window and Settings offer the other side instead.
    pub fn follow_uc(
        &mut self,
        recommended: Option<agent_screen_model::arrangement::Side>,
        cx: &mut Context<Self>,
    ) {
        if self.uc_recommended != recommended {
            self.uc_recommended = recommended;
            cx.notify();
        }
        if let Some(side) = self.park.follow(recommended) {
            log::info!(
                "Universal Control links another Mac on the {}: Agent Displays park on the {}",
                side.other().as_str(),
                side.as_str()
            );
            self.set_park(
                agent_screen_model::arrangement::ParkSetting { side, ..self.park },
                cx,
            );
        } else if recommended.is_some()
            && self.park.mode == agent_screen_model::arrangement::ParkMode::Auto
            && !crate::park_side::saved()
        {
            crate::park_side::save(self.park);
        }
    }

    /// Stop in Auto or YOLO: the chord, the Input Bar's Stop or the menu's.
    /// The mode goes to Ask.
    pub fn stop_autonomy(
        &mut self,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self.autonomy.stop(source);
        if changed {
            self.autonomy_changed(cx);
        }
        changed
    }

    /// The Mac locked or slept, or the session was switched out: YOLO
    /// ends, and the stored mode applies. No restrictions stays on
    /// (ADR 0032). True when YOLO was on.
    pub fn end_yolo(
        &mut self,
        why: agent_screen_model::autonomy::YoloEnd,
        cx: &mut Context<Self>,
    ) -> bool {
        let ended = self.autonomy.end_yolo(why);
        if ended {
            self.autonomy_changed(cx);
        }
        ended
    }

    /// Claim the active Window Request / Auto-wait / Window Turn slot on `id`,
    /// atomically replacing any earlier card or Auto wait on that display so
    /// two actionable requests never coexist (#414).
    pub fn begin_window_request(&mut self, id: DisplayId) -> u64 {
        self.next_window_request_seq += 1;
        let seq = self.next_window_request_seq;
        self.window_request_seq.insert(id, seq);
        self.window_request_atomics
            .entry(id)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)))
            .store(seq, std::sync::atomic::Ordering::Release);
        self.window_waits.remove(&id);
        self.displays.cancel_window_request(id);
        self.window_notes.remove(&id);
        seq
    }

    /// Atomic mirror of `window_request_seq[id]` for off-thread move-lane
    /// validation so a superseded request cannot perform native placement (#414).
    pub fn window_request_atomic(
        &mut self,
        id: DisplayId,
    ) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        let cur = self.window_request_seq.get(&id).copied().unwrap_or(0);
        self.window_request_atomics
            .entry(id)
            .or_insert_with(|| std::sync::Arc::new(std::sync::atomic::AtomicU64::new(cur)))
            .clone()
    }

    /// Whether `seq` is still the latest Window Request / Auto-wait owner on `id`.
    pub fn is_current_window_request(&self, id: DisplayId, seq: u64) -> bool {
        self.window_request_seq.get(&id) == Some(&seq)
    }

    /// Wait in Auto for window `window` to be no longer In Use, as a line
    /// on display `id`. When `expected_seq` is `Some`, fails with `None` if a
    /// newer Window Request or wait superseded `expected_seq`; otherwise claims
    /// a new sequence token (#414).
    pub fn wait_for_window(
        &mut self,
        id: DisplayId,
        window: agent_screen_model::request::NamedWindow,
        expected_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) -> Option<(
        u64,
        u64,
        futures::channel::oneshot::Receiver<crate::autonomy::WaitAnswer>,
    )> {
        let seq = match expected_seq {
            Some(seq) if !self.is_current_window_request(id, seq) => return None,
            Some(seq) => seq,
            None => self.begin_window_request(id),
        };
        self.window_wait_serial += 1;
        let serial = self.window_wait_serial;
        let (wait, rx) = crate::autonomy::WindowWait::new(serial, window);
        self.window_waits.insert(id, wait);
        cx.notify();
        Some((seq, serial, rx))
    }

    /// The wait `serial` on display `id` ended.
    pub fn end_window_wait(&mut self, id: DisplayId, serial: u64, cx: &mut Context<Self>) {
        if self
            .window_waits
            .get(&id)
            .is_some_and(|w| w.serial == serial)
        {
            self.window_waits.remove(&id);
            cx.notify();
        }
    }

    /// Atomically remove wait `serial` on display `id` when Auto commits to
    /// moving the window (#414). Returns `true` only if that exact wait was
    /// still present and unanswered, so a `Keep`/`HandOver` answer or wait
    /// replacement that landed earlier is still observed by the caller.
    pub fn take_unanswered_window_wait(
        &mut self,
        id: DisplayId,
        serial: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .window_waits
            .get(&id)
            .is_some_and(|w| w.serial == serial)
        {
            return false;
        }
        let removed = self.window_waits.remove(&id);
        cx.notify();
        removed.is_some_and(|w| !w.answered())
    }

    /// The user answered display `id`'s waiting line. When `expected_serial` is
    /// `Some`, refuses a stale button click from a replaced wait (#414).
    /// Marks `Keep` synchronously so Auto cannot take the window during an
    /// in-flight activity read.
    pub fn answer_window_wait(
        &mut self,
        id: DisplayId,
        expected_serial: Option<u64>,
        answer: crate::autonomy::WaitAnswer,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut kept_window = None;
        let answered = self.window_waits.get_mut(&id).is_some_and(|w| {
            if expected_serial.is_some_and(|s| w.serial != s) {
                return false;
            }
            let wid = w.window.target.window_id;
            let ok = w.answer(answer);
            if ok && answer == crate::autonomy::WaitAnswer::Keep {
                kept_window = Some(wid);
            }
            ok
        });
        if let Some(wid) = kept_window {
            self.autonomy.keep(wid);
        }
        cx.notify();
        answered
    }

    /// What a change of mode does to work in progress.
    fn autonomy_changed(&mut self, cx: &mut Context<Self>) {
        let mode = self.autonomy.mode();
        crate::autonomy::sync_monitor(mode);
        // To Ask: a grant the mode opened ends, with restoration; waiting
        // requests show the approval card again (ADR 0025).
        if !mode.acts() && self.input_queue.queue.mode_grant().is_some() {
            self.input_queue.revoke();
        }
        self.wake_autonomy_waiters();
        cx.notify();
    }

    pub fn take_over(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let effects = self.displays.begin_takeover(id);
        let changed = !effects.is_empty();
        self.apply(effects, cx);
        changed
    }

    /// The user hands the display back: by Let … Continue in the Viewer or
    /// on the card, or by telling the agent in chat. One action for all of
    /// them. False when the user wasn't in control.
    pub fn hand_back(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let effects = self.displays.end_takeover(id);
        let changed = !effects.is_empty();
        self.apply(effects, cx);
        changed
    }

    /// The user's input on display `id` in the Viewer: it takes the
    /// display over, and the Takeover's watch notes it (ADR 0027).
    pub fn user_touched(&mut self, id: DisplayId, cx: &mut Context<Self>) -> bool {
        let changed = self.take_over(id, cx);
        self.displays
            .note_takeover_input(id, std::time::Instant::now());
        changed
    }

    /// Any input the Viewer forwarded to display `id`, with a press still
    /// `held` after it: the Takeover's watch notes it (ADR 0027).
    pub fn viewer_input(&mut self, id: DisplayId, held: bool) {
        self.displays
            .note_takeover_press(id, std::time::Instant::now(), held);
        crate::transit::viewer_input(self, id);
    }

    /// The agent saw its step done after Done Signal `signal` and ends
    /// the Takeover itself; the hand-back's transition (ADR 0027).
    pub fn agent_resume(
        &mut self,
        id: DisplayId,
        signal: u64,
        reason: &str,
        cx: &mut Context<Self>,
    ) -> Result<agent_screen_model::takeover_end::Signal, agent_screen_model::takeover_end::Refused>
    {
        let (signal, effects) =
            self.displays
                .agent_resume(id, signal, std::time::Instant::now())?;
        log::info!(
            "display {id}: the agent ended the Takeover after a Done Signal ({}): {reason:?}",
            signal.tag()
        );
        self.apply(effects, cx);
        cx.notify();
        Ok(signal)
    }

    /// The user answers display `id`'s request of `kind`, from the card, a
    /// notification or the conversation. The model decides what ends; this
    /// applies what it needs from the platform.
    pub fn answer(
        &mut self,
        id: DisplayId,
        kind: Kind,
        request: Option<RequestId>,
        answer: Answer,
        cx: &mut Context<Self>,
    ) -> Result<(), Unanswered> {
        let what = match &answer {
            Answer::Continue => "continue",
            Answer::Reply(_) => "reply",
            Answer::Give => "give",
            Answer::Keep => "keep",
        };
        let kept_window = if kind == Kind::Window && matches!(answer, Answer::Keep) {
            self.displays
                .get(id)
                .and_then(|d| d.requests.get(Kind::Window))
                .filter(|r| request.is_none_or(|rid| r.id == rid))
                .and_then(|r| match &r.ask {
                    agent_screen_model::request::Ask::Window { window, held }
                        if held.is_none()
                            || held.as_ref().is_some_and(|h| {
                                h.place == agent_screen_model::held::Place::Review
                            }) =>
                    {
                        Some(window.target.window_id)
                    }
                    _ => None,
                })
        } else {
            None
        };
        let effects = self.displays.answer(id, kind, request, answer)?;
        if let Some(wid) = kept_window {
            // Mark Keep synchronously with acceptance so a concurrent Auto/YOLO
            // check or replacement cannot act before `ask_window` resumes (#414).
            self.autonomy.keep(wid);
        }
        log::info!(
            "display {id}: the user answered its {} request: {what}",
            kind.as_str()
        );
        self.apply(effects, cx);
        cx.notify();
        Ok(())
    }

    /// What a request or Takeover transition needs from the platform, once.
    fn apply(&mut self, effects: Vec<Effect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                Effect::Takeover { display, on } => {
                    self.input_queue.takeover(display, on);
                    self.stop_agent_input(display, on);
                    // A window that left the display meanwhile for no
                    // display at all goes back (#319). The Shell moves
                    // windows; it may be the caller, so after this update.
                    if !on && let Some(shell) = crate::ui::shell::current() {
                        cx.defer(move |cx| {
                            let _ =
                                shell.update(cx, |shell, cx| shell.put_back_stranded(display, cx));
                        });
                    }
                }
                // The Shell moves windows; it may be the caller, so after
                // this update. Carry the display's request sequence so a
                // replacement request cancels a stale deferred Hand Over (#414).
                Effect::HandOver { display, target } => {
                    let req_seq = self.window_request_seq.get(&display).copied();
                    if let Some(shell) = crate::ui::shell::current() {
                        cx.defer(move |cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.hand_over_with_seq(target, None, display, false, req_seq, cx)
                            });
                        });
                    }
                }
            }
            cx.notify();
        }
    }

    /// The user took the display over, or handed it back: an agent's
    /// typing or drag in flight stops while they're in control.
    pub fn stop_agent_input(&self, id: DisplayId, stop: bool) {
        // Before anything renders or a card takes the keyboard: the
        // Viewer's composition ends with the Takeover.
        crate::mac::viewer_input::takeover_changed(id, stop);
        crate::mac::recording::note(
            id,
            serde_json::json!({ "action": if stop { "takeoverStart" } else { "takeoverEnd" } }),
        );
        if let Some(forwarder) = self.forwarders.get(&id) {
            forwarder.stop_agent(stop);
        }
        if stop {
            crate::control::agent::release_hold(id);
        }
    }

    pub fn connection_closed(&mut self, connection: u64, cx: &mut Context<Self>) {
        self.drain_dropped_calls();
        #[cfg(debug_assertions)]
        crate::mac::cg::clear_user_stage_connection(connection);
        let grace = disconnect_grace();
        let now_ms = self.elapsed_ms();
        self.release_phone_connection(connection, cx);
        let marked = Self::disconnect_connection_in(
            &mut self.displays,
            &mut self.input_queue,
            &mut self.closed,
            &mut self.closed_order,
            &mut self.sessions,
            connection,
            now_ms,
        );
        if grace.is_zero() {
            let ended = self.displays.expire_disconnected(now_ms, 0);
            self.finished(&ended, cx);
            return;
        }
        if marked > 0 {
            cx.notify();
            let grace_ms = grace.as_millis() as u64;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(grace).await;
                let _ = this.update(cx, |core, cx| {
                    let ended = core
                        .displays
                        .expire_disconnected(core.elapsed_ms(), grace_ms);
                    core.finished(&ended, cx);
                });
            })
            .detach();
        }
    }

    pub(crate) fn disconnect_connection_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut crate::input_queue::InputQueue,
        closed: &mut HashSet<u64>,
        closed_order: &mut std::collections::VecDeque<u64>,
        sessions: &mut HashMap<u64, String>,
        connection: u64,
        now_ms: u64,
    ) -> usize {
        if closed.insert(connection) {
            if closed_order.len() >= agent_screen_model::session::MAX_CLOSED_CONNECTIONS
                && let Some(oldest) = closed_order.pop_front()
            {
                closed.remove(&oldest);
            }
            closed_order.push_back(connection);
        }
        // First, so the queue's requests stop as disconnected, not as
        // their displays ending.
        input_queue.disconnect(connection);
        sessions.remove(&connection);
        let (marked, migrated) = displays.connection_disconnected_with_migrated(connection, now_ms);
        displays.register_queue_owners(&mut input_queue.queue, &migrated);
        marked
    }

    /// Drop a display using an off-thread `SpareSnapshot` (L3). An empty one
    /// stays connected as a spare while there is room; otherwise macOS removes
    /// it with its handle.
    pub fn remove_with(&mut self, id: DisplayId, snap: &SpareSnapshot, cx: &mut Context<Self>) {
        crate::web::expire_display(id);
        self.input_queue.end_display(id);
        #[cfg(debug_assertions)]
        crate::mac::cg::clear_user_stage(id);
        stop_recording(id, cx);
        // Here too, not only in `finished`: a call that was waiting as
        // the display ended may have kept one since. A Spare has none.
        crate::control::agent::forget_display(id);
        // Asked now, while the display still has its session: the probe is
        // from before, and the user may have changed the side since.
        let old = self.old_side();
        self.stop_live_flags(id);
        if let Some(display) = self.displays.remove(id) {
            let handle = match display.handle {
                DisplayHandle::Virtual(handle) => handle,
                DisplayHandle::User => {
                    self.elements.retain(|(display, _), _| *display != id);
                    cx.notify();
                    return;
                }
            };
            let size = (display.width, display.height);
            let is_empty = snap.counts.get(&id).copied().unwrap_or(0) == 0;
            let empty_untwinned = is_empty && snap.untwinned.contains(&id);
            let raw: Vec<_> = self
                .spares
                .iter()
                .map(|s| (s.handle.id, s.size, s.since.elapsed() >= SPARE_LIFE))
                .collect();
            let infos = Self::spare_infos_with(
                &raw,
                &snap.online,
                &snap.counts,
                &snap.physically_occupied,
                &old,
            );
            if old.ending(id, !is_empty).frozen(id) {
                // On the old side while a display there is still busy: it
                // stays, windows and all, and goes with the rest (ADR 0026).
                crate::lifecycle::note("kept", id, "retiring, old side frozen");
                self.retiring.push(handle);
            } else if empty_untwinned && agent_screen_model::spares::pool(&infos) < SPARES {
                crate::lifecycle::note("kept", id, "spare");
                self.spares.push(Spare {
                    handle,
                    name: display.name,
                    size,
                    since: Instant::now(),
                });
            } else if empty_untwinned
                && let Some(evict) = agent_screen_model::spares::retire_instead(
                    &infos,
                    SPARES,
                    Self::online_unit_in(id, &snap.online),
                )
            {
                let higher = self.spares.remove(evict);
                crate::lifecycle::note("kept", higher.handle.id, "retiring");
                self.retiring.push(higher.handle);
                crate::lifecycle::note("kept", id, "spare");
                self.spares.push(Spare {
                    handle,
                    name: display.name,
                    size,
                    since: Instant::now(),
                });
            } else if is_empty {
                // Released once the user is idle, so the Mac doesn't stop
                // drawing while they look.
                crate::lifecycle::note("kept", id, "retiring");
                self.retiring.push(handle);
            } else {
                // Windows left on it go to the user's screen now.
                crate::lifecycle::note("released", id, "");
                self.reclaim_soon(cx);
            }
            if let Some(forwarder) = self.forwarders.remove(&id) {
                forwarder.stop_agent(true);
            }
            self.elements.retain(|(display, _), _| *display != id);
            self.tucked.remove(&id);
            // The old side may have thawed: what waits there crosses.
            if self.side_switched {
                self.repark(cx);
            }
            self.repark_state.remove_display(id);
            self.reparks.succeeded(&id);
            self.remodes.succeeded(&id);
            self.kept_catches.retain(|(display, _)| *display != id);
            self.returning.retain(|(display, _)| *display != id);
            self.pending_returns.remove_display(id);
            self.told.retain(|(display, _)| *display != id);
            self.left_alone.retain(|(display, _)| *display != id);
            // The agents' browser instance goes once its last page has, so
            // it never takes the user's Dock click or links (ADR 0022).
            cx.background_executor()
                .spawn(async { crate::mac::devtools::end_agents(false) })
                .detach();
            cx.notify();
        }
    }

    /// The Transit Display closes once its last window left (ADR 0031).
    pub fn close_transit_if_empty(&mut self, cx: &mut Context<Self>) {
        if self.displays.transit.closes() {
            self.sweep_ended(cx);
        }
    }

    /// Ended displays with no window left close by themselves, and so
    /// does the Transit Display once its last window has left (ADR 0031).
    /// Window and display probes run off the UI thread (L3).
    pub fn sweep_ended(&mut self, cx: &mut Context<Self>) {
        let ended: Vec<DisplayId> = self
            .displays
            .virtual_displays()
            .filter(|d| d.is_ended())
            .map(|d| d.id)
            .collect();
        let transit = self.displays.transit.display;
        let waiting: Vec<WindowId> = self
            .displays
            .transit
            .windows()
            .map(|w| w.target.window_id)
            .collect();
        if ended.is_empty() && transit.is_none() {
            return;
        }
        let mut probe_ids = ended.clone();
        for id in self.spare_ids().into_iter().chain(transit) {
            if !probe_ids.contains(&id) {
                probe_ids.push(id);
            }
        }
        let scope = self.park_scope();
        cx.spawn(async move |this, cx| {
            let (snap, closed) = cx
                .background_executor()
                .spawn(async move {
                    // A window its app closed has left the Transit Display.
                    let closed: Vec<WindowId> = waiting
                        .into_iter()
                        .filter(|&w| crate::mac::cg::window_bounds(w).is_none())
                        .collect();
                    (Self::probe_spares(&probe_ids, &scope), closed)
                })
                .await;
            let _ = this.update(cx, |core, cx| {
                for id in ended {
                    // Still ended: the user may have taken it back meanwhile.
                    if snap.counts.get(&id).copied().unwrap_or(0) == 0
                        && core.displays.get(id).is_some_and(|d| d.is_ended())
                        && !core.displays.turn_waits_on(id)
                    {
                        core.remove_with(id, &snap, cx);
                    }
                }
                let Some(t) = transit.filter(|&t| core.displays.transit.display == Some(t)) else {
                    return;
                };
                for w in closed {
                    log::info!("transit: window {w} closed or its app quit");
                    crate::control::agent::forget_reopened(w);
                    core.displays.forget_on(t, w);
                    core.displays.transit.leave(w);
                    cx.notify();
                }
                // A window still on it, as one on its way home after its
                // record left, keeps it: the sweep after its move closes it.
                if core.displays.transit.closes() && snap.counts.get(&t).copied().unwrap_or(0) == 0
                {
                    log::info!("transit: display {t} is empty and closes");
                    core.remove_with(t, &snap, cx);
                }
            });
        })
        .detach();
    }

    // MARK: Connected phones

    /// Merge freshly discovered phones without dropping live session/Takeover state.
    pub fn sync_phones(
        &mut self,
        discovered: Vec<PhoneInfo>,
        cx: &mut Context<Self>,
    ) -> Vec<PhoneId> {
        let dismissed_before = self.phones.dismissed.clone();
        let persisted_before = self.phones.dismissed_to_json();
        let gone = self.phones.sync(discovered);
        let newly_dismissed: Vec<PhoneId> = self
            .phones
            .dismissed
            .difference(&dismissed_before)
            .cloned()
            .collect();
        if self.phones.dismissed_to_json() != persisted_before {
            save_dismissed_phones(&self.phones);
        }
        for id in gone.iter().chain(newly_dismissed.iter()) {
            crate::phone::released(id);
            self.phone_trees.remove(id);
            self.wake_phone_control(id, serde_json::json!({ "event": "disconnected" }));
        }
        // Fail any access waiters whose requests were removed when the phone disappeared.
        let active_reqs: HashSet<u64> = self.phones.requests.iter().map(|r| r.id).collect();
        let stale: Vec<u64> = self
            .phone_access_waiters
            .keys()
            .copied()
            .filter(|id| !active_reqs.contains(id))
            .collect();
        for req_id in stale {
            if let Some(tx) = self.phone_access_waiters.remove(&req_id) {
                let _ = tx.send(false);
            }
        }
        cx.notify();
        gone
    }

    /// Queue a user approval card for an agent asking to control a phone.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_phone_access(
        &mut self,
        phone_id: PhoneId,
        phone_name: String,
        platform: PhonePlatform,
        is_physical: bool,
        owner: Owner,
        held_by: Option<String>,
        kept_note: bool,
        reason: Option<String>,
        cx: &mut Context<Self>,
    ) -> (u64, futures::channel::oneshot::Receiver<bool>) {
        let req_id = self.phones.enqueue_request(
            phone_id,
            phone_name,
            platform,
            is_physical,
            owner,
            held_by,
            kept_note,
            reason,
        );
        let (tx, rx) = futures::channel::oneshot::channel();
        self.phone_access_waiters.insert(req_id, tx);
        cx.notify();
        (req_id, rx)
    }

    /// Answer a pending phone access approval card (`allow = true` or `false`).
    pub fn answer_phone_access(
        &mut self,
        request_id: u64,
        allow: bool,
        cx: &mut Context<Self>,
    ) -> Option<PhoneId> {
        let req = self.phones.take_request(request_id)?;
        if !allow {
            self.phones.kept.insert(req.phone_id.clone());
        }
        if let Some(tx) = self.phone_access_waiters.remove(&request_id) {
            let _ = tx.send(allow);
        }
        cx.notify();
        Some(req.phone_id)
    }

    /// Cancel a timed-out or withdrawn phone access request without marking the phone Kept.
    pub fn cancel_phone_access(&mut self, request_id: u64, cx: &mut Context<Self>) {
        self.phones.take_request(request_id);
        self.phone_access_waiters.remove(&request_id);
        cx.notify();
    }

    pub fn take_over_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        if self.phones.begin_takeover(phone_id) {
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn hand_back_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        if self.phones.end_takeover(phone_id) {
            self.wake_phone_control(phone_id, serde_json::json!({ "event": "handedBack" }));
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Continue on a phone's Help Card, or the agent relaying the user's
    /// answer: the Help Request ends, and a Takeover with it, and the
    /// agent's wait hears the hand-back.
    pub fn continue_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        let helped = self.phones.clear_help(phone_id);
        let handed = self.phones.end_takeover(phone_id);
        if helped || handed {
            self.wake_phone_control(phone_id, serde_json::json!({ "event": "handedBack" }));
            cx.notify();
        }
        helped || handed
    }

    pub fn disconnect_phone(
        &mut self,
        phone_id: &str,
        by_user: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let had = self.phones.detach(phone_id, by_user);
        self.phone_trees.remove(phone_id);
        // The user may still watch it in the Viewer or Peek: their
        // tunnel stays until those close (`Shell::stop_phone_subscriber`).
        if !crate::phone::shown(phone_id, cx) {
            crate::phone::released(phone_id);
        }
        if had {
            let event = if by_user {
                "disconnectedByUser"
            } else {
                "disconnected"
            };
            self.wake_phone_control(phone_id, serde_json::json!({ "event": event }));
            cx.notify();
        }
        had
    }

    /// Remove `phone_id` (and its mirrored/USB twin if present) from Peek and
    /// agent discovery, detaching any live session, failing pending access
    /// waiters, releasing tunnels, and persisting the dismissal.
    pub fn dismiss_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> Vec<PhoneId> {
        let affected = self.phones.dismiss(phone_id);
        let active_reqs: HashSet<u64> = self.phones.requests.iter().map(|r| r.id).collect();
        let stale: Vec<u64> = self
            .phone_access_waiters
            .keys()
            .copied()
            .filter(|id| !active_reqs.contains(id))
            .collect();
        for req_id in stale {
            if let Some(tx) = self.phone_access_waiters.remove(&req_id) {
                let _ = tx.send(false);
            }
        }
        for id in &affected {
            crate::phone::released(id);
            self.phone_trees.remove(id);
            self.wake_phone_control(id, serde_json::json!({ "event": "disconnectedByUser" }));
        }
        save_dismissed_phones(&self.phones);
        cx.notify();
        affected
    }

    /// Restore a previously removed phone (and its mirrored/USB twin if present).
    pub fn restore_phone(&mut self, phone_id: &str, cx: &mut Context<Self>) -> bool {
        let restored = self.phones.restore(phone_id);
        if restored {
            save_dismissed_phones(&self.phones);
            cx.notify();
        }
        restored
    }

    /// Restore only currently offline removed phone IDs, leaving connected
    /// dismissed devices hidden.
    pub fn restore_offline_phones(&mut self, cx: &mut Context<Self>) -> usize {
        let count = self.phones.restore_offline();
        if count > 0 {
            save_dismissed_phones(&self.phones);
            cx.notify();
        }
        count
    }

    pub fn wait_for_phone_control(
        &mut self,
        phone_id: PhoneId,
    ) -> futures::channel::oneshot::Receiver<serde_json::Value> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.phone_control_waiters
            .entry(phone_id)
            .or_default()
            .push(tx);
        rx
    }

    pub fn wake_phone_control(&mut self, phone_id: &str, payload: serde_json::Value) {
        if let Some(waiters) = self.phone_control_waiters.remove(phone_id) {
            for tx in waiters {
                let _ = tx.send(payload.clone());
            }
        }
    }

    fn release_phone_connection(&mut self, connection: u64, cx: &mut Context<Self>) {
        let cancelled_reqs: Vec<u64> = self
            .phones
            .requests
            .iter()
            .filter(|r| r.owner.connection == connection)
            .map(|r| r.id)
            .collect();
        let released = self.phones.release_connection(connection);
        for req_id in &cancelled_reqs {
            if let Some(tx) = self.phone_access_waiters.remove(req_id) {
                let _ = tx.send(false);
            }
        }
        for id in &released {
            if !crate::phone::shown(id, cx) {
                crate::phone::released(id);
            }
            self.phone_trees.remove(id);
            self.wake_phone_control(id, serde_json::json!({ "event": "disconnected" }));
        }
        if !released.is_empty() || !cancelled_reqs.is_empty() {
            cx.notify();
        }
    }
}

/// A display of `size` for the caller to adopt: a spare first, which costs
/// macOS nothing, else a new one, which every app on the Mac reconfigures
/// for, so only within the display budget. Err with why when a new one is
/// refused; Ok(None) when macOS couldn't make one.
pub async fn make_display(
    core: &Entity<Core>,
    size: (f64, f64),
    cx: &mut AsyncApp,
) -> Result<Option<(VirtualDisplay, String)>, String> {
    let (width, height) = (size.0 as u32, size.1 as u32);
    let (spare_ids, scope) = core.read_with(cx, |c, _| (c.spare_ids(), c.park_scope()));
    let snap = cx
        .background_executor()
        .spawn(async move { Core::probe_spares(&spare_ids, &scope) })
        .await;
    if let Some((handle, name, resize)) = core.update(cx, |c, _| c.take_spare_with(size, &snap)) {
        let others = core.read_with(cx, |c, _| c.virtual_ids());
        if let Some(handle) =
            crate::mac::display::reuse_parked(handle, width, height, resize, others).await
        {
            return Ok(Some((handle, name)));
        }
    }
    // A new display landed on the user's screen, or parking kept failing:
    // another try would change the user's screen again.
    if let Some(why) = crate::mac::display::creation_refusal() {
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
    // so Peek and the Viewer keep drawing meanwhile.
    let (serial, name) = core.update(cx, |c, _| c.next_name((width, height)));
    let others = core.read_with(cx, |c, _| c.virtual_ids());
    let made = cx
        .background_executor()
        .spawn(crate::mac::display::create_parked(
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

/// Sweep after the windows had a moment to go.
fn schedule_sweep(cx: &mut Context<Core>) {
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(600))
            .await;
        let _ = this.update(cx, |core, cx| core.sweep_ended(cx));
    })
    .detach();
}

/// A recording ends with its Agent Session's use of the display. A start
/// still in flight is cancelled here and now, and an active recording is
/// taken out of the registry synchronously on the main thread so a delayed
/// background stop can never hit a successor recording on a reused display ID.
fn stop_recording(id: DisplayId, cx: &mut Context<Core>) {
    if let Some(pending) = crate::mac::recording::take_for_stop(id) {
        cx.background_executor()
            .spawn(async move {
                let _ = pending.finish();
            })
            .detach();
    }
}

/// Once a second while this app has displays, move the system's alerts and
/// prompts that landed on one to the user's main display.
/// Run the ColorSync helper 10 s after launch and every 30 minutes
/// (ADR 0009). Display changes run it too.
pub fn watch_colorsync(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut wait = Duration::from_secs(10);
        loop {
            cx.background_executor().timer(wait).await;
            core.update(cx, |core, cx| core.reclaim_soon(cx));
            wait = RECLAIM_EVERY;
        }
    })
    .detach();
}

/// How long the user must be away before displays change: `IDLE`, or
/// AGENTSCREEN_IDLE_SECS in a test build.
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

/// `TIDY_EVERY`, or AGENTSCREEN_TIDY_SECS in a test build of the isolated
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

/// How often Universal Control's stored links are read again: a link is
/// stored when the user first moves the pointer to the other Mac, which
/// changes no display here.
const UC_EVERY: Duration = Duration::from_secs(30);

/// Read Universal Control's links now and every `UC_EVERY` (`read_uc`).
pub fn watch_uc(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            core.update(cx, |core, cx| core.read_uc(cx));
            cx.background_executor().timer(UC_EVERY).await;
        }
    })
    .detach();
}

/// Releases and the ready spare wait for the user to be idle (`tidy`).
pub fn watch_idle(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(tidy_every()).await;
            core.update(cx, |core, cx| core.tidy(cx));
        }
    })
    .detach();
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
            log::info!(
                "moved stray window {} ({app}) off {what} {from} to user stage {stage}",
                target.window_id
            );
            return true;
        }
        return false;
    }
    if crate::dismissal::give_back(target, None, None) {
        log::info!(
            "moved stray window {} ({app}) off {what} {from} to the user's screen",
            target.window_id
        );
        return true;
    }
    false
}

fn evacuate_spare_windows(spares: &[DisplayId]) {
    static BACKOFF: std::sync::LazyLock<std::sync::Mutex<HashMap<u32, (u32, Instant)>>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
    let now = Instant::now();
    let mut present = HashSet::new();
    for &spare in spares {
        for window in windows::on_display(spare) {
            let wid = window.target.window_id;
            present.insert(wid);
            let skip = BACKOFF
                .lock()
                .ok()
                .and_then(|g| g.get(&wid).copied())
                .is_some_and(|(_, retry_at)| retry_at > now);
            if skip {
                continue;
            }
            if evacuate_window_to_user(window.target, &window.app, spare, "spare") {
                if let Ok(mut g) = BACKOFF.lock() {
                    g.remove(&wid);
                }
            } else if let Ok(mut g) = BACKOFF.lock() {
                let failures = g.get(&wid).map_or(0, |(f, _)| *f).saturating_add(1);
                let secs = 2u64.saturating_pow(failures.min(5)).min(60);
                g.insert(wid, (failures, now + Duration::from_secs(secs)));
                if failures == 1 {
                    log::warn!(
                        "spare {spare}: failed to return stray window {wid} ({}) to the user's screen; backing off {secs}s",
                        window.app
                    );
                }
            }
        }
    }
    if let Ok(mut g) = BACKOFF.lock() {
        g.retain(|wid, _| present.contains(wid));
    }
}

/// Bounded O(1) wake signal for event-driven observers. Pushing into a
/// bounded channel with `try_send` coalesces notifications while active so
/// memory never grows between idle drains.
pub(crate) struct WakeTx(std::sync::Mutex<futures::channel::mpsc::Sender<()>>);

impl WakeTx {
    pub(crate) fn notify(&self) {
        let _ = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_send(());
    }
}

pub(crate) fn wake_channel() -> (WakeTx, futures::channel::mpsc::Receiver<()>) {
    let (tx, rx) = futures::channel::mpsc::channel(1);
    (WakeTx(std::sync::Mutex::new(tx)), rx)
}

pub fn watch_alerts(core: Entity<Core>, cx: &mut App) {
    use futures::StreamExt;
    let (tx, mut rx) = wake_channel();
    cx.observe(&core, move |_, _| {
        tx.notify();
    })
    .detach();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut closet_due = Instant::now();
        loop {
            if core.read_with(cx, |c, _| c.virtual_ids().is_empty()) {
                // AeroSpace's closet is online whenever AeroSpace runs, and
                // a prompt macOS put there stays unseen (#356): it is
                // looked at every few seconds, displays or not.
                let closets = cx
                    .background_executor()
                    .spawn(async { crate::mac::alerts::closets() })
                    .await;
                if !closets.is_empty() {
                    let wait = closet_due.saturating_duration_since(Instant::now());
                    let timer = std::pin::pin!(cx.background_executor().timer(wait));
                    match futures::future::select(rx.next(), timer).await {
                        futures::future::Either::Left((None, _)) => break,
                        // A change, maybe a display: look again.
                        futures::future::Either::Left((Some(()), _)) => {
                            while rx.try_recv().is_ok() {}
                        }
                        futures::future::Either::Right(_) => {
                            closet_due = Instant::now() + CLOSET_LOOK;
                            log_sent_home(
                                cx.background_executor()
                                    .spawn(async { crate::mac::alerts::send_home(&[]) })
                                    .await,
                            );
                        }
                    }
                    continue;
                }
                // Sleep with zero timer wakeups until a display appears.
                if rx.next().await.is_none() {
                    break;
                }
                while rx.try_recv().is_ok() {}
                continue;
            }
            while rx.try_recv().is_ok() {}
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let (ids, spares) = core.read_with(cx, |c, _| (c.virtual_ids(), c.spare_ids()));
            if ids.is_empty() {
                continue;
            }
            let moved = cx
                .background_executor()
                .spawn(async move {
                    evacuate_spare_windows(&spares);
                    crate::mac::alerts::send_home(&ids)
                })
                .await;
            log_sent_home(moved);
        }
    })
    .detach();
}

/// How often the closet is looked at while no Agent Display is open.
const CLOSET_LOOK: Duration = Duration::from_secs(5);

fn log_sent_home(moved: Vec<String>) {
    for alert in moved {
        log::info!(
            "moved the system prompt {alert} from an agent display or the closet to the main display"
        );
    }
}

/// Milliseconds on a clock that only goes forward, for retry waits.
fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Park the kept twins out of the way like any display of Agent Screen's.
pub fn park_fillers(virtual_ids: &[DisplayId]) {
    display::release_fillers_twinning_ours(virtual_ids);
    for id in display::filler_ids() {
        if !display::is_tucked(id, virtual_ids) {
            display::tuck_away(id, virtual_ids);
        }
    }
}

/// Give a new display its desktop picture, whoever made it: the user with
/// "+" or an agent. Off the moment it is made, as macOS lists its screen a
/// little later and takes up to seconds the first time for a serial. A
/// display still without one after these tries gets it at the next screen
/// change (`Core::relabel`), as when macOS mirrored it at first.
fn label_soon(id: DisplayId, cx: &mut Context<Core>) {
    cx.spawn(async move |this, cx| {
        for attempt in 1..=10 {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let Ok(Some(labelled)) = this.update(cx, |core, _| {
                core.displays.get(id)?;
                let mtm = objc2::MainThreadMarker::new()?;
                let labelling = std::time::Instant::now();
                let labelled = crate::mac::app::label_display(id, mtm);
                log::debug!(
                    "display {id}: desktop picture {labelled} in {} ms",
                    labelling.elapsed().as_millis()
                );
                Some(labelled)
            }) else {
                return;
            };
            if labelled {
                return;
            }
            if attempt == 10 {
                log::info!(
                    "display {id}: no desktop picture after 3 s; trying again at the next screen change"
                );
            }
        }
    })
    .detach();
}

/// Execute planned repark window shifts under a total pass time budget (`M3`,
/// `L2`). Stops sending further AX writes to a `pid` in this pass after its
/// first `ReparkMoveError::TimedOut`, and returns every unshifted target so
/// `ReparkState` retries it on a later pass.
fn execute_repark_writes(
    shifts: &[(crate::model::WindowTarget, crate::model::Rect)],
    budget: Duration,
    mut elapsed: impl FnMut() -> Duration,
    mut write_one: impl FnMut(
        crate::model::WindowTarget,
        crate::model::Rect,
    ) -> Result<(), ax::ReparkMoveError>,
) -> Vec<crate::model::WindowTarget> {
    let mut timed_out_pids = HashSet::new();
    let mut failed = Vec::new();
    for (idx, &(target, next)) in shifts.iter().enumerate() {
        if elapsed() >= budget {
            failed.extend(shifts[idx..].iter().map(|&(t, _)| t));
            break;
        }
        if timed_out_pids.contains(&target.pid) {
            failed.push(target);
            continue;
        }
        match write_one(target, next) {
            Ok(()) => {}
            Err(ax::ReparkMoveError::TimedOut) => {
                timed_out_pids.insert(target.pid);
                failed.push(target);
            }
            Err(ax::ReparkMoveError::Failed) => {
                failed.push(target);
            }
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Rect, WindowTarget};

    #[test]
    fn repark_writes_skip_timed_out_pid_and_respect_pass_budget() {
        let shifts = vec![
            (
                WindowTarget {
                    pid: 10,
                    window_id: 1,
                },
                Rect::new(0.0, 0.0, 100.0, 100.0),
            ),
            (
                WindowTarget {
                    pid: 10,
                    window_id: 2,
                },
                Rect::new(0.0, 0.0, 100.0, 100.0),
            ),
            (
                WindowTarget {
                    pid: 20,
                    window_id: 3,
                },
                Rect::new(0.0, 0.0, 100.0, 100.0),
            ),
            (
                WindowTarget {
                    pid: 30,
                    window_id: 4,
                },
                Rect::new(0.0, 0.0, 100.0, 100.0),
            ),
        ];
        let now_ms = std::cell::Cell::new(0u64);
        let mut called = Vec::new();
        let failed = execute_repark_writes(
            &shifts,
            Duration::from_millis(500),
            || Duration::from_millis(now_ms.get()),
            |target, _| {
                called.push(target.window_id);
                match target.window_id {
                    1 => {
                        now_ms.set(now_ms.get() + 250);
                        Err(ax::ReparkMoveError::TimedOut)
                    }
                    3 => {
                        now_ms.set(now_ms.get() + 300);
                        Ok(())
                    }
                    _ => Ok(()),
                }
            },
        );
        // Window 2 of hung pid 10 was skipped without calling AX; window 3 of pid 20
        // ran and succeeded; window 4 hit the 500ms budget cap and was deferred!
        assert_eq!(called, vec![1, 3]);
        assert_eq!(
            failed.into_iter().map(|t| t.window_id).collect::<Vec<_>>(),
            vec![1, 2, 4]
        );
    }

    #[test]
    fn spare_infos_mark_physically_occupied_spare_without_releasing_it_on_tidy() {
        let raw = vec![(9, (1280.0, 800.0), false), (10, (1280.0, 800.0), false)];
        let counts = HashMap::from([(9, 0usize), (10, 0usize)]);
        let mut physical = HashSet::new();
        physical.insert(9);
        let infos = Core::spare_infos_with(&raw, &[], &counts, &physical, &OldSide::default());
        assert!(!infos[0].has_windows);
        assert!(infos[0].physically_covered);
        assert!(!infos[1].physically_covered);
        // `pick_spare` skips covered spare 9 and hands out clean spare 10 (index 1).
        assert_eq!(
            agent_screen_model::spares::pick_spare(&infos, (1280.0, 800.0)),
            Some(1)
        );
        // `keep_spares` keeps both spares so idle `tidy` causes zero churn (M1).
        assert_eq!(
            agent_screen_model::spares::keep_spares(&infos, true, 3, &[]),
            vec![true, true]
        );
    }

    #[test]
    fn core_session_wiring_reregisters_input_queue_owners_and_rejects_closed_connections() {
        use crate::model::Owner;

        let mut displays = Displays::<()>::default();
        let mut input_queue = crate::input_queue::InputQueue::default();
        let mut closed = HashSet::new();
        let mut closed_order = std::collections::VecDeque::new();
        let mut sessions = HashMap::new();

        // Session "s1" creates display 7 on connection 1 and registers in InputQueue.
        let owner1 = Owner {
            session_key: "s1".into(),
            client: "Claude".into(),
            title: "Work".into(),
            connection: 1,
        };
        displays.add(
            7,
            "Agent Screen 1".into(),
            (1280.0, 800.0),
            Some(owner1.clone()),
            (),
        );
        input_queue.register(7, &owner1);
        sessions.insert(1, "s1".into());

        // 1. Overlapping connection 2 joins "s1"; closing connection 1 migrates display 7
        // AND re-registers InputQueue ownership onto connection 2 (`L3` / `RV6`).
        let (started_on_2, _) = Core::begin_session_call_in(
            &mut displays,
            &mut input_queue,
            &closed,
            &mut sessions,
            2,
            Some("s1"),
            None,
            100,
        );
        assert_eq!(started_on_2.as_deref(), Some("s1"));
        assert_eq!(
            Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 2, "s1", 100),
            Some(7)
        );
        let marked = Core::disconnect_connection_in(
            &mut displays,
            &mut input_queue,
            &mut closed,
            &mut closed_order,
            &mut sessions,
            1,
            200,
        );
        assert_eq!(marked, 0);
        assert!(input_queue.owner(7, 2).is_ok());
        assert!(input_queue.owner(7, 1).is_err());

        // Closed connection 1 is rejected by begin_session_call_in, reuse_session_display_in,
        // and rebind_session_in (`L3` / `RV6`).
        assert_eq!(
            Core::begin_session_call_in(
                &mut displays,
                &mut input_queue,
                &closed,
                &mut sessions,
                1,
                Some("s1"),
                Some(7),
                210,
            ),
            (None, false)
        );
        assert_eq!(
            Core::reuse_session_display_in(&mut displays, &mut input_queue, &closed, 1, "s1", 210),
            None
        );

        // 2. Closing connection 2 puts display 7 into disconnect grace; a late call on
        // closed connection 2 cannot rebind it, while open connection 3 rebinds display 7
        // AND re-registers InputQueue ownership onto connection 3 (`L3` / `RV6`).
        let marked_2 = Core::disconnect_connection_in(
            &mut displays,
            &mut input_queue,
            &mut closed,
            &mut closed_order,
            &mut sessions,
            2,
            300,
        );
        assert_eq!(marked_2, 1);
        assert!(
            Core::rebind_session_in(&mut displays, &mut input_queue, &closed, "s1", 2, 350)
                .is_empty()
        );
        let (started_on_3, rebound_3) = Core::begin_session_call_in(
            &mut displays,
            &mut input_queue,
            &closed,
            &mut sessions,
            3,
            Some("s1"),
            Some(7),
            400,
        );
        assert_eq!(started_on_3.as_deref(), Some("s1"));
        assert!(rebound_3);
        assert!(input_queue.owner(7, 3).is_ok());
    }

    #[test]
    fn wake_channel_coalesces_many_notifications_without_unbounded_growth() {
        let (tx, mut rx) = wake_channel();
        for _ in 0..10_000 {
            tx.notify();
        }
        let mut drained = 0usize;
        while rx.try_recv().is_ok() {
            drained += 1;
        }
        // `futures::channel::mpsc::channel(1)` caps capacity at 1 + senders (2).
        assert!((1..=2).contains(&drained));
        assert!(rx.try_recv().is_err());

        tx.notify();
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }
}
