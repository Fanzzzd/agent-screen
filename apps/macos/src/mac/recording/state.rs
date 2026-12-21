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
