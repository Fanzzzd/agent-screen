//! The app's state on the main thread: Agent Displays with their platform
//! handles, input queues and the latest element trees.

mod autonomy;
mod catches;
mod elements;
pub(crate) mod handover;
pub(crate) mod hooks;
pub(crate) mod kept;
mod launch;
mod lifecycle;
mod phone_catalog;
mod phones;
mod repark;
mod spares;

pub(crate) use handover::EndSeed;
pub(crate) use launch::{DroppedLaunch, LaunchAuth};
pub(crate) use lifecycle::{WakeTx, wake_channel};
pub(crate) use repark::{park_fillers, watch_uc};
pub(crate) use spares::evacuate_window_to_user;
pub(crate) use spares::{heal_claims, make_display, watch_idle};

#[cfg(test)]
mod tests;

use crate::mac::ax;
use crate::mac::colorsync;
use crate::mac::display::{self, VirtualDisplay};
use crate::mac::input::Forwarder;
use crate::mac::windows;
use crate::model::{DisplayId, Displays, WindowId};
use crate::numbers::{Numbers, Traffic};
use agent_screen_model::arrangement::OldSide;
use agent_screen_model::budget::{ColorState, Holds, Keeper, Keeps, MadeLimit, Making, Room};
use agent_screen_model::phone::{PhoneId, Phones};
use agent_screen_model::retry::Backoff;
use gpui::{App, AppContext, AsyncApp, Context, Entity};
pub(crate) use phone_catalog::Catalog;
use rustc_hash::{FxHashMap, FxHashSet};
use spares::{MADE, MADE_WINDOW, evacuate_spare_windows};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Off-thread snapshot of online displays, window counts, and unit-twin status
/// for `take_spare_with` and `remove_with` (L3).
#[derive(Default)]
pub(crate) struct SpareSnapshot {
    pub online: Vec<DisplayId>,
    pub counts: HashMap<DisplayId, usize>,
    pub physically_occupied: HashSet<DisplayId>,
    pub untwinned: FxHashSet<DisplayId>,
}

/// The unused displays whose windows `Core::probe_strays` counts off the UI
/// thread for the old side: spares and ended displays. None before any
/// change of side, when nothing of ours sits on the other side.
pub(crate) struct ParkScope {
    unused: Option<Vec<DisplayId>>,
}

/// An ended display kept connected for the next one of its size. Nothing
/// shows it: it isn't an Agent Display until it's taken.
pub(crate) struct Spare {
    handle: VirtualDisplay,
    name: String,
    size: (f64, f64),
    since: Instant,
}

/// Backing handle for an entry in `Core::displays`: either a virtual
/// display created by Agent Screen or a physical User Display attached
/// through `use_display`.
pub(crate) enum DisplayHandle {
    Virtual(VirtualDisplay),
    User,
}

