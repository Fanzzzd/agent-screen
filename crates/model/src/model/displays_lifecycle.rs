use super::{Display, DisplayId, DisplayKind, Displays, EndReason, Owner};
#[cfg(not(test))]
use crate::prelude::*;
use crate::request::Requests;
use crate::takeover_end::Watch;
use alloc::collections::{BTreeMap, BTreeSet};

impl<H> Displays<H> {
    /// Re-register `ids` in `queue` using each display's current `Owner` after
    /// a reconnect or overlapping-connection migration (H1).
    pub fn register_queue_owners(&self, queue: &mut crate::input_queue::Queue, ids: &[DisplayId]) {
        for &id in ids {
            if let Some(owner) = self.get(id).and_then(|d| d.owner.as_ref()) {
                let _ = queue.register(owner.session_key.clone(), owner.connection, id);
            }
        }
    }

    pub fn add(
        &mut self,
        id: DisplayId,
        name: String,
        size: (f64, f64),
        owner: Option<Owner>,
        handle: H,
    ) {
        // A spare display comes back under its old id.
        self.endings.forget(id);
        let mut owner = owner;
        if let Some(owner) = &mut owner {
            // Numbered as it joins, so parallel create_display calls of
            // one session never get the same Display Label.
            owner.title = self.distinct_title(&owner.session_key, &owner.title);
            self.sessions.join(&owner.session_key, id);
            self.sessions
                .note_connection(&owner.session_key, owner.connection);
        }
        self.next_lifetime += 1;
        self.list.push(Display {
            id,
            lifetime: self.next_lifetime,
            kind: DisplayKind::Virtual,
            name,
            width: size.0,
            height: size.1,
            owner,
            purpose: None,
            expect_secs: None,
            disconnected_at_ms: None,
            ended: None,
            records: BTreeMap::new(),
            started: BTreeSet::new(),
            returned: BTreeSet::new(),
            returned_records: BTreeMap::new(),
            user_made: BTreeSet::new(),
            released: BTreeSet::new(),
            takeover: false,
            takeover_watch: Watch::default(),
            requests: Requests::default(),
            keyboard_borrows: 0,
            pointer: None,
            handover_serial: 0,
            record_serial: BTreeMap::new(),
            next_record_serial: 0,
            given_back: BTreeMap::new(),
            give_back_serial: 0,
            handing_over: BTreeMap::new(),
            given: BTreeSet::new(),
            handle,
        });
        self.publish_recorded_owners();
    }

    /// Attach a physical User Display (`use_display`). User Displays do not
    /// count toward `Sessions::MAX_LIVE`, are not reused by `create_display`,
    /// and never become Review Displays when detached.
    pub fn add_user(
        &mut self,
        id: DisplayId,
        name: String,
        size: (f64, f64),
        owner: Owner,
        handle: H,
    ) {
        self.endings.forget(id);
        self.sessions
            .note_connection(&owner.session_key, owner.connection);
        self.next_lifetime += 1;
        self.list.push(Display {
            id,
            lifetime: self.next_lifetime,
            kind: DisplayKind::User,
            name,
            width: size.0,
            height: size.1,
            owner: Some(owner),
            purpose: None,
            expect_secs: None,
            disconnected_at_ms: None,
            ended: None,
            records: BTreeMap::new(),
            started: BTreeSet::new(),
            returned: BTreeSet::new(),
            returned_records: BTreeMap::new(),
            user_made: BTreeSet::new(),
            released: BTreeSet::new(),
            takeover: false,
            takeover_watch: Watch::default(),
            requests: Requests::default(),
            keyboard_borrows: 0,
            pointer: None,
            handover_serial: 0,
            record_serial: BTreeMap::new(),
            next_record_serial: 0,
            given_back: BTreeMap::new(),
            give_back_serial: 0,
            handing_over: BTreeMap::new(),
            given: BTreeSet::new(),
            handle,
        });
    }

    /// Remove a display; returns it so the caller can drop its handle.
    pub fn remove(&mut self, id: DisplayId) -> Option<Display<H>> {
        let index = self.list.iter().position(|d| d.id == id)?;
        let mut display = self.list.remove(index);
        if display.is_virtual()
            && let Some(owner) = &display.owner
        {
            self.sessions.leave(&owner.session_key, id);
        }
        display.requests.end();
        // No Window Turn outlives its display: a new one with this id
        // inherits nothing (ADR 0030).
        self.turns.display_removed(id);
        if self.transit.display == Some(id) {
            self.transit.closed();
        }
        self.publish_recorded_owners();
        Some(display)
    }

    pub fn get(&self, id: DisplayId) -> Option<&Display<H>> {
        self.list.iter().find(|d| d.id == id)
    }

