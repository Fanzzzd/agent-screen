//! The windows the Viewer's Give menu lists (Move Here on a Manual
//! Display), and its search. The user's windows on their screens come
//! first, front to back; then the ones they minimized to the Dock, which a
//! pick brings out onto the display unseen (`bring_out`). A window of an
//! app the user hid, on another Space, or closed stays out: bringing it
//! would show the app's other windows on the user's screen, or
//! Accessibility can't reach it.

use crate::bring_out::Refusal;
use crate::placement::PutAway;
#[cfg(not(test))]
use crate::prelude::*;

/// Where one of the user's windows is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whereabouts {
    /// On screen. `on_agent_display`: on an Agent Display already, any
    /// instance's.
    OnScreen { on_agent_display: bool },
    /// Off screen, and why.
    Away(PutAway),
}

/// How a listed window shows in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listing {
    /// On the user's screen.
    Shown,
    /// Minimized to the Dock. `Err` when it can't come out unseen now, as
    /// while its app is in front: the row shows, dimmed, with why.
    Minimized(Result<(), Refusal>),
}

impl Listing {
    /// Whether a pick may hand it over.
    pub fn pickable(self) -> bool {
        !matches!(self, Self::Minimized(Err(_)))
    }

    pub fn minimized(self) -> bool {
        matches!(self, Self::Minimized(_))
    }
}

/// Whether a window goes in the list, and how, from where it is.
/// `bring_out` says whether a minimized one may come out unseen now
/// (`bring_out::may_bring_out`).
pub fn listing(
    at: Whereabouts,
    bring_out: impl FnOnce() -> Result<(), Refusal>,
) -> Option<Listing> {
    match at {
        Whereabouts::OnScreen {
            on_agent_display: false,
        } => Some(Listing::Shown),
        Whereabouts::OnScreen {
            on_agent_display: true,
        } => None,
        Whereabouts::Away(why) if why.comes_out() => Some(Listing::Minimized(bring_out())),
        Whereabouts::Away(_) => None,
    }
}

/// The order rows show in, given each row's listing and window id in the
/// order the window server listed them (on screen: front to back): shown
/// windows first, as listed, then minimized ones, oldest first, those that
/// can come out before those that can't.
pub fn order(rows: &[(Listing, u32)]) -> Vec<usize> {
    let mut shown: Vec<usize> = (0..rows.len())
        .filter(|&i| !rows[i].0.minimized())
        .collect();
    let mut minimized: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].0.minimized()).collect();
    minimized.sort_by_key(|&i| (!rows[i].0.pickable(), rows[i].1));
    shown.append(&mut minimized);
    shown
}

/// Whether a row matches what the user typed: every word of `query`
/// appears in the app's name or the window's title, ignoring case. An
/// empty query matches every row.
pub fn matches(query: &str, app: &str, title: &str) -> bool {
    let haystack = format!("{app}\n{title}").to_lowercase();
    query
        .split_whitespace()
        .all(|word| haystack.contains(&word.to_lowercase()))
}

/// The rows that match `query`, by index, in order.
pub fn filter<'a>(query: &str, rows: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<usize> {
    rows.into_iter()
        .enumerate()
        .filter(|(_, (app, title))| matches(query, app, title))
        .map(|(i, _)| i)
        .collect()
}

/// Where the selection goes after an arrow key: `step` rows down (up when
/// negative) among `count` rows, skipping the rows `pickable` refuses, and
/// staying put at either end. None when no row can be picked.
pub fn step(
    selected: Option<usize>,
    step: isize,
    count: usize,
    pickable: impl Fn(usize) -> bool,
) -> Option<usize> {
    let first = (0..count).find(|&i| pickable(i));
    let Some(from) = selected.filter(|&i| i < count && pickable(i)) else {
        return if step < 0 {
            (0..count).rev().find(|&i| pickable(i))
        } else {
            first
        };
    };
    let mut at = from;
    loop {
        let next = match step.signum() {
            -1 => at.checked_sub(1),
            1 => Some(at + 1),
            _ => Some(at),
        };
        match next {
            Some(n) if n < count => at = n,
            _ => return Some(from),
        }
        if pickable(at) {
            return Some(at);
        }
    }
}

