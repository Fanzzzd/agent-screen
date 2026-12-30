//! Which displays the Red Glow shows on, and which display real input may
//! go to meanwhile.
//!
//! The user's own screens always win. With the lid closed and no other
//! screen connected, macOS lists no display of theirs online, and what
//! they can still see, as over a remote desktop, is the Agent Displays:
//! the glow then shows on all of them. A sleeping screen stays online and
//! rules that out, since nobody can see the glow.

use crate::autonomy::Blocker;
use crate::model::{DisplayRole, Rect};
use crate::open_menu::same_frame;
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
    pub asleep: bool,
}

/// CoreGraphics' two display lists, read one after the other.
#[derive(Clone, Copy, Debug)]
pub struct Reading<'a> {
    pub online: &'a [Online],
    /// The displays macOS draws on.
    pub active: &'a [u32],
    /// Which display change both lists are from, as a count that only goes
    /// up. None when one was under way or came between them.
    pub change: Option<u64>,
}

/// One display macOS draws on, and its global bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub role: DisplayRole,
    pub bounds: Rect,
}

/// Every Agent Display, from any instance, with no screen of the user's
/// connected, as of one display change. A change that ends with the same
/// displays still makes another value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alone {
    pub displays: BTreeSet<u32>,
    pub change: u64,
}

/// The Agent Displays the glow may show on in place of the user's screens.
/// None while a screen of the user's is in either list, awake or not, while
/// an Agent Display is dark, and when the lists couldn't be read or
/// disagree.
pub fn agents_alone(reading: Option<Reading<'_>>) -> Option<Alone> {
    let Reading {
        online,
        active,
        change,
    } = reading?;
    let mut displays = BTreeSet::new();
    for display in online {
        match display.role {
            DisplayRole::Closet => {}
            DisplayRole::Agent if !display.asleep && active.contains(&display.id) => {
                displays.insert(display.id);
            }
            DisplayRole::User | DisplayRole::Agent => return None,
        }
    }
    if active.iter().any(|id| online.iter().all(|d| d.id != *id)) {
        return None;
    }
    Some(Alone {
        displays,
        change: change?,
    })
    .filter(|alone| !alone.displays.is_empty())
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
    Agents(Alone),
}

/// How the glow stands since it came on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cover {
    /// It is off, or a screen lacks a visible glow window.
    Missing,
    /// The lid closed or opened since it came on, or it came on over Agent
    /// Displays and any display changed: what runs under it ends.
    Moved,
    /// Every screen of the user's.
    Users,
    /// Every Agent Display, with no screen of the user's connected.
    Agents,
}

impl Cover {
    /// Why a mode's grant ended here without the glow. `on_users` when a
    /// screen of the user's is on: one that lacks its glow window gets one
    /// again, and the next try waits for that.
    pub fn blocker(self, on_users: bool) -> Blocker {
        if self == Self::Missing && on_users {
            Blocker::Glow
        } else {
            Blocker::GlowUnproven
        }
    }
}

impl Place {
    pub fn find(users: BTreeSet<u32>, agents_alone: impl FnOnce() -> Option<Alone>) -> Self {
        if !users.is_empty() {
            return Self::Users(users);
        }
        agents_alone().map_or(Self::Nowhere, Self::Agents)
    }

    pub fn displays(&self) -> Vec<u32> {
        match self {
            Self::Nowhere => Vec::new(),
            Self::Users(ids) | Self::Agents(Alone { displays: ids, .. }) => {
                ids.iter().copied().collect()
            }
        }
    }

    /// Whether what was allowed with the glow here ends with it at `now`:
    /// the lid closed or opened, or on Agent Displays, any display changed.
    pub fn moved(&self, now: &Self) -> bool {
        match (self, now) {
            (Self::Nowhere, _) | (Self::Users(_), Self::Nowhere | Self::Users(_)) => false,
            (Self::Users(_), Self::Agents(_)) => true,
            (Self::Agents(_), now) => self != now,
        }
    }

    /// Whether real input allowed with the glow here may still go out once
    /// it shows at `next`. Input it may not stays ended, even when the glow
    /// comes back here.
    pub fn goes_on(&self, next: &Self) -> bool {
        *self != Self::Nowhere && *next != Self::Nowhere && !self.moved(next)
    }

    /// Whether glow windows with these `frames` cover every display macOS
    /// draws on here, the user's or the Agent Displays, as `active` lists
    /// them, None when they couldn't be read. A mirrored display shares its
    /// bounds with the one it mirrors.
    pub fn covered_by(&self, active: Option<&[Drawn]>, frames: &[Rect]) -> bool {
        let role = match self {
            Self::Nowhere => return false,
            Self::Users(_) => DisplayRole::User,
            Self::Agents(_) => DisplayRole::Agent,
        };
        let mut here = active
            .into_iter()
            .flatten()
            .filter(|d| d.role == role)
            .peekable();
        here.peek().is_some() && here.all(|d| frames.iter().any(|f| same_frame(f, &d.bounds)))
    }