    pub fn get_mut(&mut self, id: DisplayId) -> Option<&mut Display<H>> {
        self.list.iter_mut().find(|d| d.id == id)
    }

    /// Whether display `id` is still in the use a call found it in, when
    /// `session` used it: live, and that Agent Session's. A call that
    /// waited asks again before it acts for the display. An id outlives
    /// its display: one that closed empty stays connected as a Spare, and
    /// the next session's display of its size has its id.
    pub fn in_use_by(&self, id: DisplayId, session: Option<&str>) -> bool {
        self.get(id)
            .is_some_and(|d| !d.is_ended() && d.session() == session)
    }

    /// The generation of live display `id`: its `lifetime`, which every new
    /// display and every Spare reclaim takes fresh from a counter that never
    /// repeats. `None` once it ended or is gone.
    pub fn live_generation(&self, id: DisplayId) -> Option<u64> {
        self.get(id).filter(|d| !d.is_ended()).map(|d| d.lifetime)
    }

    /// Whether display `id` is still the live display a call saw with
    /// `generation`. A same-session Spare reclaim keeps the id and the
    /// session, so only the generation tells it from the display that ended.
    pub fn is_same_live_display(&self, id: DisplayId, generation: u64) -> bool {
        self.live_generation(id) == Some(generation)
    }

    /// Why display `id` ended: a listed one's own reason, or the one kept
    /// after it was removed. `None` while it is live, or for an id this
    /// app never ended.
    pub fn ended_reason(&self, id: DisplayId) -> Option<EndReason> {
        match self.get(id) {
            Some(d) => d.ended,
            None => self.endings.get(id).map(|e| e.reason),
        }
    }

    /// Why display `(id, lifetime)` ended, even if handle `id` was later
    /// reused by a newer lifetime (which clears `id` from `endings`).
    pub fn ended_reason_for_lifetime(&self, id: DisplayId, lifetime: u64) -> Option<EndReason> {
        if let Some(d) = self.get(id)
            && d.lifetime == lifetime
        {
            return d.ended;
        }
        self.endings.reason_for_lifetime(lifetime)
    }

    /// A task title none of the session's live displays has: "Book
    /// flights 2" beside "Book flights", so their Display Labels differ.
    pub fn distinct_title(&self, session_key: &str, title: &str) -> String {
        let taken: Vec<&str> = self
            .of_session(session_key)
            .into_iter()
            .filter_map(|id| self.get(id)?.owner.as_ref())
            .map(|o| o.title.as_str())
            .collect();
        if !taken.contains(&title) {
            return title.to_string();
        }
        (2..=taken.len() + 2)
            .map(|n| format!("{title} {n}"))
            .find(|t| !taken.contains(&t.as_str()))
            .unwrap_or_else(|| title.to_string())
    }

    /// Each live display, by id, with its session and the apps it started
    /// that are still its own: what the app's ledger keeps for the next run
    /// (ADR 0021). A Review Display, a display the user closed, and an app
    /// the user took back are left out, so none is handed on after a
    /// restart (ADR 0016).
    pub fn live_apps(&self) -> Vec<(DisplayId, String, Vec<i32>)> {
        let mut out: Vec<_> = self
            .list
            .iter()
            .filter(|d| d.is_virtual())
            .filter_map(|d| {
                let session = d.session()?;
                Some((
                    d.id,
                    session.to_string(),
                    d.started.iter().copied().collect(),
                ))
            })
            .collect();
        out.sort_by_key(|(id, _, _)| *id);
        out
    }

    /// Each live display for the app's crash/restart ledger, including both
    /// virtual Agent Displays (with their started app pids) and attached
    /// physical User Displays (with no owned apps, so nothing is adopted on
    /// restart).
    pub fn live_ledger_entries(&self) -> Vec<(DisplayId, DisplayKind, String, Vec<i32>)> {
        let mut out: Vec<_> = self
            .list
            .iter()
            .filter_map(|d| {
                let session = d.session()?;
                let apps = if d.kind.capabilities().tracks_windows {
                    d.started.iter().copied().collect()
                } else {
                    Vec::new()
                };
                Some((d.id, d.kind, session.to_string(), apps))
            })
            .collect();
        out.sort_by_key(|(id, _, _, _)| *id);
        out
    }

    /// Virtual Agent Displays (live, Review, or user-created from Peek).
    pub fn virtual_displays(&self) -> impl Iterator<Item = &Display<H>> {
        self.list.iter().filter(|d| d.is_virtual())
    }

