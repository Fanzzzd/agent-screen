use super::{
    AgentPointer, DisplayId, DisplayKind, DisplayRole, Disposition, EndReason, GivenBack, Home,
    Origin, Owner, Record, WindowId, WindowTarget,
};
#[cfg(not(test))]
use crate::prelude::*;
use crate::request::Requests;
use alloc::collections::BTreeMap;

pub struct Display<H> {
    pub id: DisplayId,
    /// Monotonic attachment/creation lifetime assigned by `Displays`.
    /// Distinguishes a reused display id from a detached or ended instance.
    pub lifetime: u64,
    pub kind: DisplayKind,
    pub name: String,
    /// Logical size in points.
    pub width: f64,
    pub height: f64,
    /// None for displays the user created from Peek.
    pub owner: Option<Owner>,
    /// Optional declared purpose for this display (`use_display`, #412).
    pub purpose: Option<String>,
    /// Optional declared duration in seconds (`use_display`, #412).
    pub expect_secs: Option<u64>,
    /// Monotonic timestamp (ms) when `owner.connection` closed, while waiting
    /// out the disconnect grace period before ending (#189).
    pub disconnected_at_ms: Option<u64>,
    /// Kept through a restart of the app, and its session hasn't called
    /// since: no grace period runs while its client's process does.
    pub awaits_client: bool,
    /// How many calls of its session named it.
    pub(super) calls: u64,
    /// Held by each of them that still runs.
    pub running: alloc::sync::Arc<()>,
    /// Set once the owning Agent Session stopped using the display.
    pub ended: Option<EndReason>,
    /// Windows Agent Screen put on this display, by id.
    pub records: BTreeMap<WindowId, Record>,
    /// Processes `launch_app` started for this display. Their windows are
    /// the Agent Session's wherever they open; other apps' may be the user's.
    pub started: alloc::collections::BTreeSet<i32>,
    /// Windows the user took back. They are the user's from then on, even
    /// in an app the agent started.
    pub returned: alloc::collections::BTreeSet<WindowId>,
    /// Original records of windows removed by `give_back`, retained so
    /// stranded Review Display recovery preserves exact origin and home (#414).
    pub returned_records: BTreeMap<WindowId, Record>,
    /// Windows an app the agent started made with no agent action just
    /// before: the user's doing.
    pub(crate) user_made: alloc::collections::BTreeSet<WindowId>,
    /// Apps the agent started that the user took back a window of.
    pub released: alloc::collections::BTreeSet<i32>,
    /// The user is operating the display in the Viewer; agent input is refused.
    pub takeover: bool,
    /// The Takeover's watch for Done Signals (ADR 0027).
    pub(crate) takeover_watch: crate::takeover_end::Watch,
    /// The open Help, Control and Window Requests, and the agent's waits
    /// for the user.
    pub requests: Requests,
    /// Keyboard Borrows running on the display (ADR 0008). Calls can
    /// overlap: one that loses the session's input lock returns while
    /// another still types, so each call returns only its own.
    pub(super) keyboard_borrows: u32,
    pub pointer: Option<AgentPointer>,
    /// The last input's pop-up, even if it closed before the screenshot.
    pub reported_popup: Option<crate::open_menu::ReportedPopup>,
    pub(crate) handover_serial: u64,
    /// Monotonic per-window record version on this display, bumped whenever a
    /// record is claimed, moved, handed over, transferred, or forgotten (#413).
    pub(super) record_serial: BTreeMap<WindowId, u64>,
    pub(super) next_record_serial: u64,
    /// The latest give-back of each window, by serial: only that one's
    /// failure may put the window's record back.
    pub(super) given_back: BTreeMap<WindowId, u64>,
    pub(super) give_back_serial: u64,
    pub(crate) handing_over: BTreeMap<WindowId, u64>,
    /// Windows that went from this display to another Agent Session
    /// (ADR 0017, ADR 0030): no longer its own. Its session hears of them
    /// in `turns`.
    pub given: alloc::collections::BTreeSet<WindowId>,
    /// The platform display. Only held: dropping it removes the display.
    pub handle: H,
}

