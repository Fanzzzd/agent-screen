//! An app an Agent Session started goes on to the display that has its
//! windows, when `place_window` takes the last one off the display that
//! started it (#702). `Displays::end` hands on the apps of a display that
//! ended.

use super::{Display, DisplayId, Displays, SessionDisplaysMap, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;

/// An app that may go on to another display of its session, as
/// `Displays::app_to_hand_on` found it: `Displays::hand_on_app` checks it
/// again once the caller knows which windows still exist.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AppHandOn {
    /// The live display that started the app.
    pub from: DisplayId,
    /// The live display of the same session a window of it is on now.
    pub to: DisplayId,
    /// That window.
    pub target: WindowTarget,
    /// The app's windows `from` still records. One of them may have closed:
    /// nothing takes a closed window off the records.
    pub recorded: Vec<WindowTarget>,
    from_lifetime: u64,
    to_lifetime: u64,
}

impl<H> Displays<H> {
    /// Each live Agent Display an Agent Session uses, with its session.
    pub fn session_displays(&self) -> SessionDisplaysMap {
        self.list
            .iter()
            .filter(|d| d.is_virtual())
            .filter_map(|d| Some((d.id, d.session()?.to_string())))
            .collect()
    }

    /// The app of `target`, a window now recorded on `to`, when another
    /// live display of `to`'s session started it. A window the app moved
    /// off a display on its own (`Record::left`) isn't that display's
    /// reason to keep the app.
    pub fn app_to_hand_on(&self, to: DisplayId, target: WindowTarget) -> Option<AppHandOn> {
        let agents = |id| self.get(id).filter(|d: &&Display<H>| d.is_virtual());
        let there = agents(to)?;
        if there.records.get(&target.window_id)?.target != target {
            return None;
        }
        let from = self
            .of_session(there.session()?)
            .into_iter()
            .filter(|&id| id != to)
            .filter_map(agents)
            .find(|d| d.started.contains(&target.pid))?;
        Some(AppHandOn {
            from: from.id,
            to,
            target,
            recorded: from
                .records
                .values()
                .filter(|r| r.target.pid == target.pid && !r.left)
                .map(|r| r.target)
                .collect(),
            from_lifetime: from.lifetime,
            to_lifetime: there.lifetime,
        })
    }

    /// Make `on.to` the display that started the app, once the caller found
    /// that no window of the app is left on `on.from`: `on.recorded` have
    /// all closed. The app's later windows are then `on.to`'s, with what the
    /// user made in it and what went to another session kept out, as when
    /// `on.from` ends (`hand_on_apps`). Refused when either display ended,
    /// the window left `on.to`, the user took the app back, or another
    /// window of it came onto `on.from` meanwhile.
    pub fn hand_on_app(&mut self, on: &AppHandOn) -> bool {
        let still = self.app_to_hand_on(on.to, on.target).is_some_and(|now| {
            (now.from, now.from_lifetime, now.to_lifetime)
                == (on.from, on.from_lifetime, on.to_lifetime)
                && now.recorded.iter().all(|w| on.recorded.contains(w))
        });
        if !still {
            return false;
        }
        let Some(from) = self.get_mut(on.from) else {
            return false;
        };
        from.started.remove(&on.target.pid);
        let user_made = from.user_made.clone();
        let given = from.given.clone();
        if let Some(to) = self.get_mut(on.to) {
            to.started.insert(on.target.pid);
            to.user_made.extend(user_made);
            to.given.extend(given);
            // Its own window, whatever `from` had given away before.
            to.given.remove(&on.target.window_id);
        }
        true
    }
}