    /// Ids of live virtual Agent Displays.
    pub fn live_virtual_ids(&self) -> Vec<DisplayId> {
        self.list
            .iter()
            .filter(|d| d.is_virtual() && d.is_live())
            .map(|d| d.id)
            .collect()
    }

    /// Ids of displays that participate in parking / arrangement.
    pub fn parkable_ids(&self) -> Vec<DisplayId> {
        self.list
            .iter()
            .filter(|d| d.kind.capabilities().participates_in_parking)
            .map(|d| d.id)
            .collect()
    }

    /// Attached physical User Displays, in attach order.
    pub fn user_displays(&self) -> impl Iterator<Item = &Display<H>> {
        self.list
            .iter()
            .filter(|d| d.is_user_display() && d.is_live())
    }

    /// An Agent Session's live displays, oldest first.
    pub fn of_session(&self, session_key: &str) -> Vec<DisplayId> {
        self.sessions.live(session_key).to_vec()
    }

    /// The display a session's `create_display` without `new` reuses: its
    /// latest live one.
    pub fn for_session(&self, session_key: &str) -> Option<&Display<H>> {
        self.sessions
            .get(session_key)
            .and_then(crate::session::Session::current)
            .and_then(|id| self.get(id))
    }

    /// Whether displays `a` and `b` are live displays of one Agent Session.
    pub fn same_session(&self, a: DisplayId, b: DisplayId) -> bool {
        let key = |id| self.get(id).and_then(Display::session);
        key(a).is_some() && key(a) == key(b)
    }

    /// The Agent Session stopped using the display. Returns false if it had
    /// already ended. The session's Window Access ends with its last live
    /// display (ADR 0016).
    pub fn end(&mut self, id: DisplayId, reason: EndReason) -> bool {
        let Some(display) = self.get_mut(id) else {
            return false;
        };
        if display.is_ended() {
            return false;
        }
        let kind = display.kind;
        let lifetime = display.lifetime;
        let tracks_windows = kind.capabilities().tracks_windows;
        let key = display.owner.as_ref().map(|o| o.session_key.clone());
        display.disconnected_at_ms = None;
        display.ended = Some(reason);
        display.takeover = false;
        display.pointer = None;
        self.endings.record(id, kind, reason, key.clone());
        self.endings.record_lifetime(lifetime, reason);
        if tracks_windows && let Some(key) = key {
            self.sessions.leave(&key, id);
            // Only the agent's own end_display hands its apps on. A display
            // the user closed keeps them, as their word on that work.
            if reason == EndReason::Finished {
                self.hand_on_apps(id, &key);
            }
        }
        // Every request ends, and every wait hears it.
        self.end_requests(id);
        self.publish_recorded_owners();
        true
    }

    /// Display `id` of session `key` ended by `end_display` while the session goes on: the
    /// apps it started become its latest live display's, with what the
    /// user said of their windows, so their next windows are the session's
    /// strays there and no display holds them against it (ADR 0016). The
    /// windows on `id` keep their records for review; the ones the user
    /// gave to another session stay given (ADR 0017).
    fn hand_on_apps(&mut self, id: DisplayId, key: &str) {
        let Some(to) = self
            .sessions
            .get(key)
            .and_then(crate::session::Session::current)
        else {
            return;
        };
        let Some(from) = self.get_mut(id) else {
            return;
        };
        let started = core::mem::take(&mut from.started);
        let returned = from.returned.clone();
        let user_made = from.user_made.clone();
        let released = from.released.clone();
        // What went to another session goes too, so the app's window stays
        // out of the session's hands there (ADR 0017).
        let given = from.given.clone();
        if let Some(to) = self.get_mut(to) {
            to.started.extend(started);
            to.returned.extend(returned);
            to.user_made.extend(user_made);
            to.released.extend(released);
            to.given.extend(given);
        }
    }

    /// The live display of the session that started app `pid`, as after
    /// its launch display ended and handed the app on.
    pub fn starter_of(&self, pid: i32) -> Option<DisplayId> {
        self.list
            .iter()
            .find(|d| d.is_live() && d.started.contains(&pid))
            .map(|d| d.id)
    }