    /// How the glow stands here once it came on at `began`; `everywhere`
    /// when each of the displays here shows it. A move ends what runs even
    /// while the new displays still lack it.
    pub fn cover(&self, began: &Self, everywhere: bool) -> Cover {
        match self {
            _ if began.moved(self) => Cover::Moved,
            _ if !everywhere => Cover::Missing,
            Self::Nowhere => Cover::Missing,
            Self::Users(_) => Cover::Users,
            Self::Agents(_) => Cover::Agents,
        }
    }

    /// Why the next real event must not go to `target` while the glow shows
    /// here, with the displays read again just before it: whether a screen
    /// of the user's is awake, and `agents_alone`.
    pub fn lapse(
        &self,
        target: u32,
        users_awake: impl FnOnce() -> bool,
        agents_alone: impl FnOnce() -> Option<Alone>,
    ) -> Option<&'static str> {
        match self {
            Self::Nowhere => Some(NOT_SHOWN),
            Self::Users(_) => (!users_awake()).then_some(ASLEEP),
            Self::Agents(shown) if agents_alone().as_ref() != Some(shown) => Some(SCREENS_CHANGED),
            Self::Agents(shown) => (!shown.displays.contains(&target)).then_some(NOT_ON_TARGET),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILTIN: u32 = 1;
    const MAIN: u32 = 6;
    const TARGET: u32 = 8;
    const CLOSET: u32 = 9;

    fn display(id: u32, role: DisplayRole) -> Online {
        Online {
            id,
            role,
            asleep: false,
        }
    }

    fn agent(id: u32) -> Online {
        display(id, DisplayRole::Agent)
    }

    fn user(id: u32) -> Online {
        display(id, DisplayRole::User)
    }

    fn asleep(display: Online) -> Online {
        Online {
            asleep: true,
            ..display
        }
    }

    fn set(ids: &[u32]) -> BTreeSet<u32> {
        ids.iter().copied().collect()
    }

    fn alone(ids: &[u32], change: u64) -> Alone {
        Alone {
            displays: set(ids),
            change,
        }
    }

    /// What the app reads with `online` displays, those awake active, after
    /// display change `change`.
    fn read(online: &[Online], change: u64) -> Option<Alone> {
        let active: Vec<u32> = online.iter().filter(|d| !d.asleep).map(|d| d.id).collect();
        agents_alone(Some(Reading {
            online,
            active: &active,
            change: Some(change),
        }))
    }

    fn agents(ids: &[u32], change: u64) -> Place {
        Place::Agents(alone(ids, change))
    }

    #[test]
    fn with_the_lid_closed_it_shows_on_every_agent_display() {
        let online = [
            agent(MAIN),
            agent(TARGET),
            display(CLOSET, DisplayRole::Closet),
        ];
        let shown = Place::find(set(&[]), || read(&online, 4));
        assert_eq!(shown, agents(&[MAIN, TARGET], 4));
        assert_eq!(shown.displays(), [MAIN, TARGET]);
        let lapse = |target| shown.lapse(target, || false, || read(&online, 4));
        assert_eq!(lapse(TARGET), None);
        assert_eq!(lapse(CLOSET), Some(NOT_ON_TARGET));
        assert_eq!(lapse(BUILTIN), Some(NOT_ON_TARGET));
    }

    #[test]
    fn a_screen_of_the_users_always_wins() {
        let shown = Place::find(set(&[BUILTIN]), || unreachable!());
        assert_eq!(shown, Place::Users(set(&[BUILTIN])));
        assert_eq!(shown.lapse(TARGET, || true, || unreachable!()), None);
        assert_eq!(
            shown.lapse(TARGET, || false, || unreachable!()),
            Some(ASLEEP)
        );
        assert!(!shown.moved(&Place::Users(set(&[BUILTIN, 2]))));
        assert!(!shown.moved(&Place::Nowhere));
        assert!(shown.moved(&agents(&[TARGET], 4)));
    }

    #[test]
    fn nothing_that_nobody_can_see_covers() {
        let closet = display(CLOSET, DisplayRole::Closet);
        for online in [
            &[asleep(user(BUILTIN)), agent(TARGET)][..],
            &[asleep(agent(MAIN)), agent(TARGET)],
            &[closet],
            &[],
        ] {
            assert_eq!(read(online, 4), None, "{online:?}");
        }
        assert_eq!(agents_alone(None), None);
        assert_eq!(
            Place::Nowhere.lapse(TARGET, || true, || None),
            Some(NOT_SHOWN)
        );
    }

    #[test]
    fn lists_that_disagree_cover_nothing() {
        let online = [agent(TARGET)];
        let read = |active: &[u32], change| {
            agents_alone(Some(Reading {
                online: &online,
                active,
                change,
            }))
        };
        assert_eq!(read(&[TARGET], Some(4)), Some(alone(&[TARGET], 4)));
        // The lid opened between the two reads.
        assert_eq!(read(&[BUILTIN, TARGET], Some(4)), None);
        assert_eq!(read(&[], Some(4)), None);
        assert_eq!(read(&[TARGET], None), None);
    }

    #[test]
    fn a_move_counts_before_the_new_displays_show_it() {
        let users = Place::Users(set(&[BUILTIN]));
        let agents = agents(&[TARGET], 4);
        for (began, now, everywhere, cover) in [
            (&users, &users, true, Cover::Users),
            (&users, &users, false, Cover::Missing),
            (&agents, &agents, true, Cover::Agents),
            (&agents, &agents, false, Cover::Missing),
            // The lid opens, whether or not the new glow is complete, and
            // while macOS lists no usable display in between.
            (&agents, &users, true, Cover::Moved),
            (&agents, &users, false, Cover::Moved),
            (&agents, &Place::Nowhere, false, Cover::Moved),
            // The lid closes. No screen at all may also be one asleep.
            (&users, &agents, false, Cover::Moved),
            (&users, &Place::Nowhere, false, Cover::Missing),
        ] {
            assert_eq!(now.cover(began, everywhere), cover, "{began:?} -> {now:?}");
        }
    }

    #[test]
    fn only_a_users_screen_that_lacks_its_glow_is_worth_a_wait() {
        assert_eq!(Cover::Missing.blocker(true), Blocker::Glow);
        assert_eq!(Cover::Missing.blocker(false), Blocker::GlowUnproven);
        for on_users in [true, false] {
            assert_eq!(Cover::Moved.blocker(on_users), Blocker::GlowUnproven);
        }
    }

    #[test]
    fn input_goes_on_only_where_the_glow_stays() {
        let users = Place::Users(set(&[BUILTIN]));
        let shown = agents(&[TARGET], 4);
        assert!(users.goes_on(&Place::Users(set(&[BUILTIN, 2]))));
        assert!(shown.goes_on(&agents(&[TARGET], 4)));
        for (was, next) in [
            (&users, &Place::Nowhere),
            (&users, &shown),
            (&shown, &Place::Nowhere),
            (&shown, &users),
            (&shown, &agents(&[TARGET], 5)),
            (&Place::Nowhere, &users),
            (&Place::Nowhere, &Place::Nowhere),
        ] {
            assert!(!was.goes_on(next), "{was:?} -> {next:?}");
        }
    }

    #[test]
    fn any_display_change_ends_what_runs_on_agent_displays() {
        let shown = agents(&[MAIN, TARGET], 4);
        let lapse = |now: &Option<Alone>| shown.lapse(TARGET, || true, || now.clone());
        assert_eq!(lapse(&Some(alone(&[MAIN, TARGET], 4))), None);
        assert!(!shown.moved(&agents(&[MAIN, TARGET], 4)));
        for now in [
            Some(alone(&[TARGET], 5)),
            Some(alone(&[MAIN, TARGET, 10], 5)),
            // One changed its size, or left and came back.
            Some(alone(&[MAIN, TARGET], 6)),
            // The lid opened, or a display changes right now.
            None,
        ] {
            assert_eq!(lapse(&now), Some(SCREENS_CHANGED), "{now:?}");
            let place = now.map_or(Place::Nowhere, Place::Agents);
            assert!(shown.moved(&place), "{place:?}");
        }
        assert!(shown.moved(&Place::Users(set(&[BUILTIN]))));
        assert!(!Place::Nowhere.moved(&shown));
    }

    #[test]
    fn the_glow_covers_only_every_display_drawn_on_as_it_lies_now() {
        let at = |x| Rect::new(x, 0.0, 800.0, 600.0);
        let on = |role, x| Drawn {
            role,
            bounds: at(x),
        };
        let (user, agent, closet) = (DisplayRole::User, DisplayRole::Agent, DisplayRole::Closet);
        let users = Place::Users(set(&[BUILTIN]));
        let a = on(user, 0.0);
        let covered = |active: &[Drawn], frames: &[Rect]| users.covered_by(Some(active), frames);

        assert!(covered(&[a], &[at(0.0)]));
        let b = on(user, 800.0);
        assert!(!covered(&[a, b], &[at(0.0)]), "AppKit lacks the new screen");
        assert!(covered(&[a, b], &[at(0.0), at(800.0)]));
        let moved = on(user, -800.0);
        assert!(!covered(&[a, moved], &[at(0.0), at(800.0)]), "it moved");
        assert!(covered(&[a, a], &[at(0.0)]), "a mirror shares its bounds");
        let theirs = [a, on(agent, 800.0), on(closet, 1600.0)];
        assert!(covered(&theirs, &[at(0.0)]), "only the user's count");
        assert!(
            !covered(&[on(agent, 800.0)], &[at(0.0)]),
            "the lid closed, or all of the user's sleep"
        );
        assert!(!users.covered_by(None, &[at(0.0)]), "CoreGraphics failed");

        let agents = Place::Agents(alone(&[MAIN, TARGET], 4));
        let both = [on(agent, 0.0), on(agent, 800.0)];
        assert!(!agents.covered_by(Some(&both), &[at(0.0)]));
        assert!(agents.covered_by(Some(&both), &[at(0.0), at(800.0)]));
        assert!(!Place::Nowhere.covered_by(Some(&both), &[at(0.0), at(800.0)]));
    }
}