impl<H> Display<H> {
    pub fn is_virtual(&self) -> bool {
        self.kind == DisplayKind::Virtual
    }

    pub fn is_user_display(&self) -> bool {
        self.kind == DisplayKind::User
    }

    pub fn is_ended(&self) -> bool {
        self.ended.is_some()
    }

    /// The agent is typing through the user's input method, which takes
    /// the user's keyboard for that time (ADR 0008).
    pub fn keyboard_borrowed(&self) -> bool {
        self.keyboard_borrows > 0
    }

    /// A Keyboard Borrow starts.
    pub fn borrow_keyboard(&mut self) {
        self.keyboard_borrows += 1;
    }

    /// A Keyboard Borrow that `borrow_keyboard` started has returned.
    pub fn return_keyboard(&mut self) {
        self.keyboard_borrows = self.keyboard_borrows.saturating_sub(1);
    }

    /// Display Label: "Claude Code · Book flights".
    pub fn label(&self) -> String {
        match &self.owner {
            Some(owner) => owner.label(),
            None => self.name.clone(),
        }
    }

    /// The client's name for copy: "Codex", "Claude Code".
    pub fn agent_name(&self) -> &str {
        self.owner
            .as_ref()
            .map(|o| o.client.as_str())
            .unwrap_or("agent")
    }

    /// The agent has to wait for the user before it carries on.
    pub fn awaits_user(&self) -> bool {
        self.takeover || self.requests.is_open(crate::request::Kind::Help)
    }

    /// The user can click, scroll and type on the display's windows in the
    /// Viewer. A live display's windows take the user's input, which takes
    /// the display over from its agent (`begin_takeover`). A Review or
    /// Disconnected display accepts no agent input, but its windows are
    /// still the user's to use until they close it. Only the Dismissal
    /// sheet over the picture stops the user's input, which the Viewer
    /// decides.
    pub fn user_operable(&self) -> bool {
        match self.ended {
            None => true,
            Some(EndReason::Finished | EndReason::ClosedByUser | EndReason::Disconnected) => true,
        }
    }

    /// When its Disconnect Grace began, while it runs.
    pub fn grace_since_ms(&self) -> Option<u64> {
        self.disconnected_at_ms.filter(|_| !self.awaits_client)
    }

    /// A live Agent Display: an Agent Session still uses it.
    pub fn is_live(&self) -> bool {
        self.owner.is_some() && !self.is_ended()
    }

    /// The Agent Session using this display, while one does.
    pub fn session(&self) -> Option<&str> {
        self.owner
            .as_ref()
            .filter(|_| !self.is_ended())
            .map(|o| o.session_key.as_str())
    }

    /// The owning session's key even after this display entered Review, so
    /// session-wide Take Back / user-made checks cover ended Review Displays
    /// of the same session too (#413).
    pub(crate) fn owner_session(&self) -> Option<&str> {
        self.owner.as_ref().map(|o| o.session_key.as_str())
    }

    /// Who has this display, as `place_window` names it to the session with
    /// key `asking`: the asking session's own live display is Mine, never
    /// another session's (ADR 0016).
    pub fn holder(&self, asking: Option<&str>) -> crate::placement::Holder {
        use crate::placement::Holder;
        if self.is_ended() {
            Holder::Review
        } else if self.owner.is_some() && self.session() == asking {
            Holder::Mine
        } else if self.owner.is_some() {
            Holder::OtherSession
        } else if self.is_virtual() {
            Holder::Unheld
        } else {
            Holder::Other
        }
    }

    /// A live Agent Display no Agent Session holds, such as one the user
    /// made with Peek's +. Its windows are the user's, as on their screen:
    /// `place_window` takes or asks for them as the Autonomy Mode allows (ADR
    /// 0017, amended 2026-12-11).
    pub fn is_unheld(&self) -> bool {
        self.is_virtual() && self.owner.is_none() && !self.is_ended()
    }