    /// Holder liveness for live display `id` at monotonic `now_ms`: session key,
    /// idle / call-in-flight / disconnected duration, and connection state (#189).
    pub fn holder_status_at(
        &self,
        id: DisplayId,
        now_ms: u64,
    ) -> Option<crate::session::HolderStatus> {
        use crate::session::{HolderStatus, Liveness};
        let d = self.get(id).filter(|d| d.is_live())?;
        let owner = d.owner.as_ref()?;
        let liveness = if let Some(at) = d.disconnected_at_ms {
            Liveness::Disconnected {
                disconnected_secs: now_ms.saturating_sub(at) / 1000,
            }
        } else if let Some(s) = self.sessions.get(&owner.session_key) {
            if s.in_flight > 0 {
                let busy_secs = s
                    .in_flight_since_ms
                    .map_or(0, |t| now_ms.saturating_sub(t) / 1000);
                Liveness::InFlight { busy_secs }
            } else {
                let idle_secs = s
                    .last_active_ms
                    .map_or(0, |t| now_ms.saturating_sub(t) / 1000);
                Liveness::Idle { idle_secs }
            }
        } else {
            Liveness::Idle { idle_secs: 0 }
        };
        Some(HolderStatus {
            session_key: owner.session_key.clone(),
            liveness,
        })
    }

    /// Mark every live display owned by `connection` as disconnected at
    /// `now_ms`, starting its grace period before expiry (#189). If another
    /// open connection has already spoken for the display's session (ADR 0016
    /// overlapping MCP server restart), move the display to that connection
    /// instead of starting a grace timer and return its id in the second tuple
    /// element so the caller can re-register its `InputQueue` owner (H1).
    pub fn connection_disconnected_with_migrated(
        &mut self,
        connection: u64,
        now_ms: u64,
    ) -> (usize, Vec<DisplayId>) {
        self.sessions.drop_connection(connection);
        let mut touched_sessions = Vec::new();
        let mut marked = 0;
        let mut migrated = Vec::new();
        for d in &mut self.list {
            if d.is_live()
                && d.disconnected_at_ms.is_none()
                && let Some(owner) = &mut d.owner
                && owner.connection == connection
            {
                let fallback = self
                    .sessions
                    .get(&owner.session_key)
                    .and_then(|s| s.open_connections.iter().next().copied());
                if let Some(other_conn) = fallback {
                    owner.connection = other_conn;
                    migrated.push(d.id);
                } else {
                    d.disconnected_at_ms = Some(now_ms);
                    marked += 1;
                    if !touched_sessions.contains(&owner.session_key) {
                        touched_sessions.push(owner.session_key.clone());
                    }
                }
            }
        }
        for key in touched_sessions {
            let any_connected = self.list.iter().any(|d| {
                d.is_live()
                    && d.disconnected_at_ms.is_none()
                    && d.owner.as_ref().is_some_and(|o| o.session_key == key)
            });
            if !any_connected && let Some(s) = self.sessions.get_mut(&key) {
                s.in_flight = 0;
                s.in_flight_since_ms = None;
            }
        }
        (marked, migrated)
    }

    pub fn connection_disconnected(&mut self, connection: u64, now_ms: u64) -> usize {
        self.connection_disconnected_with_migrated(connection, now_ms)
            .0
    }

    /// Record `connection` as open for `session_key` and rebind any live
    /// displays of `session_key` waiting in their disconnect grace period to
    /// `connection`. Refuses to note or rebind a connection that has already
    /// closed (M1).
    pub fn rebind_disconnected(
        &mut self,
        session_key: &str,
        connection: u64,
        now_ms: u64,
    ) -> Vec<DisplayId> {
        if !self.sessions.note_connection(session_key, connection) {
            return Vec::new();
        }
        let mut rebound = Vec::new();
        for d in &mut self.list {
            if d.is_live()
                && d.disconnected_at_ms.is_some()
                && let Some(owner) = &mut d.owner
                && owner.session_key == session_key
            {
                owner.connection = connection;
                d.disconnected_at_ms = None;
                rebound.push(d.id);
            }
        }
        if !rebound.is_empty()
            && let Some(s) = self.sessions.get_mut(session_key)
        {
            s.last_active_ms = Some(now_ms);
        }
        rebound
    }

    /// End every disconnected display whose grace period `grace_ms` has elapsed
    /// by `now_ms`. Ended displays use `EndReason::Disconnected`, returning
    /// their Handovers to the user (#189).
    pub fn expire_disconnected(&mut self, now_ms: u64, grace_ms: u64) -> Vec<DisplayId> {
        let ids: Vec<DisplayId> = self
            .list
            .iter()
            .filter(|d| {
                d.is_live()
                    && d.disconnected_at_ms
                        .is_some_and(|at| now_ms.saturating_sub(at) >= grace_ms)
            })
            .map(|d| d.id)
            .collect();
        ids.into_iter()
            .filter(|&id| self.end(id, EndReason::Disconnected))
            .collect()
    }

    /// End every display a closed connection owned immediately. Each session's
    /// Window Access ends once, with its last display.
    pub fn connection_closed(&mut self, connection: u64) -> Vec<DisplayId> {
        self.connection_disconnected(connection, 0);
        self.expire_disconnected(0, 0)
    }
}
