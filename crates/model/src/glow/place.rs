//! Which displays the Red Glow shows on, and which display real input may
//! go to meanwhile.
//!
//! The user's own screens always win. With the lid closed and no other
//! screen connected, macOS lists no display of theirs online, and what
//! they can still see, as over a remote desktop, is the Agent Displays:
//! the glow then shows on all of them. A sleeping screen stays online and
//! rules that out, since nobody can see the glow.

use crate::model::DisplayRole;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;

/// Why a loan stops once the user's displays sleep.
pub const ASLEEP: &str = "the Mac's displays are asleep";
/// Why a loan stops once the displays differ from those the glow shows on.
pub const SCREENS_CHANGED: &str = "the screens changed under the Red Glow";
/// Why a loan stops with the glow on no screen.
pub const NOT_SHOWN: &str = "the Red Glow isn't showing";
/// Why a loan for a display the glow doesn't show on never starts.
pub const NOT_ON_TARGET: &str = "the Red Glow doesn't show on this display";

/// One online display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Online {
    pub id: u32,
    pub role: DisplayRole,
    /// macOS draws on it: active, and not asleep.
    pub lit: bool,
}

/// The Agent Displays the glow may show on in place of the user's screens:
/// every one online, from any instance. Empty while a screen of the user's
/// is online, awake or not, while an Agent Display is dark, and when the
/// list couldn't be read.
pub fn agents_alone(online: Option<&[Online]>) -> BTreeSet<u32> {
    let mut agents = BTreeSet::new();
    for display in online.unwrap_or_default() {
        match display.role {
            DisplayRole::Closet => {}
            DisplayRole::Agent if display.lit => {
                agents.insert(display.id);
            }
            DisplayRole::User | DisplayRole::Agent => return BTreeSet::new(),
        }
    }
    agents
}

/// Where the glow shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Place {
    /// No screen can show it: real input stays off.
    #[default]
    Nowhere,
    /// On the user's screens.
    Users(BTreeSet<u32>),
    /// On every Agent Display, as with the lid closed.
    Agents(BTreeSet<u32>),
}

impl Place {
    pub fn find(users: BTreeSet<u32>, agents_alone: impl FnOnce() -> BTreeSet<u32>) -> Self {
        if !users.is_empty() {
            return Self::Users(users);
        }
        let agents = agents_alone();
        if agents.is_empty() {
            Self::Nowhere
        } else {
            Self::Agents(agents)
        }
    }

    pub fn displays(&self) -> Vec<u32> {
        match self {
            Self::Nowhere => Vec::new(),
            Self::Users(ids) | Self::Agents(ids) => ids.iter().copied().collect(),
        }
    }

    /// Whether the glow went from the user's screens to Agent Displays or
    /// back, as when the lid closes or opens. What was allowed under one
    /// doesn't carry over to the other.
    pub fn moved(&self, now: &Self) -> bool {
        matches!(
            (self, now),
            (Self::Users(_), Self::Agents(_)) | (Self::Agents(_), Self::Users(_))
        )
    }

    /// Why the next real event must not go to `target` while the glow shows
    /// here, with the displays read again just before it: whether a screen
    /// of the user's is awake, and `agents_alone`.
    pub fn lapse(
        &self,
        target: u32,
        users_awake: impl FnOnce() -> bool,
        agents_alone: impl FnOnce() -> BTreeSet<u32>,
    ) -> Option<&'static str> {
        match self {
            Self::Nowhere => Some(NOT_SHOWN),
            Self::Users(_) => (!users_awake()).then_some(ASLEEP),
            Self::Agents(shown) if *shown != agents_alone() => Some(SCREENS_CHANGED),
            Self::Agents(shown) => (!shown.contains(&target)).then_some(NOT_ON_TARGET),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILTIN: u32 = 1;
    const MAIN: u32 = 6;
    const TARGET: u32 = 8;
    const CLOSET: u32 = 1759;

    fn display(id: u32, role: DisplayRole, lit: bool) -> Online {
        Online { id, role, lit }
    }

    fn agent(id: u32) -> Online {
        display(id, DisplayRole::Agent, true)
    }

    fn set(ids: &[u32]) -> BTreeSet<u32> {
        ids.iter().copied().collect()
    }

    /// Where the glow shows with `online` displays, as the app reads it.
    fn place(online: &[Online]) -> Place {
        let users = online
            .iter()
            .filter(|d| d.role == DisplayRole::User && d.lit)
            .map(|d| d.id)
            .collect();
        Place::find(users, || agents_alone(Some(online)))
    }

    fn lapse(shown: &Place, online: &[Online], target: u32) -> Option<&'static str> {
        let awake = online.iter().any(|d| d.role == DisplayRole::User && d.lit);
        shown.lapse(target, || awake, || agents_alone(Some(online)))
    }