    pub(crate) fn bump_record_serial(&mut self, window: WindowId) -> u64 {
        self.next_record_serial += 1;
        let serial = self.next_record_serial;
        self.record_serial.insert(window, serial);
        serial
    }

    pub fn record_serial(&self, window: WindowId) -> Option<u64> {
        self.record_serial.get(&window).copied()
    }

    /// The serial of `target`'s record while the display holds that very
    /// window: not returned, given away or being handed over. A window with
    /// the same number in another process is not it.
    pub fn settled_serial(&self, target: WindowTarget) -> Option<u64> {
        let window = target.window_id;
        self.records
            .get(&window)
            .filter(|r| r.target == target)
            .filter(|_| !self.returned.contains(&window) && !self.given.contains(&window))
            .filter(|_| !self.is_handing_over(window))?;
        self.record_serial(window)
    }

    /// Every window with a `settled_serial`, with it.
    pub fn settled_records(&self) -> Vec<(WindowTarget, u64)> {
        self.records
            .values()
            .filter_map(|r| Some((r.target, self.settled_serial(r.target)?)))
            .collect()
    }

    /// Windows the user made in the display's apps (`Displays::mark_user_made`).
    pub fn user_made(&self) -> &alloc::collections::BTreeSet<WindowId> {
        &self.user_made
    }

    /// The `settled_records` that prove a window is the session's.
    pub fn proven_records(&self) -> Vec<(WindowTarget, u64)> {
        let mut own = self.settled_records();
        own.retain(|(w, _)| self.records[&w.window_id].proven);
        own
    }

    /// Monotonic stamp over record and give-back mutations on this display,
    /// used to reject stale off-thread sweep probes when ownership changes
    /// mid-probe.
    pub fn record_serial_stamp(&self) -> (u64, u64) {
        (self.next_record_serial, self.give_back_serial)
    }

    pub fn is_handing_over(&self, window: WindowId) -> bool {
        self.handing_over.contains_key(&window)
    }

    pub fn handing_over_serial(&self, window: WindowId) -> Option<u64> {
        self.handing_over.get(&window).copied()
    }

    /// Record a window Agent Screen put here, which it saw the session open
    /// or the user hand over. A Handover stays a Handover even if the agent
    /// places the same window again.
    pub fn claim(&mut self, target: WindowTarget, origin: Origin, home: Option<Home>) {
        self.record(target, origin, home, true);
    }

    /// As `claim`, for a window that only its app or its place speaks for.
    /// What proved it before still does.
    pub(super) fn claim_unproven(
        &mut self,
        target: WindowTarget,
        origin: Origin,
        home: Option<Home>,
    ) {
        let proven = self
            .records
            .get(&target.window_id)
            .is_some_and(|r| r.target == target && r.proven);
        self.record(target, origin, home, proven);
    }

    fn record(&mut self, target: WindowTarget, origin: Origin, home: Option<Home>, proven: bool) {
        // Back on this display: no longer given away.
        self.given.remove(&target.window_id);
        if let Some(handed) = self
            .records
            .get_mut(&target.window_id)
            .filter(|r| r.origin == Origin::HandedOver)
        {
            // Placed here again: no longer away on its own.
            handed.left = false;
            handed.pending_recovery = false;
            handed.proven = proven;
            self.bump_record_serial(target.window_id);
            return;
        }
        // Handed over again after a take-back: the agent's once more.
        self.returned.remove(&target.window_id);
        self.returned_records.remove(&target.window_id);
        self.records.insert(
            target.window_id,
            Record {
                target,
                origin,
                disposition: None,
                home,
                left: false,
                pending_recovery: false,
                proven,
            },
        );
        self.bump_record_serial(target.window_id);
    }

    pub fn forget(&mut self, window: WindowId) {
        self.records.remove(&window);
        self.handing_over.remove(&window);
        self.bump_record_serial(window);
    }

