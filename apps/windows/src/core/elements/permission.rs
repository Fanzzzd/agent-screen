//! Which element actions still run, and whether they may change anything more.

use super::ElementTable;
use crate::core::backend::HostBackend;
use crate::win::background::{Began, Press, Step};
use parking_lot::Mutex;
use std::sync::Arc;

/// Whether a running action may still change its app. It asks before each change.
pub(super) struct Permission {
    stage: Mutex<Stage>,
    began: Began,
}

#[derive(Clone, Copy, Default)]
struct Stage {
    changed: bool,
    /// Admitted press and the `Began::sent` count before its button-down was posted.
    holds: Option<(Press, usize)>,
    revoked: bool,
}

impl Permission {
    pub(super) fn new(began: Began) -> Self {
        Self {
            stage: Mutex::new(Stage::default()),
            began,
        }
    }

    pub(super) fn grants(&self, step: Step) -> bool {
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

    /// Stop the action before its next change. Closing `began` prevents any unposted press from
    /// going out later, so an unposted hold is cleared at once.
    pub(super) fn revoke(&self) {
        let mut stage = self.stage.lock();
        stage.revoked = true;
        if !self.began.close() {
            stage.holds = None;
        }
    }

    /// Revoke the action, close `began`, and take any remaining held press so the caller can
    /// cancel it directly without waiting on a hung UIA worker.
    pub(super) fn abandon_hold(&self) -> Option<Press> {
        let mut stage = self.stage.lock();
        stage.revoked = true;
        self.began.close();
        stage.holds.take().map(|(press, _)| press)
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

    /// Stop the actions on `hwnd` before their next change.
    pub(in crate::core) fn revoke_actions(&self, backend: &dyn HostBackend, hwnd: u64) {
        for action in self.actions_on(backend, hwnd) {
            action.revoke();
        }
    }

    /// Revoke and clear any remaining button holds on `hwnd`, returning `(window, press)` pairs
    /// so the caller can cancel them directly.
    pub(in crate::core) fn abandon_holds(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> Vec<(u64, Press)> {
        self.acting_entries(backend, hwnd)
            .filter_map(|(window, action)| Some((window, action.abandon_hold()?)))
            .collect()
    }

    pub(super) fn add_action(&mut self, hwnd: u64, action: &Arc<Permission>) {
        self.acting.retain(|(_, action)| action.strong_count() > 0);
        self.acting.push((hwnd, Arc::downgrade(action)));
    }
}
