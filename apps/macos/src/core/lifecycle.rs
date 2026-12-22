use super::spares::{SPARE_LIFE, SPARES};
use super::{Core, DisplayHandle, EndSeed, Spare, SpareSnapshot, label_soon};
use crate::mac::colorsync;
use crate::mac::display::{self, VirtualDisplay};
use crate::mac::input::Forwarder;
use crate::mac::windows;
use crate::model::{DisplayId, Displays, EndReason, Owner, WindowId, WindowTarget};
use gpui::Context;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::HashSet;
use std::time::{Duration, Instant};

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

impl Core {
    /// The user left the Viewer: each display hands key focus back to the
    /// user's windows its keys took it from.
    pub(crate) fn hand_back_keys(&self) {
        for forwarder in self.forwarders.values() {
            forwarder.hand_back();
        }
    }

    /// The display's input queue, if it has one yet.
    pub(crate) fn existing_forwarder(&self, id: DisplayId) -> Option<Forwarder> {
        self.forwarders.get(&id).cloned()
    }

    /// One input queue per display, so each display remembers its own
    /// focused window. The Viewer and the Agent Session of a display share it.
    pub(crate) fn forwarder(&mut self, id: DisplayId) -> Forwarder {
        let takeover = self.displays.takeover(id);
        self.forwarders
            .entry(id)
            .or_insert_with(|| {
                let forwarder = Forwarder::for_display(id);
                forwarder.takeover(takeover);
                forwarder
            })
            .clone()
    }