    /// The user takes a window back: it leaves the records for good.
    /// Taking one window back makes its app the user's: none of its
    /// windows is the agent's to place any more. `Displays::give_back`
    /// also keeps the session's Window Access off the window and releases
    /// the app on the session's other displays.
    pub(super) fn give_back(&mut self, target: WindowTarget) -> GivenBack {
        let record = self.records.get(&target.window_id).cloned();
        self.forget(target.window_id);
        let was_returned = !self.returned.insert(target.window_id);
        if let Some(ref r) = record {
            self.returned_records.insert(target.window_id, r.clone());
        }
        if self.started.remove(&target.pid) {
            self.released.insert(target.pid);
        }
        self.give_back_serial += 1;
        self.given_back
            .insert(target.window_id, self.give_back_serial);
        GivenBack {
            target,
            record,
            was_returned,
            serial: self.give_back_serial,
            transit: None,
        }
    }

    /// The window of a give-back is still on this display: its app kept it,
    /// or nothing could move it. It shows and works as before, with its
    /// record and home, so the user or the agent can try again. The user's
    /// word still stands for the rest: no Window Access covers the window,
    /// nothing proves it the session's, and its app stays theirs. Nothing changes when the window was placed
    /// here again or given back again meanwhile, or was the user's already
    /// before. True when the window is no longer marked returned.
    pub fn give_back_failed(&mut self, given: GivenBack) -> bool {
        let window = given.target.window_id;
        if given.was_returned
            || self.given_back.get(&window) != Some(&given.serial)
            || self.records.contains_key(&window)
            || !self.returned.remove(&window)
        {
            return false;
        }
        if let Some(mut record) = given.record {
            record.proven = false;
            self.returned_records.remove(&window);
            self.records.insert(window, record);
            self.bump_record_serial(window);
        }
        true
    }

    /// Whether a window off every display is the agent's to place: one of
    /// an app it started, or one this display recorded that has left it,
    /// as when its app put it back on the user's screen (#19, #47). Not
    /// one another display records, the user made while using the app, or
    /// took back.
    pub fn is_stray(&self, target: WindowTarget, recorded_elsewhere: bool) -> bool {
        (self.started.contains(&target.pid) || self.records.contains_key(&target.window_id))
            && !recorded_elsewhere
            && !self.returned.contains(&target.window_id)
            && !self.user_made.contains(&target.window_id)
            && !self.given.contains(&target.window_id)
    }

    /// A stray must also be outside every Agent Display. The platform
    /// supplies the source display's role; ownership still decides whose
    /// window it is and whether another display already records it.
    pub fn is_stray_from(
        &self,
        target: WindowTarget,
        recorded_elsewhere: bool,
        source: DisplayRole,
        held_on_source: bool,
    ) -> bool {
        source != DisplayRole::Closet
            && !(source == DisplayRole::Agent && held_on_source)
            && self.is_stray(target, recorded_elsewhere)
    }

    /// The user's windows on this display, which go back to them.
    pub fn handovers(&self) -> Vec<WindowTarget> {
        self.records
            .values()
            .filter(|r| r.origin == Origin::HandedOver)
            .map(|r| r.target)
            .collect()
    }

    /// Whether the user is in control, which pauses Window Access.
    pub fn access_paused(&self) -> bool {
        self.takeover
    }

    /// The Agent Session's verdict on a window. It can change its mind any time.
    pub fn set_disposition(&mut self, target: WindowTarget, disposition: Disposition) {
        self.records
            .entry(target.window_id)
            .or_insert(Record {
                target,
                origin: Origin::Found,
                disposition: None,
                home: None,
                left: false,
                pending_recovery: false,
                proven: false,
            })
            .disposition = Some(disposition);
    }

    /// Mark a recorded window as waiting for an agent to recover its
    /// placement. Bumps its record serial so older placements can't clear it.
    pub fn set_pending_recovery(&mut self, window: WindowId, pending: bool) -> bool {
        let Some(record) = self.records.get_mut(&window) else {
            return false;
        };
        if record.pending_recovery == pending {
            return true;
        }
        record.pending_recovery = pending;
        self.bump_record_serial(window);
        true
    }
}
