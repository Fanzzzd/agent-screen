#[cfg(test)]
use super::SHUTDOWN_WAIT;
use agent_screen_model::model::DisplayId;
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// One display's place in the registry. A recording holds its `Starting`
/// slot while ScreenCaptureKit sets up, so a second start, a stop or a quit
/// during that setup finds it. Active recordings live behind their own mutex
/// so `with_active` never holds the registry lock across native duration reads
/// or buffered timeline writes.
enum Slot<R> {
    Starting {
        token: u64,
        cancelled: bool,
    },
    Active {
        token: u64,
        recording: Arc<Mutex<Option<R>>>,
    },
}

struct Registry<R> {
    slots: BTreeMap<DisplayId, Slot<R>>,
    shutting_down: bool,
    /// Single shared deadline initialized on the first `stop_all()` call so
    /// repeat shutdown calls (e.g. `on_app_quit` after `applicationShouldTerminate`)
    /// never wait a second full 180 s budget when a finalizer is stalled.
    shutdown_deadline: Option<Instant>,
    next_token: u64,
    /// Starts holding a `Ticket`, active recordings in `finish()`, plus any
    /// deferred partial-file cleanup watchers. `any_active()` stays true and
    /// `stop_all()` waits (up to `shutdown_deadline`) until this reaches 0.
    in_flight: usize,
}

/// The registry and the signal that its in-flight starts and finalizations
/// have all ended. Generic over the recording so tests need no
/// ScreenCaptureKit.
pub(super) struct Shared<R> {
    state: Mutex<Registry<R>>,
    idle: Condvar,
}

/// A reserved `Starting` slot. Dropping it frees the slot if it is still
/// ours and wakes `wait_idle`, so every early return or cancelled cleanup of
/// `start_reserved` keeps `in_flight > 0` until teardown finishes.
pub(super) struct Ticket<'a, R> {
    shared: &'a Shared<R>,
    pub(super) id: DisplayId,
    pub(super) token: u64,
}

#[derive(Debug)]
pub(super) enum PromoteError<R> {
    Cancelled(R),
    Rejected { recording: R, reason: String },
}

/// An active recording extracted from the registry to be finalized. Holding
/// this guard keeps `in_flight > 0` so `any_active()` stays true and
/// `stop_all()` waits for MP4, timeline, and sound finalization to finish.
pub(super) struct Finishing<'a, R> {
    shared: &'a Shared<R>,
    pub(super) id: DisplayId,
    pub(super) token: u64,
    recording: Option<Arc<Mutex<Option<R>>>>,
    #[cfg(test)]
    privacy_failure: Option<String>,
}

/// Tracks a detached background cleanup task (such as a deferred partial-file
/// watcher waiting on a late ScreenCaptureKit delegate callback) in
/// `in_flight` so `stop_all()` waits for it within the shared shutdown budget.
pub(super) struct InFlightGuard<'a, R> {
    shared: &'a Shared<R>,
    armed: bool,
}

impl<R> InFlightGuard<'_, R> {
    /// Atomically release this guard ONLY when no active (unexpired) shutdown
    /// is running. If Quit (`begin_shutdown_with`) published an unexpired
    /// `shutdown_deadline` under the registry lock, keeps `in_flight` held and
    /// returns `Err((self, deadline))` so a watcher cannot race Quit at its
    /// interactive timeout and exit early. Never performs I/O under the lock.
    pub(super) fn finish_unless_shutting_down(mut self) -> Result<(), (Self, Instant)> {
        let mut all = self.shared.lock();
        if let Some(dl) = all.shutdown_deadline
            && Instant::now() < dl
        {
            drop(all);
            return Err((self, dl));
        }
        self.armed = false;
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
        Ok(())
    }
}

impl<R> Drop for InFlightGuard<'_, R> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut all = self.shared.lock();
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
    }
}