    /// Lifetime-scoped atomic flag that stays `true` only while `(id, lifetime)`
    /// remains the same live display (never turned back on if the display ends,
    /// enters Review, or is replaced by a Spare with the same `DisplayId`).
    pub(crate) fn live_flag(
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

    /// Take on a display only after its position is verified. New displays
    /// arrive parked; a reused or resized spare must still be safe.
    pub(crate) fn adopt(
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
            tracing::warn!("display {id}: refusing to adopt an unverified position");
            crate::lifecycle::note("released", id, "unsafe at adoption");
            return None;
        }
        if let Some((serial, slot)) = handle.serial() {
            colorsync::remember(serial, slot, id);
        }
        if let Some(owner) = &owner {
            self.input_queue.register(id, owner);
        }
        self.end_transactions.clear_latest_for_display(id);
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
    #[expect(
        clippy::too_many_arguments,
        reason = "user-display attachment registers display metadata, bounds, and session identity"
    )]
    pub(crate) fn attach_user_display(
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
                        o.title.clone_from(&owner.title);
                        o.client.clone_from(&owner.client);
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
        self.end_transactions.clear_latest_for_display(id);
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
        input_queue: &mut agent_screen_model::input_queue::InputQueue,
        closed: &FxHashSet<u64>,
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
    pub(crate) fn begin_session_call(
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

    #[expect(
        clippy::too_many_arguments,
        reason = "session call bookkeeping updates display state, session metadata, and activity log"
    )]
    pub(crate) fn begin_session_call_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut agent_screen_model::input_queue::InputQueue,
        closed: &FxHashSet<u64>,
        sessions: &mut FxHashMap<u64, String>,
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
    pub(crate) fn reuse_session_display(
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
        input_queue: &mut agent_screen_model::input_queue::InputQueue,
        closed: &FxHashSet<u64>,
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

    /// The Agent Session stops using display `id`: by `end_display`, or the
    /// user closing it. Its other displays go on.
    pub(crate) fn end(&mut self, id: DisplayId, reason: EndReason, cx: &mut Context<Self>) {
        let _ = self.end_with_seed(id, reason, None, cx);
    }

    /// End display `id` with optional pre-probed window metadata captured by
    /// `end_display` before `Displays::end` transfers `d.started`.
    pub(crate) fn end_with_seed(
        &mut self,
        id: DisplayId,
        reason: EndReason,
        seed: Option<EndSeed>,
        cx: &mut Context<Self>,
    ) -> bool {
        if reason == EndReason::ClosedByUser
            && matches!(self.transit_opening, Some(crate::transit::Opening::Checking(d, _)) if d == id)
        {
            self.transit_opening = None;
        }
        if self.displays.end(id, reason) {
            self.finished_with_seed(vec![(id, seed)], cx);
            true
        } else {
            false
        }
    }

    /// What the platform does once for each display the model just ended,
    /// whichever way it ended: `end_display`, the user closing it, or the
    /// session's connection closing, which ends all of its displays
    /// (ADR 0004, ADR 0016).
    fn finished(&mut self, ended: &[DisplayId], cx: &mut Context<Self>) {
        if ended.is_empty() {
            return;
        }
        let entries = ended.iter().map(|&id| (id, None)).collect();
        self.finished_with_seed(entries, cx);
    }

    fn finished_with_seed(
        &mut self,
        ended: Vec<(DisplayId, Option<EndSeed>)>,
        cx: &mut Context<Self>,
    ) {
        if ended.is_empty() {
            return;
        }
        for (id, seed) in ended {
            let enters_review = self
                .displays
                .get(id)
                .is_none_or(|d| d.kind.capabilities().enters_review);
            if let Some(d) = self.displays.get(id)
                && let Some(reason) = d.ended
            {
                let key = d.owner.as_ref().map(|o| o.session_key.as_str());
                crate::lifecycle::ended(id, d.kind, reason, key);
                let lifetime = d.lifetime;
                self.note_launch_display_ended(id, lifetime, Some(reason));
            }
            #[cfg(debug_assertions)]
            crate::mac::cg::clear_user_stage(id);
            crate::web::expire_display(id);
            if let Some(forwarder) = self.forwarders.get(&id) {
                forwarder.stop_agent(true);
            }
            self.input_queue.end_display(id);
            for token in self.input_queue.drain_retired_element_tokens() {
                crate::loan::release_direct_element(token);
            }
            self.stop_live_flags(id);
            super::hooks::release_hold(id);
            super::hooks::forget_display(id);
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
            let mut handed = std::collections::BTreeMap::<DisplayId, Vec<i32>>::new();
            for (display, catch) in &self.kept_catches {
                if *display == id
                    && let Some(to) = self.displays.starter_of(catch.pid())
                {
                    handed.entry(to).or_default().push(catch.pid());
                }
            }
            self.kept_catches.retain(|(display, _)| *display != id);
            for (to, pids) in handed {
                super::hooks::catch_again(cx.entity(), to, pids, cx);
            }
            // A window it took on a visit goes back, and one a session
            // waits for goes on, instead of home (ADR 0030).
            let moving = super::hooks::display_ended_turn(self, id);
            self.start_end_transaction(id, &moving, seed);
            if !moving.is_empty() {
                let core = cx.entity();
                cx.spawn(async move |_, cx| super::hooks::kick_turn(&core, cx))
                    .detach();
            }
            self.return_handovers(id, &moving, cx);
            super::hooks::reconcile_ended_handovers(self, cx);
        }
        cx.notify();
        schedule_sweep(cx);
    }

    /// The user took the display over, or handed it back: an agent's
    /// typing or drag in flight stops while they're in control.
    pub(crate) fn stop_agent_input(
        &mut self,
        id: DisplayId,
        takeover: agent_screen_model::takeover_end::Takeover,
    ) {
        let stop = takeover.on;
        // On Takeover entry, blackout (or fail closed) any active or stopping
        // recording synchronously before viewer input or forwarding activates.
        if stop {
            crate::mac::recording::set_takeover(id, true);
        }
        // Before anything renders or a card takes the keyboard: the
        // Viewer's composition ends with the Takeover.
        crate::mac::viewer_input::takeover_changed(id, stop);
        if !stop {
            crate::mac::recording::set_takeover(id, false);
        }
        crate::mac::recording::note(
            id,
            serde_json::json!({ "action": if stop { "takeoverStart" } else { "takeoverEnd" } }),
        );
        super::handover::publish_takeover(
            self.forwarders.get(&id),
            &mut self.input_queue,
            id,
            takeover,
        );
        if stop {
            super::hooks::release_hold(id);
        }
    }

    pub(crate) fn connection_closed(&mut self, connection: u64, cx: &mut Context<Self>) {
        self.drain_dropped_calls();
        self.drain_dropped_launches();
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
            let grace_ms = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(grace).await;
                this.update(cx, |core, cx| {
                    let ended = core
                        .displays
                        .expire_disconnected(core.elapsed_ms(), grace_ms);
                    core.finished(&ended, cx);
                })
                .ok();
            })
            .detach();
        }
    }

    pub(crate) fn disconnect_connection_in<H>(
        displays: &mut Displays<H>,
        input_queue: &mut agent_screen_model::input_queue::InputQueue,
        closed: &mut FxHashSet<u64>,
        closed_order: &mut std::collections::VecDeque<u64>,
        sessions: &mut FxHashMap<u64, String>,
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
    pub(crate) fn remove_with(
        &mut self,
        id: DisplayId,
        snap: &SpareSnapshot,
        cx: &mut Context<Self>,
    ) {
        crate::web::expire_display(id);
        self.input_queue.end_display(id);
        #[cfg(debug_assertions)]
        crate::mac::cg::clear_user_stage(id);
        stop_recording(id, cx);
        // Here too, not only in `finished`: a call that was waiting as
        // the display ended may have kept one since. A Spare has none.
        super::hooks::forget_display(id);
        // Asked now, while the display still has its session: the probe is
        // from before, and the user may have changed the side since.
        let old = self.old_side();
        self.stop_live_flags(id);
        if let Some(display) = self.displays.remove(id) {
            self.note_launch_display_ended(id, display.lifetime, display.ended);
            self.fail_all_returning_end_handovers(
                id,
                display.lifetime,
                "display was removed before handover return completed",
            );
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
            self.forget_display_windows(id);
            self.tucked.remove(&id);
            // The old side may have thawed: what waits there crosses.
            if self.side_switched {
                self.repark(cx);
            }
            self.repark_state.remove_display(id);
            self.reparks.succeeded(&id);
            self.remodes.succeeded(&id);
            // The agents' browser instance goes once its last page has, so
            // it never takes the user's Dock click or links (ADR 0022).
            cx.background_executor()
                .spawn(async { crate::mac::devtools::end_agents(false) })
                .detach();
            cx.notify();
        }
    }

    pub(super) fn forget_display_windows(&mut self, id: DisplayId) {
        self.elements.retain(|(display, _), _| *display != id);
        self.kept_catches.retain(|(display, _)| *display != id);
        self.returning.retain(|(display, _)| *display != id);
        self.pending_returns.remove_display(id);
        self.told.retain(|(display, _)| *display != id);
        self.left_alone.retain(|(display, _)| *display != id);
    }

    /// The Transit Display closes once its last window left (ADR 0031).
    pub(crate) fn close_transit_if_empty(&mut self, cx: &mut Context<Self>) {
        if self.displays.transit.closes() {
            self.sweep_ended(cx);
        }
    }

    /// Ended displays with no window left close by themselves, and so
    /// does the Transit Display once its last window has left (ADR 0031).
    /// Window and display probes run off the UI thread (L3).
    pub(crate) fn sweep_ended(&mut self, cx: &mut Context<Self>) {
        // Each ended display's recorded windows, less those the user took
        // back or gave away, as end_display lists them: one minimized, of a
        // hidden app or on another Space shows nowhere and still holds it
        // (#453).
        let probes = super::handover::transaction::collect_ended_sweep_probes(
            &self.displays,
            &self.end_transactions,
            &self.returning_handovers,
        );
        let held: Vec<(DisplayId, Vec<WindowTarget>, HashSet<u32>)> = probes
            .iter()
            .map(|p| (p.id, p.recorded.clone(), p.not_its.clone()))
            .collect();
        let transit = self.displays.transit.display;
        let waiting: Vec<WindowTarget> =
            self.displays.transit.windows().map(|w| w.target).collect();
        if probes.is_empty() && transit.is_none() {
            return;
        }
        let mut probe_ids: Vec<DisplayId> = probes.iter().map(|p| p.id).collect();
        for id in self.spare_ids().into_iter().chain(transit) {
            if !probe_ids.contains(&id) {
                probe_ids.push(id);
            }
        }
        let scope = self.park_scope();
        cx.spawn(async move |this, cx| {
            let (snap, closed, away) = cx
                .background_executor()
                .spawn(async move {
                    // A failed return may still be on a hidden Space with
                    // no bounds. Use the same evidence as give-back.
                    let closed: Vec<WindowId> = waiting
                        .into_iter()
                        .filter(|&target| crate::dismissal::window_gone(target))
                        .map(|target| target.window_id)
                        .collect();
                    let snap = Self::probe_spares(&probe_ids, &scope);
                    // Asked only of a display that shows nothing: one
                    // SkyLight call per recorded window off screen.
                    let shown = HashSet::new();
                    let away: FxHashMap<DisplayId, usize> = held
                        .into_iter()
                        .filter(|(id, _, _)| snap.counts.get(id) == Some(&0))
                        .map(|(id, recorded, not_its)| {
                            let n = windows::held_off_screen(id, &recorded, &shown, &not_its);
                            (id, n.len())
                        })
                        .collect();
                    (snap, closed, away)
                })
                .await;
            this.update(cx, |core, cx| {
                for probe in &probes {
                    let id = probe.id;
                    let held_away = away.get(&id).copied().unwrap_or(0);
                    // Asked on every tick while it waits: debug only.
                    if held_away > 0 {
                        tracing::debug!(
                            "display {id}: ended, still holding {held_away} window(s) off screen; it stays for review"
                        );
                    }
                    // Revalidate the captured ownership snapshot so a stale probe
                    // from before a failed Take Back or record restoration never
                    // sweeps the display.
                    if super::handover::transaction::can_sweep_ended_probe(
                        &core.displays,
                        &core.end_transactions,
                        &core.returning_handovers,
                        probe,
                        snap.counts.get(&id).copied(),
                        held_away,
                    ) {
                        core.remove_with(id, &snap, cx);
                    }
                }
                let Some(t) = transit.filter(|&t| core.displays.transit.display == Some(t)) else {
                    return;
                };
                for w in closed {
                    tracing::info!("transit: window {w} closed or its app quit");
                    super::hooks::forget_reopened(w);
                    core.displays.forget_on(t, w);
                    core.displays.transit.leave(w);
                    cx.notify();
                }
                // A window still on it, as one on its way home after its
                // record left, keeps it: the sweep after its move closes it.
                if core.displays.transit.closes() && snap.counts.get(&t) == Some(&0)
                {
                    tracing::info!("transit: display {t} is empty and closes");
                    core.remove_with(t, &snap, cx);
                }
            }).ok();
        })
        .detach();
    }
}

