//! Which element actions still run, and whether they may change anything more.

use super::ElementTable;
use crate::core::backend::HostBackend;
use crate::win::background::{Press, Step};
use parking_lot::Mutex;
use std::sync::Arc;

/// Whether a running action may still change its app. It asks before each change.
#[derive(Default)]
pub(super) struct Permission(Mutex<Stage>);

#[derive(Clone, Copy, Default)]
struct Stage {
    changed: bool,
    holds: Option<Press>,
    revoked: bool,
}

impl Permission {
    pub(super) fn grants(&self, step: Step) -> bool {
        let mut stage = self.0.lock();
        if step == Step::LetGo {
            stage.holds = None;
            return true;
        }
        if stage.revoked {
            return false;
        }
        match step {
            // The app has yet to get it, which only the backend can tell.
            Step::Press(press) => stage.holds = Some(press),
            Step::Act | Step::Write => stage.changed = true,
            Step::Check | Step::LetGo => {}
        }
        true
    }

    /// Whether the action was let change its app, other than with a click.
    pub(super) fn changed(&self) -> bool {
        self.0.lock().changed
    }

    /// The press whose button may not be up yet.
    pub(super) fn holds(&self) -> Option<Press> {
        self.0.lock().holds
    }

    /// Stop the action before its next change.
    pub(super) fn revoke(&self) {
        self.0.lock().revoked = true;
    }
}

impl ElementTable {
    /// The running actions on `hwnd`, even if their callers stopped waiting, and those that
    /// hold a button on a control that the app moved there from another window.
    fn actions_on(
        &self,
        backend: &dyn HostBackend,
        hwnd: u64,
    ) -> impl Iterator<Item = Arc<Permission>> {
        let running = self.acting.iter();
        let running = running.filter_map(|(window, action)| Some((*window, action.upgrade()?)));
        running
            .filter(move |(window, action)| {
                let moved_in = || {
                    action
                        .holds()
                        .is_some_and(|press| backend.held_in(*window, press) == Some(hwnd))
                };
                *window == hwnd || moved_in()
            })
            .map(|(_, action)| action)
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

    pub(super) fn add_action(&mut self, hwnd: u64, action: &Arc<Permission>) {
        self.acting.retain(|(_, action)| action.strong_count() > 0);
        self.acting.push((hwnd, Arc::downgrade(action)));
    }
}