impl<R> Shared<R> {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(Registry {
                slots: BTreeMap::new(),
                shutting_down: false,
                shutdown_deadline: None,
                next_token: 1,
                in_flight: 0,
            }),
            idle: Condvar::new(),
        }
    }

    pub(super) fn track_in_flight(&self) -> InFlightGuard<'_, R> {
        let mut all = self.lock();
        all.in_flight += 1;
        InFlightGuard {
            shared: self,
            armed: true,
        }
    }

    pub(super) fn shutdown_deadline(&self) -> Option<Instant> {
        self.lock().shutdown_deadline
    }

    fn lock(&self) -> MutexGuard<'_, Registry<R>> {
        self.state.lock()
    }

    /// Reserve display `id` for a start, atomically with the check.
    pub(super) fn reserve(&self, id: DisplayId) -> Result<Ticket<'_, R>, String> {
        let mut all = self.lock();
        if all.shutting_down {
            return Err("Agent Screen is quitting; recording can't start".into());
        }
        if all.slots.contains_key(&id) {
            return Err("display is already being recorded; stop that recording first".into());
        }
        let token = all.next_token;
        all.next_token += 1;
        all.slots.insert(
            id,
            Slot::Starting {
                token,
                cancelled: false,
            },
        );
        all.in_flight += 1;
        Ok(Ticket {
            shared: self,
            id,
            token,
        })
    }

    pub(super) fn is_recording(&self, id: DisplayId) -> bool {
        self.lock().slots.contains_key(&id)
    }

    pub(super) fn any_active(&self) -> bool {
        let all = self.lock();
        !all.slots.is_empty() || all.in_flight > 0
    }

    pub(super) fn with_active<T>(&self, id: DisplayId, f: impl FnOnce(&mut R) -> T) -> Option<T> {
        let handle = match self.lock().slots.get(&id) {
            Some(Slot::Active { recording, .. }) => recording.clone(),
            _ => return None,
        };
        let mut guard = handle.lock();
        guard.as_mut().map(f)
    }

    #[cfg(test)]
    pub(super) fn with_active_token<T>(
        &self,
        id: DisplayId,
        token: u64,
        f: impl FnOnce(&mut R) -> T,
    ) -> Option<T> {
        let handle = match self.lock().slots.get(&id) {
            Some(Slot::Active {
                token: current,
                recording,
            }) if *current == token => recording.clone(),
            _ => return None,
        };
        let mut guard = handle.lock();
        guard.as_mut().map(f)
    }

    pub(super) fn take(&self, id: DisplayId) -> Option<Finishing<'_, R>> {
        let mut all = self.lock();
        match all.slots.remove(&id)? {
            Slot::Active { token, recording } => {
                all.in_flight += 1;
                Some(Finishing {
                    shared: self,
                    id,
                    token,
                    recording: Some(recording),
                    #[cfg(test)]
                    privacy_failure: None,
                })
            }
            Slot::Starting { token, .. } => {
                all.slots.insert(
                    id,
                    Slot::Starting {
                        token,
                        cancelled: true,
                    },
                );
                None
            }
        }
    }

    #[cfg(test)]
    pub(super) fn take_under_lock(
        &self,
        id: DisplayId,
        on_take: impl FnOnce(u64) -> Option<String>,
    ) -> Option<Finishing<'_, R>> {
        let mut all = self.lock();
        match all.slots.remove(&id)? {
            Slot::Active { token, recording } => {
                let privacy_failure = on_take(token);
                all.in_flight += 1;
                Some(Finishing {
                    shared: self,
                    id,
                    token,
                    recording: Some(recording),
                    privacy_failure,
                })
            }
            Slot::Starting { token, .. } => {
                all.slots.insert(
                    id,
                    Slot::Starting {
                        token,
                        cancelled: true,
                    },
                );
                None
            }
        }
    }

    /// Take the active recording of `id` out, if it is still the one with
    /// `token`: a timer of an older recording finds a newer one and leaves it.
    pub(super) fn take_token(&self, id: DisplayId, token: u64) -> Option<Finishing<'_, R>> {
        let mut all = self.lock();
        match all.slots.get(&id) {
            Some(Slot::Active { token: t, .. }) if *t == token => {}
            _ => return None,
        }
        match all.slots.remove(&id) {
            Some(Slot::Active { token, recording }) => {
                all.in_flight += 1;
                Some(Finishing {
                    shared: self,
                    id,
                    token,
                    recording: Some(recording),
                    #[cfg(test)]
                    privacy_failure: None,
                })
            }
            _ => None,
        }
    }

    pub(super) fn begin_shutdown_with(&self, budget: Duration) -> (Vec<Finishing<'_, R>>, Instant) {
        let mut all = self.lock();
        all.shutting_down = true;
        let deadline = *all
            .shutdown_deadline
            .get_or_insert_with(|| Instant::now() + budget);
        let mut taken = Vec::new();
        let ids: Vec<DisplayId> = all.slots.keys().copied().collect();
        for id in ids {
            match all.slots.remove(&id) {
                Some(Slot::Active { token, recording }) => {
                    all.in_flight += 1;
                    taken.push(Finishing {
                        shared: self,
                        id,
                        token,
                        recording: Some(recording),
                        #[cfg(test)]
                        privacy_failure: None,
                    });
                }
                Some(Slot::Starting { token, .. }) => {
                    all.slots.insert(
                        id,
                        Slot::Starting {
                            token,
                            cancelled: true,
                        },
                    );
                }
                None => {}
            }
        }
        (taken, deadline)
    }

    #[cfg(test)]
    pub(super) fn begin_shutdown(&self) -> Vec<Finishing<'_, R>> {
        self.begin_shutdown_with(SHUTDOWN_WAIT).0
    }

    /// Wait until no start, finalization, or deferred cleanup is in flight, at
    /// most until `deadline`. Returns immediately if `deadline` already passed.
    pub(super) fn wait_idle_until(&self, deadline: Instant) -> bool {
        let mut all = self.lock();
        while all.in_flight > 0 {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            self.idle.wait_for(&mut all, remaining);
        }
        true
    }

    /// Wait until no start or finalization is in flight, at most `limit`.
    #[cfg(test)]
    pub(super) fn wait_idle(&self, limit: Duration) -> bool {
        self.wait_idle_until(Instant::now() + limit)
    }
}