/// Where the selection jumps with Command and an arrow key: the first row
/// that can be picked, or with `last` the last one. None when none can.
pub fn jump(last: bool, count: usize, pickable: impl Fn(usize) -> bool) -> Option<usize> {
    if last {
        (0..count).rev().find(|&i| pickable(i))
    } else {
        (0..count).find(|&i| pickable(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_arrows_jump_to_the_first_or_last_row_that_can_be_picked() {
        let pickable = |i: usize| i != 0 && i != 4;
        assert_eq!(jump(false, 5, pickable), Some(1));
        assert_eq!(jump(true, 5, pickable), Some(3));
        assert_eq!(jump(true, 5, |_| true), Some(4));
        assert_eq!(jump(false, 5, |_| false), None);
        assert_eq!(jump(true, 0, |_| true), None);
    }

    #[test]
    fn the_users_windows_on_their_screens_are_listed() {
        let shown = Whereabouts::OnScreen {
            on_agent_display: false,
        };
        assert_eq!(listing(shown, || Ok(())), Some(Listing::Shown));
    }

    #[test]
    fn a_window_on_an_agent_display_is_not() {
        let there = Whereabouts::OnScreen {
            on_agent_display: true,
        };
        assert_eq!(listing(there, || Ok(())), None);
    }

    #[test]
    fn a_minimized_window_is_listed_as_minimized() {
        let away = Whereabouts::Away(PutAway::Minimized);
        assert_eq!(listing(away, || Ok(())), Some(Listing::Minimized(Ok(()))));
        let front = listing(away, || Err(Refusal::AppInFront)).unwrap();
        assert_eq!(front, Listing::Minimized(Err(Refusal::AppInFront)));
        assert!(front.minimized() && !front.pickable());
    }

    #[test]
    fn hidden_closed_and_other_space_windows_are_not() {
        for why in [
            PutAway::Hidden,
            PutAway::Closed,
            PutAway::OtherSpace,
            PutAway::Unknown,
        ] {
            let asked = std::cell::Cell::new(false);
            let listed = listing(Whereabouts::Away(why), || {
                asked.set(true);
                Ok(())
            });
            assert_eq!(listed, None, "{why:?}");
            assert!(!asked.get(), "{why:?}: no need to ask the app");
        }
    }

    #[test]
    fn shown_windows_come_first_then_minimized_oldest_first() {
        let rows = [
            (Listing::Minimized(Ok(())), 90),
            (Listing::Shown, 50),
            (Listing::Minimized(Err(Refusal::AppInFront)), 10),
            (Listing::Minimized(Ok(())), 20),
            (Listing::Shown, 40),
        ];
        assert_eq!(order(&rows), vec![1, 4, 3, 0, 2]);
    }

    #[test]
    fn search_matches_app_or_title_ignoring_case() {
        assert!(matches("", "Notes", "Shopping"));
        assert!(matches("notes", "Notes", "Shopping"));
        assert!(matches("SHOP", "Notes", "Shopping"));
        assert!(matches("notes shop", "Notes", "Shopping"));
        assert!(matches("  shop  ", "Notes", "Shopping"));
        assert!(matches("微信", "微信", "文件传输助手"));
        assert!(!matches("notes mail", "Notes", "Shopping"));
        assert!(!matches("safari", "Notes", "Shopping"));
    }

    #[test]
    fn filter_keeps_the_order() {
        let rows = [("Notes", "A"), ("Mail", "Inbox"), ("Notes", "B")];
        assert_eq!(filter("notes", rows), vec![0, 2]);
        assert_eq!(filter("", rows), vec![0, 1, 2]);
        assert!(filter("zz", rows).is_empty());
    }

    #[test]
    fn arrows_skip_rows_that_cant_be_picked_and_stop_at_the_ends() {
        let pickable = |i: usize| i != 2;
        assert_eq!(step(None, 1, 4, pickable), Some(0));
        assert_eq!(step(None, -1, 4, pickable), Some(3));
        assert_eq!(step(Some(0), 1, 4, pickable), Some(1));
        assert_eq!(step(Some(1), 1, 4, pickable), Some(3));
        assert_eq!(step(Some(3), 1, 4, pickable), Some(3));
        assert_eq!(step(Some(3), -1, 4, pickable), Some(1));
        assert_eq!(step(Some(0), -1, 4, pickable), Some(0));
        // The rows changed under the selection.
        assert_eq!(step(Some(9), 1, 4, pickable), Some(0));
        assert_eq!(step(Some(0), 1, 0, pickable), None);
        assert_eq!(step(None, 1, 2, |_| false), None);
    }
}