pub(crate) struct Core {
    pub displays: Displays<DisplayHandle>,
    /// Connected physical and simulated phones (Android ADB, iPhone USB,
    /// iPhone Mirroring, iOS Simulator).
    pub phones: Phones,
    pub(crate) catalog: Catalog,
    pub phone_streams: Entity<crate::phone::stream::PhoneStreams>,
    /// Pending user approval cards for `useDisplay` with `phone`, keyed by request id.
    phone_access_waiters: FxHashMap<u64, futures::channel::oneshot::Sender<Option<PhoneId>>>,
    /// Agent calls waiting in `waitForControl` on a phone handle.
    phone_control_waiters:
        HashMap<PhoneId, Vec<futures::channel::oneshot::Sender<serde_json::Value>>>,
    pub input_queue: agent_screen_model::input_queue::InputQueue,
    /// The user's Autonomy Mode and the Kept Windows (ADR 0025).
    pub autonomy: crate::autonomy::Autonomy,
    /// Window Requests waiting in Auto for a window In Use, by display.
    pub window_waits: FxHashMap<DisplayId, crate::autonomy::WindowWait>,
    window_wait_serial: u64,
    /// Per-display monotonic sequence for active Window Requests / Auto waits
    /// so an older withdrawn request never replaces a newer card (#414).
    window_request_seq: FxHashMap<DisplayId, u64>,
    window_request_atomics: FxHashMap<DisplayId, std::sync::Arc<std::sync::atomic::AtomicU64>>,
    next_window_request_seq: u64,
    /// Why the mode left a display's Window Request to the user, for its
    /// card's line.
    pub window_notes: FxHashMap<DisplayId, crate::autonomy::CardNote>,
    /// Open Window Request tasks waiting to re-evaluate if the user switches
    /// Autonomy Mode or toggles `unrestricted` (#414).
    autonomy_waiters: Vec<futures::channel::oneshot::Sender<()>>,
    /// Ref-counted in-flight Handover returns (`return_handovers` /
    /// `send_home_from`), keyed by `(display, lifetime, window)` so stranded
    /// Review Display recovery never races an active return (#414).
    returning_handovers: handover::in_flight::Moves,
    /// Handovers whose end-of-display return was deferred only because a
    /// Window Turn was still due or in flight (#414). Removed one-shot once
    /// attempted so failed returns stay for dismissal and are never retried.
    deferred_end_handovers: FxHashSet<(DisplayId, u64, WindowId)>,
    /// Handovers on an ended display whose automatic end-of-display return has
    /// already been attempted (`give_back` ran) so a failed return stays for
    /// dismissal and is never retried across later rollbacks or ticks (#414).
    attempted_end_handovers: FxHashSet<(DisplayId, u64, WindowId)>,
    /// Explicit `end_display` transaction states keyed by `(display, lifetime)`.
    pub(crate) end_transactions: agent_screen_model::end_transaction::EndTransactions,
    /// `end_display` calls awaiting settlement of an in-flight transaction.
    end_transaction_waiters:
        FxHashMap<(DisplayId, u64), Vec<futures::channel::oneshot::Sender<()>>>,
    /// Open and Save panels awaiting the next settled return of their hosts
    /// (`handover::panels`).
    end_host_waiters: handover::transaction::EndWaiters,
    /// Panels the end of a display claimed, as they were before.
    panel_claims: handover::PanelClaims,
    /// End-transaction handovers piggybacking on a concurrent user Take Back.
    concurrent_end_return_waits: FxHashSet<(DisplayId, u64, WindowId)>,
    forwarders: FxHashMap<DisplayId, Forwarder>,
    /// Lifetime-scoped live flags flipped permanently to `false` the moment a
    /// display ends, enters Review, or is removed, so off-thread placement,
    /// frame, and AX writes abort right before OS mutation even if a Spare
    /// later reclaims the same `DisplayId`.
    live_flags: FxHashMap<(DisplayId, u64), std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The numbered elements of each window an agent has looked at, by
    /// display. Dropped with the display.
    pub elements: FxHashMap<(DisplayId, WindowId), Numbers<ax::Element>>,
    traffic: FxHashMap<DisplayId, Traffic>,
    /// Connections that have closed. A request from one can still be queued
    /// behind its close, and must not create a display nobody owns.
    pub closed: FxHashSet<u64>,
    closed_order: std::collections::VecDeque<u64>,
    /// The Agent Session each connection created or reused a display for.
    /// A connection may only use displays its session owns.
    pub sessions: FxHashMap<u64, String>,
    /// The MCP process of each session whose kept displays wait for it.
    awaited: std::collections::BTreeMap<String, kept::Client>,
    /// Displays moved to where they stay. Until then a new display can sit
    /// over one of the user's windows parked off screen.
    pub tucked: FxHashSet<DisplayId>,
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
    /// The next pass looks for windows their apps moved off as the displays
    /// changed, however late it runs (`look_for_bounced`).
    bounce_look_due: bool,
    /// Unified launch coordinator tracking active launch tickets, bundle
    /// serialization slots, document watches, and bounded settled history.
    launches: agent_screen_model::launch::LaunchCoordinator,
    /// Thread-safe revocable authorization handles synced with `launches` so
    /// off-thread catches, hidden recovery, and placement guards observe
    /// Takeover, expiry, display end, and process identity synchronously.
    launch_auths: FxHashMap<agent_screen_model::launch::LaunchId, std::sync::Arc<LaunchAuth>>,
    /// Launch tickets whose async future dropped mid-await before settlement.
    pub(crate) dropped_launches: std::sync::Arc<parking_lot::Mutex<Vec<DroppedLaunch>>>,
    /// Catches on apps `launch_app` started, kept while their display lives:
    /// a window such an app opens later, as `TextEdit` does for a second
    /// `open`, goes to the agent's display instead of the user's screen.
    /// One whose app hasn't taken it yet counts too.
    pub(crate) kept_catches: catches::Kept,
    /// For apps the user took back: returns their new windows that open on
    /// the display by themselves.
    pub returning: Vec<(DisplayId, crate::mac::catch::Catch)>,
    /// Take-backs whose returning catch is still to be armed, once the
    /// window is back. A Handover, a later Take Back or the display's
    /// removal meanwhile cancels it.
    pub pending_returns: agent_screen_model::returns::Returns,
    /// Undecided windows of the kept catches already reported to an agent.
    pub told: FxHashSet<(DisplayId, u32)>,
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
    pub dropped_calls: std::sync::Arc<parking_lot::Mutex<Vec<(String, u64)>>>,
    /// When a display was last taken on, new or spare.
    last_used: Option<Instant>,
    /// A spare is being made while the user is idle.
    warming: bool,
    /// When agents' displays were made new, within `MADE_WINDOW`.
    made: MadeLimit,
    /// Displays being made: they count toward the budget before macOS
    /// lists them (#477).
    making: Making,
    reclaim: Reclaim,
    /// A second return waits for the first to check or make the Transit Display.
    pub transit_opening: Option<crate::transit::Opening>,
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
const RECLAIM_EVERY: Duration = Duration::from_mins(30);

impl Core {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let park = crate::park_side::load();
        display::set_side(park.side);
        let mut displays = Displays::default();
        displays.bind_recorded_owners(windows::recorded_owners_handle());
        displays.bind_space_eligible(windows::space_eligible_handle());
        displays.bind_record_serials(windows::record_serials_handle());
        displays.bind_unheld(windows::unheld_handle());
        displays.bind_session_displays(windows::session_displays_handle());
        displays.transit = agent_screen_model::transit::Transit::new(crate::transit::load());
        let phones = Phones::default();
        crate::phone::remote::load_from_store();
        Self {
            displays,
            phones,
            catalog: Catalog::load(),
            phone_streams: cx.new(|_| crate::phone::stream::PhoneStreams::new()),
            phone_access_waiters: FxHashMap::default(),
            phone_control_waiters: HashMap::new(),
            input_queue: agent_screen_model::input_queue::InputQueue::new(crate::autonomy::gate()),
            autonomy: crate::autonomy::Autonomy::load(),
            window_waits: FxHashMap::default(),
            window_wait_serial: 0,
            window_request_seq: FxHashMap::default(),
            window_request_atomics: FxHashMap::default(),
            next_window_request_seq: 0,
            window_notes: FxHashMap::default(),
            autonomy_waiters: Vec::new(),
            returning_handovers: FxHashMap::default(),
            deferred_end_handovers: FxHashSet::default(),
            attempted_end_handovers: FxHashSet::default(),
            end_transactions: agent_screen_model::end_transaction::EndTransactions::new(),
            end_transaction_waiters: FxHashMap::default(),
            end_host_waiters: FxHashMap::default(),
            panel_claims: FxHashMap::default(),
            concurrent_end_return_waits: FxHashSet::default(),
            forwarders: FxHashMap::default(),
            live_flags: FxHashMap::default(),
            elements: FxHashMap::default(),
            traffic: FxHashMap::default(),
            closed: FxHashSet::default(),
            closed_order: std::collections::VecDeque::new(),
            sessions: FxHashMap::default(),
            awaited: std::collections::BTreeMap::default(),
            tucked: FxHashSet::default(),
            repark_state: agent_screen_model::arrangement::ReparkState::default(),
            reparks: Backoff::default(),
            remodes: Backoff::default(),
            retry_set: (false, false),
            bounce_look_due: false,
            launches: agent_screen_model::launch::LaunchCoordinator::new(),
            launch_auths: FxHashMap::default(),
            dropped_launches: std::sync::Arc::default(),
            kept_catches: catches::Kept::default(),
            returning: Vec::new(),
            pending_returns: agent_screen_model::returns::Returns::default(),
            told: FxHashSet::default(),
            left_alone: Vec::new(),
            spares: Vec::new(),
            retiring: Vec::new(),
            side_switched: false,
            park,
            uc_recommended: None,
            uc_reading: (false, false),
            started_at: Instant::now(),
            dropped_calls: std::sync::Arc::default(),
            last_used: None,
            warming: false,
            made: MadeLimit::new(MADE, MADE_WINDOW),
            making: Making::default(),
            reclaim: Reclaim::default(),
            transit_opening: None,
        }
    }