impl<R> Ticket<'_, R> {
    pub(super) fn is_cancelled(&self) -> bool {
        let all = self.shared.lock();
        all.shutting_down
            || !matches!(
                all.slots.get(&self.id),
                Some(Slot::Starting { token, cancelled: false, .. }) if *token == self.token
            )
    }

    pub(super) fn promote_under_lock<T>(
        &self,
        mut recording: R,
        on_promote: impl FnOnce(&mut R) -> Result<T, String>,
    ) -> Result<T, PromoteError<R>> {
        let mut all = self.shared.lock();
        let ours = matches!(
            all.slots.get(&self.id),
            Some(Slot::Starting { token, cancelled: false, .. }) if *token == self.token
        );
        if !ours || all.shutting_down {
            return Err(PromoteError::Cancelled(recording));
        }
        let outcome = match on_promote(&mut recording) {
            Ok(outcome) => outcome,
            Err(reason) => return Err(PromoteError::Rejected { recording, reason }),
        };
        all.slots.insert(
            self.id,
            Slot::Active {
                token: self.token,
                recording: Arc::new(Mutex::new(Some(recording))),
            },
        );
        Ok(outcome)
    }

    #[cfg(test)]
    pub(super) fn promote(&self, recording: R) -> Result<(), R> {
        self.promote_under_lock(recording, |_| Ok(()))
            .map_err(|err| match err {
                PromoteError::Cancelled(r) | PromoteError::Rejected { recording: r, .. } => r,
            })
    }
}

impl<R> Drop for Ticket<'_, R> {
    fn drop(&mut self) {
        let mut all = self.shared.lock();
        if matches!(
            all.slots.get(&self.id),
            Some(Slot::Starting { token, .. }) if *token == self.token
        ) {
            all.slots.remove(&self.id);
        }
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
    }
}

impl<R> Finishing<'_, R> {
    #[cfg(test)]
    pub(super) fn take_privacy_failure(&mut self) -> Option<String> {
        self.privacy_failure.take()
    }

    pub(super) fn take_recording(&mut self) -> R {
        self.recording
            .take()
            .expect("Finishing consumed once")
            .lock()
            .take()
            .expect("Active recording consumed once")
    }
}

