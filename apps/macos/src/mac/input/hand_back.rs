use super::forwarder::AgentStop;
use super::on_agent_display;
use super::worker::Worker;
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use agent_screen_model::shared_app::{HAND_BACK_RETRY_MS, HandBack, after_hand_back, hand_back};
use std::cell::Cell;
use std::time::{Duration, Instant};

/// Whose input took key focus from the user's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TakenBy {
    Agent,
    /// The user's own keys in the Viewer, or their command in its menu.
    User,
}

/// A window of the user's in a shared app, to hand key focus back to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Restore {
    pub(super) window: WindowTarget,
    /// Hand-backs that failed in a row.
    pub(super) failures: u8,
    pub(super) by: TakenBy,
    /// Its last try asked for another, which the timer runs.
    pub(super) owed: bool,
}

/// How one try at a hand-back went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Attempt {
    /// Handed back, left to the user's pick, or given up.
    Over,
    /// Kept for the next hand-back, with its failures.
    Keep(u8),
    /// Kept for the timer, with its failures.
    Again(u8),
    /// Cut by its stop before anything was handed back.
    Paused,
}

impl Worker {
    /// The user's window of an app to hand key focus back to: the latest,
    /// one per app. One the user's own keys took focus from stays theirs,
    /// with its retry, when the agent's take it too.
    pub(super) fn remember(&mut self, window: WindowTarget, by: TakenBy) {
        let users = self
            .restore
            .iter()
            .find(|r| r.window == window && r.by == TakenBy::User && by == TakenBy::Agent);
        let (by, owed) = users.map_or((by, false), |r| (r.by, r.owed));
        self.restore.retain(|r| r.window.pid != window.pid);
        self.restore.push(Restore {
            window,
            failures: 0,
            by,
            owed,
        });
        self.stop_idle_timer();
    }

    /// The user picks the focus from here on: drop the windows the agent's
    /// input took it from. One their own keys in the Viewer took it from
    /// still waits for its hand-back.
    pub(super) fn drop_agents_hand_backs(&mut self) {
        self.restore.retain(|r| r.by == TakenBy::User);
        self.stop_idle_timer();
    }

    fn stop_idle_timer(&mut self) {
        if !self.restore.iter().any(|r| r.owed) {
            self.retry = None;
        }
    }

    /// Hand key focus back to the user's windows that keys here took it
    /// from. The agent's window is focused again on its next keys. A pass that
    /// failed runs again, for the agent's until `stopped`, which every pass
    /// shares. The user's own only wait while they have the display.
    pub(super) fn restore_focus(&mut self, stopped: &AgentStop) {
        self.restore_with(stopped, |_| true, Self::hand_back_to);
    }

    /// `restore_focus` as the timer fires: only the windows whose own last
    /// try asked for another.
    pub(super) fn retry_hand_backs(&mut self, stopped: &AgentStop) {
        self.restore_with(stopped, |r| r.owed, Self::hand_back_to);
    }

    pub(super) fn restore_with(
        &mut self,
        stopped: &AgentStop,
        due: impl Fn(&Restore) -> bool,
        attempt: impl Fn(&Self, Restore, &AgentStop) -> Attempt,
    ) {
        self.retry = None;
        for entry in std::mem::take(&mut self.restore) {
            if !due(&entry) {
                self.restore.push(entry);
                continue;
            }
            let users = entry.by == TakenBy::User;
            let stop = if users {
                stopped.while_taken_over()
            } else {
                stopped.clone()
            };
            let (failures, owed) = match attempt(self, entry, &stop) {
                Attempt::Over => continue,
                Attempt::Keep(failures) => (failures, false),
                Attempt::Again(failures) => (failures, true),
                Attempt::Paused => (entry.failures, users && entry.owed),
            };
            self.restore.push(Restore {
                failures,
                owed,
                ..entry
            });
        }
        if self.restore.iter().any(|r| r.owed) {
            let at = Instant::now() + Duration::from_millis(HAND_BACK_RETRY_MS);
            self.retry = Some((at, stopped.clone()));
        }
    }

    /// One try at one window. A stop seen once holds for the whole try, also
    /// when the Takeover ends meanwhile.
    pub(super) fn hand_back_to(&self, entry: Restore, stopped: &AgentStop) -> Attempt {
        let Restore {
            window, failures, ..
        } = entry;
        let paused = Cell::new(false);
        let may_go = || {
            paused.set(paused.get() || stopped.is_set());
            !paused.get()
        };
        if !may_go() {
            return Attempt::Paused;
        }
        // Not in the middle of another display's input to the app:
        // after its turn, or on the next hand-back.
        let turn = crate::mac::app_turn::take_while(window.pid, What::Keys, may_go);
        if !may_go() {
            return Attempt::Paused;
        }
        if !turn {
            return Attempt::Again(failures);
        }
        let now = crate::mac::ax::focused_window_id(window.pid);
        // The window the agent's keys and clicks went to, in that app.
        let agent = self
            .focused
            .target()
            .filter(|f| f.pid == window.pid && f.window_id != window.window_id);
        let agent_main = agent
            .filter(|f| on_agent_display(f.window_id))
            .and_then(crate::mac::ax::is_main)
            .unwrap_or(false);
        tracing::debug!(
            "input: hand-back to {window:?}: focused {now:?}, agent's window {agent:?} main {agent_main}"
        );
        let step = hand_back(
            window.window_id,
            now,
            now.is_some_and(on_agent_display),
            agent_main,
        );
        // Still the user's, as when an action that will take it is
        // still running: keep it for that action's hand-back. Or the
        // app didn't answer in time, as under load: try again on the
        // next hand-back rather than lose the user's window. A window
        // the user picked since is left alone.
        //
        // Otherwise the agent's window is key: a focus record would
        // move nothing and only tell the app it became active (#273).
        // Make the user's window main through accessibility, as their
        // click would, so switching back to the app lands in it.
        let written = step == HandBack::Restore
            && may_go()
            && {
                let main = crate::mac::ax::make_main_if(window, may_go);
                tracing::debug!(
                    "input: focus back to {window:?} from {now:?}: made main through accessibility {main}, focused now {:?}",
                    crate::mac::ax::focused_window_id(window.pid)
                );
                main
            };
        if !written && !may_go() {
            return Attempt::Paused;
        }
        match after_hand_back(step, written, failures) {
            Some(0) => Attempt::Keep(0),
            Some(failures) => {
                tracing::debug!(
                    "input: hand-back to {window:?} failed {failures} times; again in {HAND_BACK_RETRY_MS} ms"
                );
                Attempt::Again(failures)
            }
            None => {
                if step != HandBack::Leave && !written {
                    tracing::warn!("input: gave up handing focus back to {window:?}");
                }
                Attempt::Over
            }
        }
    }
}