    pub(crate) fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub(crate) fn started_at_instant(&self) -> Instant {
        self.started_at
    }

    pub(crate) fn drain_dropped_calls(&mut self) {
        let mut guard = self.dropped_calls.lock();
        for (key, at_ms) in guard.drain(..) {
            self.displays.sessions.note_call_end(&key, at_ms);
        }
    }

    /// Run the ColorSync helper soon. Without it, count the records.
    pub(crate) fn reclaim_soon(&mut self, cx: &mut Context<Self>) {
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
            let start = this.update(cx, |core, cx| {
                core.reclaim.due = false;
                let Some(change) = core.input_queue.display_geometry().begin_change() else {
                    core.reclaim_soon(cx);
                    return None;
                };
                core.reclaim.running = true;
                Some(change)
            });
            let Ok(Some(change)) = start else {
                return;
            };
            let (helper, result) = cx
                .background_executor()
                .spawn(async move {
                    let _change = change;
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
            this.update(cx, |core, cx| {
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
                        tracing::warn!("ColorSync helper: {error}");
                        crate::lifecycle::line(&format!("colorsync failed: {error}"));
                    }
                }
                if std::mem::take(&mut core.reclaim.again) {
                    core.reclaim_soon(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The helper's state from the last run, if one ran.
    pub(crate) fn colorsync_helper(&self) -> Option<colorsync::Helper> {
        self.reclaim.helper
    }

    /// Whether one display more keeps WindowServer's color request in
    /// time (ADR 0009). Releases spares when that is what it takes.
    /// A display frozen on the old side stays (ADR 0026): the freeze is
    /// asked here, as the displays go, never taken from an earlier probe.
    pub(crate) fn budget_allows(&mut self) -> Result<(), String> {
        let old = self.old_side();
        let state = ColorState {
            records: self.reclaim.records,
            helper_ready: self.reclaim.helper == Some(colorsync::Helper::Ready),
        };
        // Displays being made count too, or parallel calls each find room
        // for one more (#477). Displays released already go before any made.
        let releasing = display::releasing();
        let mut ids = crate::mac::cg::online();
        ids.retain(|id| !releasing.contains(id));
        let serials: Vec<u32> = ids
            .iter()
            .filter(|&&id| crate::mac::cg::is_agent_screen(id))
            .map(|&id| crate::mac::cg::serial(id))
            .collect();
        let online = self.making.counted(ids.len(), &serials);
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
                &self.room(&state, self.making.pending(), old.busy()),
            )),
        }
    }

    /// What holds the Agent Displays online, as a refusal tells an agent:
    /// the ones sessions use, the Review Displays that wait for the user,
    /// the `pending` ones being made, and whether the old side is `frozen`.
    fn room(&self, state: &ColorState, pending: usize, frozen: bool) -> Room {
        let mut room = Room {
            with_helper: state.more_with_helper(),
            making: pending,
            frozen,
            ..Room::default()
        };
        for d in self
            .displays
            .parkable_ids()
            .into_iter()
            .filter_map(|id| self.displays.get(id))
            .filter(|d| d.is_virtual())
        {
            if let Some(holds) = Holds::of(d.is_ended(), d.is_live(), d.owner.is_some()) {
                room.count(d.id, d.label(), holds);
            }
        }
        room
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
    pub(crate) fn virtual_ids(&self) -> Vec<DisplayId> {
        self.displays
            .parkable_ids()
            .into_iter()
            .chain(self.spares.iter().map(|s| s.handle.id))
            .chain(self.retiring.iter().map(|d| d.id))
            .chain(display::filler_ids())
            .collect()
    }

    /// The screens changed: give each virtual display its desktop picture where it
    /// has none yet. One labelled with its picture already is skipped
    /// without asking macOS (`wallpaper::Labels`).
    pub(crate) fn relabel(&self) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        crate::mac::app::forget_labels(&self.virtual_ids());
        for display in self.displays.virtual_displays() {
            crate::mac::app::relabel_display(display.id, mtm);
        }
    }

    /// Merge freshly discovered phones without dropping live session/Takeover state.
    fn sync_selected(&mut self, max_misses: u8, cx: &mut Context<Self>) {
        let gone =
            self.phones
                .sync_with_grace(self.selected_devices(), max_misses, self.elapsed_ms());
        for id in &gone {
            crate::phone::disconnected(id);
            self.wake_phone_control(id, &serde_json::json!({ "event": "disconnected" }));
        }
        let infos: Vec<_> = self
            .phones
            .devices
            .values()
            .map(|p| p.info.clone())
            .collect();
        for info in &infos {
            if !info.available {
                crate::phone::revoke_route_generation(&info.id);
                crate::phone::cancel_pending_viewer_input(&info.id);
            } else if let Some((transport, adb_epoch)) = self.catalog.transport(&info.id) {
                crate::phone::set_verified_transport(&info.id, transport.to_owned(), adb_epoch);
            }
        }
        self.phone_streams.update(cx, |streams, cx| {
            for id in &gone {
                streams.drop_phone(id);
            }
            // A phone set up or invalidated while Peek or the Viewer shows it
            // updates its stream immediately, whichever scan path ran.
            for info in &infos {
                streams.update_info(info, cx);
            }
        });
        self.fail_stale_access_waiters();
        cx.notify();
    }
}

/// Run the ColorSync helper 10 s after launch and every 30 minutes
/// (ADR 0009). Display changes run it too.
pub(crate) fn watch_colorsync(core: Entity<Core>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut wait = Duration::from_secs(10);
        loop {
            cx.background_executor().timer(wait).await;
            core.update(cx, Core::reclaim_soon);
            wait = RECLAIM_EVERY;
        }
    })
    .detach();
}