impl<R> Drop for Finishing<'_, R> {
    fn drop(&mut self) {
        let mut all = self.shared.lock();
        all.in_flight -= 1;
        drop(all);
        self.shared.idle.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::Shared;
    use crate::mac::recording::SHUTDOWN_WAIT;
    use crate::mac::recording::completion::{MUX_SHUTDOWN_RESERVE, writer_deadline_from};
    use agent_screen_model::model::DisplayId;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const BUSY: &str = "display is already being recorded; stop that recording first";

    #[test]
    fn overlapping_start_is_rejected_while_starting_and_active() {
        let all: Shared<&str> = Shared::new();
        let first = all.reserve(1).unwrap();
        assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
        assert!(all.is_recording(1));
        assert!(all.reserve(2).is_ok(), "another display is free");
        first.promote("one").unwrap();
        assert_eq!(all.reserve(1).err().as_deref(), Some(BUSY));
        assert_eq!(all.with_active(1, |r| *r), Some("one"));
    }

    #[test]
    fn failed_start_frees_its_slot() {
        let all: Shared<&str> = Shared::new();
        {
            let _failed = all.reserve(1).unwrap();
            assert!(all.is_recording(1));
        }
        assert!(!all.is_recording(1));
        assert!(!all.any_active());
        let again = all.reserve(1).unwrap();
        again.promote("two").unwrap();
        drop(again);
        let mut active = all.take(1).unwrap();
        assert_eq!(active.take_recording(), "two");
    }

    #[test]
    fn stop_while_starting_cancels_and_holds_slot_until_cleanup_drops_ticket() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        assert!(!ticket.is_cancelled());
        assert!(all.take(1).is_none());
        assert!(ticket.is_cancelled());
        assert!(all.is_recording(1), "slot stays held while start cleans up");
        assert!(all.any_active());
        let torn_down = AtomicUsize::new(0);
        if let Err(recording) = ticket.promote("late") {
            assert_eq!(recording, "late");
            assert!(!all.wait_idle(Duration::from_millis(10)));
            torn_down.fetch_add(1, Ordering::SeqCst);
        }
        assert_eq!(torn_down.load(Ordering::SeqCst), 1);
        drop(ticket);
        assert!(!all.is_recording(1), "no orphan stays active after cleanup");
        assert!(!all.any_active());
        assert!(all.wait_idle(Duration::from_millis(10)));
        assert!(all.reserve(1).is_ok());
    }

    #[test]
    fn owned_take_never_stops_successor_on_reused_display_id() {
        let all: Shared<&str> = Shared::new();
        let t1 = all.reserve(1).unwrap();
        t1.promote("first").unwrap();
        drop(t1);
        let mut first_pending = all.take(1).unwrap();
        assert!(all.take(1).is_none(), "second end call is a no-op");
        let t2 = all.reserve(1).unwrap();
        t2.promote("second").unwrap();
        drop(t2);
        assert_eq!(first_pending.take_recording(), "first");
        drop(first_pending);
        assert_eq!(all.with_active(1, |r| *r), Some("second"));
    }

    #[test]
    fn quit_waits_for_already_finishing_recording_and_any_active_stays_true() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        ticket.promote("one").unwrap();
        drop(ticket);
        let finishing = all.take(1).unwrap();
        assert!(!all.is_recording(1));
        assert!(
            all.any_active(),
            "Quit must hold while finish() is in flight"
        );
        assert!(all.begin_shutdown().is_empty());
        assert!(!all.wait_idle(Duration::from_millis(20)));
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                drop(finishing);
            });
            assert!(all.wait_idle(Duration::from_secs(5)));
        });
        assert!(!all.any_active());
    }

    #[test]
    fn stop_all_drains_cancels_blocks_and_repeats() {
        let all: Shared<&str> = Shared::new();
        let active = all.reserve(1).unwrap();
        active.promote("one").unwrap();
        drop(active);
        let second = all.reserve(2).unwrap();
        second.promote("two").unwrap();
        drop(second);
        let starting = all.reserve(3).unwrap();

        let mut taken: Vec<(DisplayId, &str)> = all
            .begin_shutdown()
            .into_iter()
            .map(|mut f| (f.id, f.take_recording()))
            .collect();
        taken.sort_unstable();
        assert_eq!(taken, vec![(1, "one"), (2, "two")]);
        assert!(all.reserve(4).is_err(), "no start after shutdown begins");
        assert!(all.with_active(1, |_| ()).is_none());
        assert!(starting.is_cancelled());
        assert!(
            !all.wait_idle(Duration::from_millis(20)),
            "a start is still in flight"
        );
        assert!(starting.promote("late").is_err(), "the start is cancelled");
        drop(starting);
        assert!(all.wait_idle(Duration::from_millis(20)));
        assert!(!all.any_active());
        assert!(all.begin_shutdown().is_empty());
        assert!(all.wait_idle(Duration::from_millis(20)));
    }

    #[test]
    fn wait_idle_wakes_when_the_start_ends() {
        let all: Shared<&str> = Shared::new();
        let ticket = all.reserve(1).unwrap();
        assert!(all.begin_shutdown().is_empty());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                assert!(ticket.promote("late").is_err());
                drop(ticket);
            });
            assert!(all.wait_idle(Duration::from_secs(5)));
        });
    }

    #[test]
    fn timer_only_stops_the_recording_it_was_made_for() {
        let all: Shared<&str> = Shared::new();
        let old = all.reserve(1).unwrap();
        old.promote("old").unwrap();
        let old_token = old.token;
        drop(old);
        let mut taken_old = all.take(1).unwrap();
        assert_eq!(taken_old.take_recording(), "old");
        drop(taken_old);
        let new = all.reserve(1).unwrap();
        new.promote("new").unwrap();
        let new_token = new.token;
        drop(new);
        assert_ne!(old_token, new_token);
        assert!(all.take_token(1, old_token).is_none(), "stale timer");
        assert!(all.is_recording(1));
        let mut taken_new = all.take_token(1, new_token).unwrap();
        assert_eq!(taken_new.take_recording(), "new");
        drop(taken_new);
        assert!(!all.is_recording(1));
    }

    #[test]
    fn shutdown_deadline_is_shared_and_never_blocked_by_active_io_or_deferred_cleanup() {
        let all: Shared<&str> = Shared::new();
        let t = all.reserve(1).unwrap();
        t.promote("one").unwrap();
        drop(t);

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let all_ref = &all;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                all_ref.with_active(1, |_| {
                    entered_tx.send(()).ok();
                    release_rx.recv().ok();
                });
            });
            entered_rx.recv().unwrap();
            let (taken, deadline) = all.begin_shutdown_with(Duration::from_millis(40));
            assert_eq!(taken.len(), 1);
            assert!(!all.wait_idle_until(deadline));
            let second_start = Instant::now();
            let (taken2, deadline2) = all.begin_shutdown_with(Duration::from_secs(180));
            assert!(taken2.is_empty());
            assert_eq!(deadline2, deadline);
            assert!(!all.wait_idle_until(deadline2));
            assert!(second_start.elapsed() < Duration::from_millis(50));

            release_tx.send(()).ok();
            drop(taken);
        });
        assert!(all.wait_idle(Duration::from_millis(50)));

        let guard = all.track_in_flight();
        assert!(all.any_active());
        assert!(!all.wait_idle(Duration::from_millis(15)));
        drop(guard);
        assert!(!all.any_active());
        assert!(all.wait_idle(Duration::from_millis(15)));
    }

    #[test]
    fn in_flight_guard_refuses_release_during_active_shutdown_and_reserves_mux_budget() {
        let all: Shared<&str> = Shared::new();
        let guard = all.track_in_flight();
        let (_active, dl) = all.begin_shutdown_with(SHUTDOWN_WAIT);
        let writer_dl = writer_deadline_from(dl, true);
        assert!(
            dl.saturating_duration_since(writer_dl) >= MUX_SHUTDOWN_RESERVE,
            "writer shutdown deadline must reserve >= MUX_SHUTDOWN_RESERVE for audio muxing"
        );
        let kept = match guard.finish_unless_shutting_down() {
            Ok(()) => panic!("must not release in_flight while shutdown deadline is active"),
            Err((g, got_dl)) => {
                assert_eq!(got_dl, dl);
                g
            }
        };
        assert!(all.any_active());
        drop(kept);
        assert!(!all.any_active());

        let all2: Shared<&str> = Shared::new();
        let g2 = all2.track_in_flight();
        assert!(g2.finish_unless_shutting_down().is_ok());
        assert!(!all2.any_active());
    }
}