    #[test]
    fn with_the_lid_closed_it_shows_on_every_agent_display() {
        let online = [
            agent(MAIN),
            agent(TARGET),
            display(CLOSET, DisplayRole::Closet, true),
        ];
        let shown = place(&online);
        assert_eq!(shown, Place::Agents(set(&[MAIN, TARGET])));
        assert_eq!(shown.displays(), [MAIN, TARGET]);
        assert_eq!(lapse(&shown, &online, TARGET), None);
        assert_eq!(lapse(&shown, &online, CLOSET), Some(NOT_ON_TARGET));
        assert_eq!(lapse(&shown, &online, BUILTIN), Some(NOT_ON_TARGET));
    }

    #[test]
    fn a_screen_of_the_users_always_wins() {
        let online = [display(BUILTIN, DisplayRole::User, true), agent(TARGET)];
        let shown = place(&online);
        assert_eq!(shown, Place::Users(set(&[BUILTIN])));
        assert_eq!(lapse(&shown, &online, TARGET), None);
    }

    #[test]
    fn nothing_that_nobody_can_see_covers() {
        let asleep = display(BUILTIN, DisplayRole::User, false);
        let dark = display(MAIN, DisplayRole::Agent, false);
        let closet = display(CLOSET, DisplayRole::Closet, true);
        for online in [
            &[asleep, agent(TARGET)][..],
            &[dark, agent(TARGET)],
            &[closet],
            &[],
        ] {
            assert_eq!(place(online), Place::Nowhere, "{online:?}");
        }
        assert_eq!(agents_alone(None), set(&[]));
        assert_eq!(
            lapse(&Place::Nowhere, &[agent(TARGET)], TARGET),
            Some(NOT_SHOWN)
        );
    }

    #[test]
    fn a_change_of_displays_stops_the_next_event() {
        let closed = [agent(MAIN), agent(TARGET)];
        let shown = Place::Agents(set(&[MAIN, TARGET]));
        for now in [
            &[agent(MAIN), agent(TARGET), agent(9)][..],
            &[agent(TARGET)],
            &[],
            &[
                agent(MAIN),
                agent(TARGET),
                display(BUILTIN, DisplayRole::User, true),
            ],
            &[
                agent(MAIN),
                agent(TARGET),
                display(BUILTIN, DisplayRole::User, false),
            ],
            &[agent(MAIN), display(TARGET, DisplayRole::Agent, false)],
        ] {
            assert_eq!(lapse(&shown, now, TARGET), Some(SCREENS_CHANGED), "{now:?}");
        }
        // Closed under a glow on the user's screens: nothing goes out before
        // the grant has ended.
        let users = Place::Users(set(&[BUILTIN]));
        assert_eq!(lapse(&users, &closed, TARGET), Some(ASLEEP));
    }

    #[test]
    fn opening_or_closing_the_lid_moves_it() {
        let users = Place::Users(set(&[BUILTIN]));
        let agents = Place::Agents(set(&[MAIN]));
        assert!(users.moved(&agents));
        assert!(agents.moved(&users));
        assert!(!users.moved(&Place::Users(set(&[BUILTIN, 2]))));
        assert!(!agents.moved(&Place::Agents(set(&[MAIN, TARGET]))));
        assert!(!Place::Nowhere.moved(&agents));
        assert!(!agents.moved(&Place::Nowhere));
    }
}
