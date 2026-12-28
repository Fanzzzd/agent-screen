use super::repark::carried;
use super::{display_holding, same_frame};
use crate::model::{DisplayId, Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;

/// Put backs of one window per display change: an app that keeps moving its
/// window away has it.
pub const MAX_PUT_BACKS: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    target: WindowTarget,
    display: DisplayId,
    /// Where it was on the desktop.
    at: Rect,
    /// Where that display was.
    area: Rect,
    put_backs: u32,
}

/// Where the windows on Agent Displays were just before the displays
/// changed. An app may answer the change by moving its window onto a User
/// Display and shrinking it (#785); this says where the window goes back to.
/// A window that was on a User Display then stays there (#413).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BeforeChange {
    spots: BTreeMap<u32, Spot>,
    on_users: BTreeMap<u32, WindowTarget>,
}

/// A window as it is after the change.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub target: WindowTarget,
    pub frame: Rect,
    /// The Agent Display it is recorded on.
    pub owner: Option<DisplayId>,
    /// Taken Back or Kept, or its record says it left on its own.
    pub stays_away: bool,
}

impl Seen {
    /// Whether the window goes along when its Agent Display moves. One on a
    /// User Display (`on_users`) does only as a window of the display's: it is
    /// recorded there or its move waits for a retry, and neither its record
    /// nor the user's hand (`may_be_users_move`) took it off (#413).
    pub fn follows_display(&self, on_users: bool, retries: bool, may_be_users_move: bool) -> bool {
        !on_users || (self.owner.is_some() || retries) && !self.stays_away && !may_be_users_move
    }
}

/// A window its app moved onto a User Display as the displays changed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounced {
    pub target: WindowTarget,
    pub display: DisplayId,
    pub from: Rect,
    pub dest: Rect,
}

impl BeforeChange {
    /// `displays` lists every online display as `(id, area, is_agent)`.
    pub fn new(
        displays: &[(DisplayId, Rect, bool)],
        windows: impl IntoIterator<Item = (WindowTarget, Rect)>,
    ) -> Self {
        let areas: Vec<(DisplayId, Rect)> = displays.iter().map(|&(id, r, _)| (id, r)).collect();
        let mut before = Self::default();
        for (target, bounds) in windows {
            let on = display_holding(&bounds, &areas);
            let Some(&(display, area, agent)) = displays.iter().find(|d| Some(d.0) == on) else {
                continue;
            };
            if !agent {
                before.on_users.insert(target.window_id, target);
                continue;
            }
            let spot = Spot {
                target,
                display,
                at: bounds,
                area,
                put_backs: 0,
            };
            before.spots.insert(target.window_id, spot);
        }
        before
    }

    /// Add the windows on Agent Displays of `later` this one doesn't hold.
    /// One on a User Display then may be there by the change.
    pub fn add_missing(&mut self, later: Self) {
        for (window, spot) in later.spots {
            self.spots.entry(window).or_insert(spot);
        }
    }

    /// The frame `target` had on `display`, with the display at `area` now.
    /// None when it wasn't there.
    pub fn frame_on(&self, target: WindowTarget, display: DisplayId, area: &Rect) -> Option<Rect> {
        self.spots
            .get(&target.window_id)
            .filter(|s| s.target == target && s.display == display)
            .map(|s| carried(&s.at, &s.area, area))
    }

    /// Whether `window` is where its display took it: macOS moves a display's
    /// windows along itself. `moved` lists the displays that moved, where they
    /// are now. One opened too late to be noted counts once it is on one of them.
    pub fn went_along(&self, window: &Seen, moved: &[(DisplayId, Rect)]) -> bool {
        let (target, frame) = (window.target, &window.frame);
        let spot = self.spots.get(&target.window_id);
        let noted = spot.is_some_and(|s| s.target == target);
        moved.iter().any(|(display, area)| {
            if noted {
                self.frame_on(target, *display, area)
                    .is_some_and(|there| same_frame(&there, frame))
            } else {
                window.owner.is_none_or(|owner| owner == *display) && area.contains(frame.mid())
            }
        })
    }

    /// `target` is on a User Display on its own: it stays there, also when a
    /// move back is already planned.
    pub fn leave_with_user(&mut self, target: WindowTarget) {
        self.on_users.insert(target.window_id, target);
    }

    /// Forget where windows were on Agent Displays: they may have moved since.
    pub fn forget_spots(&mut self) {
        self.spots.clear();
    }

    /// Whether `target`, on a User Display at `frame` now, may be there by the
    /// user's hand: it was on one before the change, or it moved and the user
    /// touched something since that moves windows. With no `frame`, it may be
    /// anywhere.
    pub fn may_be_users_move(
        &self,
        target: WindowTarget,
        frame: Option<&Rect>,
        touched: bool,
    ) -> bool {
        self.on_users.get(&target.window_id) == Some(&target)
            || touched && frame.is_none_or(|frame| self.moved(target, frame))
    }

    /// Whether `target`, at `frame`, isn't where it was on an Agent Display:
    /// its app, the window server or the user moved it. One that was on none,
    /// as when the user's drag had already taken it off, counts as moved.
    fn moved(&self, target: WindowTarget, frame: &Rect) -> bool {
        self.spots
            .get(&target.window_id)
            .is_none_or(|s| s.target != target || !same_frame(&s.at, frame))
    }

    /// `frame_on`, counted as one put back. None after `MAX_PUT_BACKS`.
    pub fn put_back(
        &mut self,
        target: WindowTarget,
        display: DisplayId,
        area: &Rect,
    ) -> Option<Rect> {
        let frame = self.frame_on(target, display, area)?;
        let spot = self.spots.get_mut(&target.window_id)?;
        spot.put_backs += 1;
        (spot.put_backs <= MAX_PUT_BACKS).then_some(frame)
    }

    /// Those of `windows` that left one of the Agent Displays `agents` for
    /// `users`, the User Displays' areas, or that their app shrank as they
    /// were put back. Each counts as one put back. Once the user may have
    /// moved windows too (`user_touched`), only those that didn't move, under
    /// which a User Display came: nothing tells the user's move from the app's.
    pub fn bounced(
        &mut self,
        agents: &[(DisplayId, Rect)],
        users: &[Rect],
        windows: impl IntoIterator<Item = Seen>,
        user_touched: bool,
    ) -> Vec<Bounced> {
        let mut bounced = Vec::new();
        for seen in windows {
            let (target, from) = (seen.target, seen.frame);
            let Some(spot) = self.spots.get(&target.window_id).copied() else {
                continue;
            };
            let Some((display, area)) = agents.iter().find(|d| d.0 == spot.display) else {
                continue;
            };
            if user_touched && self.moved(target, &from) {
                continue;
            }
            if seen.stays_away || seen.owner.is_some_and(|o| o != spot.display) {
                continue;
            }
            let shrank = |spot: Rect| {
                same_frame(&from, &Rect::new(spot.x, spot.y, from.width, from.height))
                    && !same_frame(&from, &spot)
            };
            let away = users.iter().any(|u| u.contains(from.mid()))
                || (spot.put_backs > 0
                    && self.frame_on(target, *display, area).is_some_and(shrank));
            let Some(dest) = away
                .then(|| self.put_back(target, *display, area))
                .flatten()
            else {
                continue;
            };
            bounced.push(Bounced {
                target,
                display: *display,
                from,
                dest,
            });
        }
        bounced
    }
}
