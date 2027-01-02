//! Which element actions still run, and whether they may change anything more.

use super::{ElementTable, Outgoing};
use crate::core::backend::HostBackend;
use crate::win::background::{Began, Press, Step};
use parking_lot::Mutex;
use std::sync::Arc;

/// Whether a running action may still change its app. It asks before each change.
pub(super) struct Permission {
    stage: Mutex<Stage>,
    began: Began,
}

#[derive(Default)]
struct Stage {
    changed: bool,
    /// Admitted press and the `Began::sent` count before its button-down was posted.
    holds: Option<(Press, usize)>,
    revoked: bool,
    /// Display-wide delivery started by this action, finalized at most once.
    outgoing: Option<Outgoing>,
}

/// Stuck holds and pending deliveries extracted under lock so callers can cancel and finalize
/// them without holding `ElementTable` or `Permission::stage`.
pub(in crate::core) struct Abandoned {
    pub(in crate::core) holds: Vec<(u64, Press)>,
    pub(in crate::core) deliveries: Vec<(Outgoing, bool)>,
}

impl Permission {
    pub(super) fn new(began: Began) -> Self {
        Self {
            stage: Mutex::new(Stage::default()),
            began,
        }
    }

    pub(super) fn grants(
        &self,
        step: Step,
        make_outgoing: impl FnOnce() -> Option<Outgoing>,
    ) -> bool {
        let mut stage = self.stage.lock();
        if step == Step::LetGo {
            stage.holds = None;
            return true;
        }
        if stage.revoked {
            return false;
        }
        match step {
            // The app has yet to get it, which only `began` can tell.
            Step::Press(press) => stage.holds = Some((press, self.began.sent())),
            Step::Act | Step::Write => stage.changed = true,
            Step::Check | Step::LetGo => {}
        }
        if step != Step::Check && stage.outgoing.is_none() {
            stage.outgoing = make_outgoing();
        }
        true
    }

    /// Whether the action was let change its app, other than with a click.
    pub(super) fn changed(&self) -> bool {
        self.stage.lock().changed
    }

    /// The press whose button may not be up yet.
    pub(super) fn holds(&self) -> Option<Press> {
        self.stage.lock().holds.map(|(press, _)| press)
    }

    /// Whether the admitted press has actually been posted to the app.
    pub(super) fn button_went_down(&self) -> bool {
        self.stage
            .lock()
            .holds
            .is_some_and(|(_, before)| self.began.sent() > before)
    }

    /// Whether this action currently holds an active display-wide navigating delivery.
    pub(super) fn has_navigating_delivery(&self) -> bool {
        self.stage
            .lock()
            .outgoing
            .as_ref()
            .is_some_and(Outgoing::is_navigating)
    }

    /// Stop the action before its next change. If nothing went out, closing `began` prevents any
    /// later press, so an unposted hold and its delivery are withdrawn at once (returned to be
    /// dropped unlocked).
    #[must_use]
    pub(super) fn revoke(&self) -> Option<Outgoing> {
        let mut stage = self.stage.lock();
        stage.revoked = true;
        if !self.began.close() && !stage.changed {
            stage.holds = None;
            return stage.outgoing.take();
        }
        None
    }

    /// Revoke the action, close `began`, and take any remaining held press and delivery so the
    /// caller can cancel and finalize them unlocked without waiting on a hung UIA worker.
    fn abandon(&self) -> (Option<Press>, Option<(Outgoing, bool)>) {
        let mut stage = self.stage.lock();
        stage.revoked = true;
        let sent = stage.changed || self.began.close();
        let press = stage.holds.take().map(|(press, _)| press);
        let delivery = stage.outgoing.take().map(|out| (out, sent));
        (press, delivery)
    }

    /// Finalize this action's delivery if it has not already been finalized by revocation/abandon.
    /// Must be called without holding `ElementTable`.
    pub(super) fn finish(&self) {
        let taken = {
            let mut stage = self.stage.lock();
            let sent = stage.changed || self.began.get();
            stage.outgoing.take().map(|out| (out, sent))
        };
        if let Some((out, sent)) = taken {
            out.finalize(sent);
        }
    }
}

impl ElementTable {
    /// The running actions on `hwnd` with their owning window, even if their callers stopped
    /// waiting, and those that hold a button on a control that the app moved there from another
    /// window.
    fn acting_entries(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> impl Iterator<Item = (u64, Arc<Permission>)> {
        let running = self.acting.iter();
        let running = running.filter_map(|(window, action)| Some((*window, action.upgrade()?)));
        running.filter(move |(window, action)| {
            let moved_in = || {
                action
                    .holds()
                    .is_some_and(|press| backend.held_in(*window, press) == Some(hwnd))
            };
            *window == hwnd || moved_in()
        })
    }

    fn actions_on(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> impl Iterator<Item = Arc<Permission>> {
        self.acting_entries(backend, hwnd).map(|(_, action)| action)
    }

    pub(in crate::core) fn is_acting(&self, backend: &dyn HostBackend, hwnd: u64) -> bool {
        self.actions_on(backend, hwnd).next().is_some()
    }

    /// Whether a running action clicks in `hwnd`, and its button may not be up yet.
    pub(in crate::core) fn holds_button(&self, backend: &dyn HostBackend, hwnd: u64) -> bool {
        self.actions_on(backend, hwnd)
            .any(|action| action.holds().is_some())
    }

    /// Stop the actions on `hwnd` before their next change, returning any unposted deliveries to
    /// withdraw after dropping the `ElementTable` lock.
    #[must_use]
    pub(in crate::core) fn revoke_actions(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> Vec<Outgoing> {
        self.actions_on(backend, hwnd)
            .filter_map(|action| action.revoke())
            .collect()
    }

    /// Revoke and clear any remaining holds and deliveries on `hwnd` so the caller can cancel
    /// presses and finalize deliveries after dropping the `ElementTable` lock.
    #[must_use]
    pub(in crate::core) fn abandon_actions(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> Abandoned {
        let mut abandoned = Abandoned {
            holds: Vec::new(),
            deliveries: Vec::new(),
        };
        for (window, action) in self.acting_entries(backend, hwnd) {
            let (press, delivery) = action.abandon();
            if let Some(press) = press {
                abandoned.holds.push((window, press));
            }
            if let Some(delivery) = delivery {
                abandoned.deliveries.push(delivery);
            }
        }
        abandoned
    }

    pub(super) fn add_action(&mut self, hwnd: u64, action: &Arc<Permission>) {
        self.acting.retain(|(_, action)| action.strong_count() > 0);
        self.acting.push((hwnd, Arc::downgrade(action)));
    }
}
