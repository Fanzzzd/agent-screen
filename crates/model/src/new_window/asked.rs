//! Which of an app's new windows a catch takes when it takes only as many
//! as Agent Screen asked for: the first ones the app made, also while the
//! catch still looks at one of them (`caught::Caught::NotYet`). A later
//! window may be the user's.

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

/// The windows still to take, and those the catch has yet to decide.
#[derive(Debug)]
pub struct Asked {
    /// None for every window.
    left: Option<usize>,
    /// The undecided windows, in the order the app made them.
    line: Vec<u64>,
    next: u64,
}

impl Asked {
    pub fn new(limit: Option<usize>) -> Self {
        Self {
            left: limit,
            line: Vec::new(),
            next: 0,
        }
    }

    /// The app made another window. Returns its place in line.
    pub fn enter(&mut self) -> u64 {
        self.next += 1;
        self.line.push(self.next);
        self.next
    }

    pub fn turn(&self, window: u64) -> Turn {
        let Some(at) = self.line.iter().position(|&w| w == window) else {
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
        self.pass(window);
        if now {
            self.left = self.left.map(|left| left - 1);
        }
        now
    }

    /// The window isn't one asked for: the next in line moves up.
    pub fn pass(&mut self, window: u64) {
        self.line.retain(|&w| w != window);
    }

    /// How many more windows it takes beyond those in line, None for every
    /// one.
    pub fn free(&self) -> Option<usize> {
        self.left.map(|left| left.saturating_sub(self.line.len()))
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
        assert_eq!(asked.free(), Some(0), "nor may an undescribed one take it");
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

    #[test]
    fn a_window_is_decided_once() {
        let mut asked = Asked::new(Some(2));
        let first = asked.enter();
        assert!(asked.take(first));
        assert!(!asked.take(first));
        assert_eq!(asked.free(), Some(1));
        let mut every = Asked::new(None);
        let window = every.enter();
        every.pass(window);
        assert!(!every.take(window));
        assert_eq!(every.free(), None);
    }
}
