//! An app an Agent Session started goes on to the display that has its
//! windows, when `place_window` takes the last one off the display that
//! started it (#702). `Displays::end` hands on the apps of a display that
//! ended.

use super::{Display, DisplayId, Displays, SessionDisplaysMap, WindowId, WindowTarget};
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
    pub from_lifetime: u64,
    pub to_lifetime: u64,
}

/// What the caller found out about the windows themselves, which the
/// records don't say, before `Displays::hand_on_app`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub struct Found {
    /// The window is on `AppHandOn::to`. A placement that failed can leave
    /// an older record of it there while the window is elsewhere.
    pub landed: bool,
    /// `AppHandOn::from` still has a window of the app.
    pub holds_some: bool,
    /// The app made a window since the caller looked, or its catch hadn't
    /// decided one (`new_window::made::Made::moved_on`). No record has it
    /// yet: it may be on `AppHandOn::from`, or on its way there.
    pub made_since: bool,
}

/// What `Displays::hand_on_app` did.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub enum HandOn {
    /// The app is `AppHandOn::to`'s now.
    Done,
    /// It stays with `AppHandOn::from`.
    Refused,
    /// Nothing changed: look at the windows again first.
    LookAgain,
}

impl AppHandOn {
    /// Whether `from` still has a window of the app, or one is on its way
    /// there: a window is claimed for its display before it moves onto it,
    /// and `claimed` is the display it is claimed for. Takes a single `list`
    /// of windows, read before the claims: one that lands between two lists
    /// would be on its way in neither, nor on `from`.
    pub fn still_has(
        &self,
        list: impl FnOnce() -> Vec<(WindowTarget, At)>,
        claimed: impl Fn(WindowId) -> Option<DisplayId>,
    ) -> bool {
        list().into_iter().any(|(window, at)| {
            window.pid == self.target.pid
                && window != self.target
                && match at {
                    At::From => true,
                    At::Users => claimed(window.window_id) == Some(self.from),
                    At::Elsewhere => false,
                }
        })
    }
}

/// Where a window list has a window, for `AppHandOn::still_has`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum At {
    /// On `AppHandOn::from`.
    From,
    /// On a screen of the user's.
    Users,
    /// On another Agent Display, or no business of `AppHandOn::from`'s.
    Elsewhere,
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
    /// off a display on its own (`Record::left`) is no reason for that
    /// display to keep the app, or to get it.
    pub fn app_to_hand_on(&self, to: DisplayId, target: WindowTarget) -> Option<AppHandOn> {
        let agents = |id| self.get(id).filter(|d: &&Display<H>| d.is_virtual());
        let there = agents(to)?;
        let record = there.records.get(&target.window_id)?;
        if record.target != target || record.left {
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

    /// Make `on.to` the display that started the app, once the caller `found`
    /// that no window of the app is left on `on.from`: `on.recorded` have
    /// all closed. The app's later windows are then `on.to`'s, with what the
    /// user made in it and what went to another session kept out, as when
    /// `on.from` ends (`hand_on_apps`). Refused when either display ended,
    /// the window left `on.to`, the user took the app back, or another
    /// window of it came onto `on.from` meanwhile.
    pub fn hand_on_app(&mut self, on: &AppHandOn, found: Found) -> HandOn {
        let still = self.app_to_hand_on(on.to, on.target).is_some_and(|now| {
            (now.from, now.from_lifetime, now.to_lifetime)
                == (on.from, on.from_lifetime, on.to_lifetime)
                && now.recorded.iter().all(|w| on.recorded.contains(w))
        });
        if !still || !found.landed || found.holds_some {
            return HandOn::Refused;
        }
        if found.made_since {
            return HandOn::LookAgain;
        }
        let Some(from) = self.get_mut(on.from) else {
            return HandOn::Refused;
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
        HandOn::Done
    }
}
