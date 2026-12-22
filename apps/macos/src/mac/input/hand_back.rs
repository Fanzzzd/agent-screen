use super::forwarder::AgentStop;
use super::on_agent_display;
use super::worker::Worker;
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use agent_screen_model::shared_app::{HAND_BACK_RETRY_MS, HandBack, after_hand_back, hand_back};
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
}

impl Worker {
    /// The user's window of an app to hand key focus back to: the latest,
    /// one per app. One the user's own keys took focus from stays theirs
    /// when the agent's take it too.
    pub(super) fn remember(&mut self, window: WindowTarget, by: TakenBy) {
        let users = |r: &Restore| r.window == window && r.by == TakenBy::User;
        let by = if self.restore.iter().any(users) {
            TakenBy::User
        } else {
            by
        };
        self.restore.retain(|r| r.window.pid != window.pid);
        self.restore.push(Restore {
            window,
            failures: 0,
            by,
        });
    }

    /// Hand key focus back to the user's windows that keys here took it
    /// from. The agent's window is focused again on its next keys. A pass that
    /// failed runs again, for the agent's until `stopped`, which every pass
    /// shares. The user's own only wait while they have the display.
    pub(super) fn restore_focus(&mut self, stopped: &AgentStop) {
        let owed = self.retry.take().is_some();
        for entry in std::mem::take(&mut self.restore) {
            let users = entry.by == TakenBy::User;
            let stop = if users {
                stopped.while_taken_over()
            } else {
                stopped.clone()
            };
            let (kept, again) = self.hand_back_to(entry, &stop);
            self.restore.extend(kept);
            if again || (kept.is_some() && users && owed && stop.is_set()) {
                let at = Instant::now() + Duration::from_millis(HAND_BACK_RETRY_MS);
                self.retry = Some((at, stopped.clone()));
            }
        }
    }

    /// One try at one window: what to keep of it, and whether to try again
    /// without other input asking.
    fn hand_back_to(&self, entry: Restore, stopped: &AgentStop) -> (Option<Restore>, bool) {
        let Restore {
            window, failures, ..
        } = entry;
        if stopped.is_set() {
            return (Some(entry), false);
        }
        // Not in the middle of another display's input to the app:
        // after its turn, or on the next hand-back.
        let turn = crate::mac::app_turn::take_while(window.pid, What::Keys, || !stopped.is_set());
        if stopped.is_set() || !turn {
            return (Some(entry), !stopped.is_set());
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
            && !stopped.is_set()
            && {
                let main = crate::mac::ax::make_main_if(window, || !stopped.is_set());
                tracing::debug!(
                    "input: focus back to {window:?} from {now:?}: made main through accessibility {main}, focused now {:?}",
                    crate::mac::ax::focused_window_id(window.pid)
                );
                main
            };
        if stopped.is_set() {
            return ((!written).then_some(entry), false);
        }
        let kept = after_hand_back(step, written, failures);
        match kept {
            Some(failures) if failures > 0 => tracing::debug!(
                "input: hand-back to {window:?} failed {failures} times; again in {HAND_BACK_RETRY_MS} ms"
            ),
            None if step != HandBack::Leave && !written => {
                tracing::warn!("input: gave up handing focus back to {window:?}");
            }
            _ => {}
        }
        (
            kept.map(|failures| Restore { failures, ..entry }),
            kept.is_some_and(|failures| failures > 0),
        )
    }
}
