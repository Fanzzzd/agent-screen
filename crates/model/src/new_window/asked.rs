//! Which of an app's new windows a catch takes when it takes only as many
//! as Agent Screen asked for: the first ones the app made, also while the
//! catch still looks at one of them (`caught::Caught::NotYet`). A later
//! window may be the user's. One the busy app can't describe as it shows
//! (#270) holds its place too, though the catch never takes it itself: the
//! launch does.

#[cfg(not(test))]
use crate::prelude::*;

/// Whether a window is one of those asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Now,
    /// Only if a window before it turns out not to be one.
    Later,
    Never,
}

/// A window an app made without describing it yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undescribed {
    /// The app gave the window's number.
    Numbered(u32),
    /// The app gave not even that.
    Unnumbered,
}

impl Undescribed {
    /// The window's number, if the app gave one.
    pub fn window_id(self) -> Option<u32> {
        match self {
            Self::Numbered(id) => Some(id),
            Self::Unnumbered => None,
        }
    }
}

/// An undecided window.
#[derive(Debug)]
struct Waiting {
    number: u64,
    undescribed: Option<Undescribed>,
}

/// The windows still to take, and those the catch has yet to decide.
#[derive(Debug)]
pub struct Asked {
    /// None for every window.
    left: Option<usize>,
    /// The undecided windows, in the order the app made them.
    line: Vec<Waiting>,
    next: u64,
    /// The first undescribed window whose turn came.
    undescribed: Option<Undescribed>,
}

impl Asked {
    pub fn new(limit: Option<usize>) -> Self {
        Self {
            left: limit,
            line: Vec::new(),
            next: 0,
            undescribed: None,
        }
    }

    /// The app made another window. Returns its place in line.
    pub fn enter(&mut self) -> u64 {
        self.join(None)
    }

    /// The app made a window it can't describe yet. It counts as taken as
    /// soon as its turn comes, for the launch to look at (`undescribed`). A
    /// catch that takes every window leaves it to the launch, which watches
    /// the app start.
    pub fn enter_undescribed(&mut self, window: Undescribed) {
        if self.left.is_some() {
            self.join(Some(window));
            self.take_undescribed();
        }
    }

    fn join(&mut self, undescribed: Option<Undescribed>) -> u64 {
        self.next += 1;
        self.line.push(Waiting {
            number: self.next,
            undescribed,
        });
        self.next
    }

    /// Take each undescribed window whose turn it is.
    fn take_undescribed(&mut self) {
        while let Some((number, window)) = self.line.iter().find_map(|w| {
            let window = w.undescribed?;
            (self.turn(w.number) == Turn::Now).then_some((w.number, window))
        }) {
            self.undescribed.get_or_insert(window);
            self.leave(number);
            self.left = self.left.map(|left| left - 1);
        }
    }

    /// The undescribed window that counts as one asked for, once nothing
    /// before it can be the one instead.
    pub fn undescribed(&self) -> Option<Undescribed> {
        self.undescribed
    }

    pub fn turn(&self, window: u64) -> Turn {
        let Some(at) = self.line.iter().position(|w| w.number == window) else {
            return Turn::Never;
        };
        match self.left {
            Some(0) => Turn::Never,
            Some(left) if at >= left => Turn::Later,
            _ => Turn::Now,
        }
    }

    /// The window is decided: one whose turn it was counts as taken.
    /// Returns whether it was.
    pub fn take(&mut self, window: u64) -> bool {
        let now = self.turn(window) == Turn::Now;
        self.leave(window);
        if now {
            self.left = self.left.map(|left| left - 1);
        }
        self.take_undescribed();
        now
    }

    /// The window isn't one asked for: the next in line moves up.
    pub fn pass(&mut self, window: u64) {
        self.leave(window);
        self.take_undescribed();
    }

    fn leave(&mut self, window: u64) {
        self.line.retain(|w| w.number != window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_as_many_windows_as_asked() {
        let mut asked = Asked::new(Some(1));
        let (first, users) = (asked.enter(), asked.enter());
        assert!(asked.take(first));
        assert_eq!(asked.turn(users), Turn::Never);
        assert!(!asked.take(users), "the user's next window stays");
        let mut every = Asked::new(None);
        for _ in 0..3 {
            let window = every.enter();
            assert!(every.take(window));
        }
    }

    #[test]
    fn a_window_being_looked_at_keeps_its_place_before_a_later_one() {
        let mut asked = Asked::new(Some(1));
        let first = asked.enter();
        let users = asked.enter();
        assert_eq!(asked.turn(users), Turn::Later);
        assert!(!asked.take(users), "decided before the first one");
        assert_eq!(asked.turn(first), Turn::Now);
        assert!(asked.take(first));
    }

    #[test]
    fn a_popup_that_stays_leaves_its_place_to_the_next_window() {
        let mut asked = Asked::new(Some(1));
        let (popup, second, third) = (asked.enter(), asked.enter(), asked.enter());
        asked.pass(popup);
        assert_eq!(asked.turn(third), Turn::Later, "in the app's order");
        assert!(asked.take(second));
        assert_eq!(asked.turn(third), Turn::Never);
    }

    /// The app made a pop-up, a window it couldn't describe, then a window
    /// of the user's.
    #[test]
    fn an_undescribed_window_keeps_its_place_behind_a_popup_that_stays() {
        let mut asked = Asked::new(Some(1));
        let popup = asked.enter();
        asked.enter_undescribed(Undescribed::Numbered(8));
        assert_eq!(asked.undescribed(), None, "the pop-up may be the one");
        let users = asked.enter();
        asked.pass(popup);
        assert_eq!(asked.undescribed(), Some(Undescribed::Numbered(8)));
        assert_eq!(asked.turn(users), Turn::Never);
        assert!(!asked.take(users), "the user's window stays");
    }

    #[test]
    fn an_undescribed_window_is_not_the_one_once_a_window_before_it_is() {
        let mut asked = Asked::new(Some(1));
        let first = asked.enter();
        asked.enter_undescribed(Undescribed::Unnumbered);
        assert!(asked.take(first));
        assert_eq!(asked.undescribed(), None);
    }

    #[test]
    fn an_undescribed_window_made_first_uses_up_the_launchs_one_window() {
        let mut asked = Asked::new(Some(1));
        asked.enter_undescribed(Undescribed::Unnumbered);
        assert_eq!(asked.undescribed(), Some(Undescribed::Unnumbered));
        let users = asked.enter();
        assert_eq!(asked.turn(users), Turn::Never, "the user's Command-N");
        asked.enter_undescribed(Undescribed::Numbered(9));
        assert_eq!(asked.undescribed(), Some(Undescribed::Unnumbered));
        // An app the launch starts: its launch watches it start.
        let mut every = Asked::new(None);
        every.enter_undescribed(Undescribed::Numbered(9));
        assert_eq!(every.undescribed(), None);
    }

    #[test]
    fn a_window_is_decided_once() {
        let mut asked = Asked::new(Some(2));
        let first = asked.enter();
        assert!(asked.take(first));
        assert!(!asked.take(first));
        assert_eq!(asked.left, Some(1));
        let mut every = Asked::new(None);
        let window = every.enter();
        every.pass(window);
        assert!(!every.take(window));
    }
}