/// Remove the desktop pictures no display has used for weeks, a minute after
/// launch and then once a day. The installed app does it for every instance,
/// as they share the folder; a test or development instance never does.
pub(crate) fn watch_pictures(cx: &mut App) {
    use crate::mac::app;
    if agent_screen_mcp::endpoint::instance().is_some() {
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut wait = Duration::from_mins(1);
        loop {
            cx.background_executor().timer(wait).await;
            wait = Duration::from_hours(24);
            let unused = cx
                .background_executor()
                .spawn(async { app::unused_pictures() })
                .await;
            if unused.is_empty() {
                continue;
            }
            let online = cx.update(|_| app::Screens::online(objc2::MainThreadMarker::new()?));
            let Some(screens) = online else {
                tracing::info!("kept unused desktop pictures: not every display has a screen");
                continue;
            };
            // The screens come back to be dropped on the main thread.
            let (_screens, removed) = cx
                .background_executor()
                .spawn(async move {
                    let removed = screens.remove_unneeded(&unused);
                    (screens, removed)
                })
                .await;
            if let Some(removed) = removed {
                tracing::info!("removed {removed} unused desktop pictures");
            } else {
                tracing::info!(
                    "kept unused desktop pictures: macOS didn't say what every screen shows"
                );
            }
        }
    })
    .detach();
}