/// Sweep after the windows had a moment to go.
fn schedule_sweep(cx: &mut Context<Core>) {
    cx.spawn(async move |this, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(600))
            .await;
        this.update(cx, Core::sweep_ended).ok();
    })
    .detach();
}

/// A recording ends with its Agent Session's use of the display. A start
/// still in flight is cancelled here and now, and an active recording is
/// taken out of the registry synchronously on the main thread so a delayed
/// background stop can never hit a successor recording on a reused display ID.
fn stop_recording(id: DisplayId, cx: &mut Context<Core>) {
    crate::mac::recording::clear_takeover(id);
    if let Some(pending) = crate::mac::recording::take_for_stop(id) {
        cx.background_executor()
            .spawn(async move {
                let _ = pending.finish();
            })
            .detach();
    }
}

/// Bounded O(1) wake signal for event-driven observers. Pushing into a
/// bounded channel with `try_send` coalesces notifications while active so
/// memory never grows between idle drains.
pub(crate) struct WakeTx(parking_lot::Mutex<futures::channel::mpsc::Sender<()>>);

impl WakeTx {
    pub(crate) fn notify(&self) {
        self.0.lock().try_send(()).ok();
    }
}

pub(crate) fn wake_channel() -> (WakeTx, futures::channel::mpsc::Receiver<()>) {
    let (tx, rx) = futures::channel::mpsc::channel(1);
    (WakeTx(parking_lot::Mutex::new(tx)), rx)
}