/// Once a second while this app has displays, move the system's alerts and
/// prompts that landed on one to the user's main display.
pub(crate) fn watch_alerts(core: Entity<Core>, cx: &mut App) {
    use futures::StreamExt;
    let (tx, mut rx): (WakeTx, _) = wake_channel();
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
            let (ids, spares, open) = core.read_with(cx, |c, _| {
                let open = !c.displays.parkable_ids().is_empty();
                (c.virtual_ids(), c.spare_ids(), open)
            });
            if ids.is_empty() {
                continue;
            }
            let moved = cx
                .background_executor()
                .spawn(async move {
                    if open {
                        windows::note_at_rest();
                    }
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
        tracing::info!(
            "moved the system prompt {alert} from an agent display or the closet to the main display"
        );
    }
}

/// Give a new display its desktop picture, whoever made it: the user with
/// "+" or an agent. Off the moment it is made, as macOS lists its screen a
/// little later and takes up to seconds the first time for a serial. A
/// display still without one after these tries gets it at the next screen
/// change (`Core::relabel`), as when macOS mirrored it at first. Asking
/// macOS which picture the screen shows runs off the main thread: while
/// it rearranges ten displays that takes up to a second.
fn label_soon(id: DisplayId, cx: &mut Context<Core>) {
    use crate::mac::app::Step;
    crate::mac::app::set_new_display(id, true);
    cx.spawn(async move |this, cx| {
        let done = |cx: &mut AsyncApp| {
            cx.update(|_| crate::mac::app::set_new_display(id, false));
        };
        for attempt in 1..=10 {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let labelling = Instant::now();
            let step = this.update(cx, |core, _| {
                core.displays.get(id)?;
                let mtm = objc2::MainThreadMarker::new()?;
                Some(crate::mac::app::start_label(id, mtm))
            });
            let labelled = match step {
                Ok(Some(Step::Done(labelled))) => Some(labelled),
                Ok(Some(Step::Look(look))) => {
                    let (look, wears) = cx
                        .background_executor()
                        .spawn(async move {
                            let wears = look.wears();
                            (look, wears)
                        })
                        .await;
                    this.update(cx, |core, _| {
                        core.displays.get(id)?;
                        let mtm = objc2::MainThreadMarker::new()?;
                        Some(crate::mac::app::finish_label(look, wears, mtm))
                    })
                    .ok()
                    .flatten()
                }
                _ => None,
            };
            let Some(labelled) = labelled else {
                done(cx);
                return;
            };
            tracing::debug!(
                "display {id}: desktop picture {labelled} in {} ms",
                labelling.elapsed().as_millis()
            );
            if labelled {
                done(cx);
                return;
            }
            if attempt == 10 {
                tracing::info!(
                    "display {id}: no desktop picture after 3 s; trying again at the next screen change"
                );
                done(cx);
            }
        }
    })
    .detach();
}
