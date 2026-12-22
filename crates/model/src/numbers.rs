//! The numbers an agent uses for one window's elements.
//!
//! An element keeps its number across snapshots while it stays in the
//! window, and a new one gets the next unused number. An old number then
//! names the same element or none, never a different one: an agent acting
//! on a number from before a dialog opened can't press the wrong button.
//!
//! Apps reuse one element for several views, as a chat app shows every
//! conversation in the same text area. So each number also keeps what the
//! agent saw there ([`Numbers::saw`]), and [`Numbers::check`] refuses it
//! once the element, its window or the input since says the view may differ.

mod title;

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;
use core::hash::Hash;
use rustc_hash::FxHashMap;

/// What tells an element apart from another view's element in the same
/// accessibility handle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Face {
    pub role: String,
    pub subrole: Option<String>,
    pub label: Option<String>,
}

impl Face {
    /// The label is the title, or else the description, as in the tree.
    pub fn new(
        role: impl Into<String>,
        subrole: Option<String>,
        title: Option<&str>,
        description: Option<&str>,
    ) -> Self {
        let text = |t: Option<&str>| {
            let t: String = t?.chars().filter(|c| !title::invisible(*c)).collect();
            let t = t.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        Self {
            role: role.into(),
            subrole,
            label: text(title).or_else(|| text(description)),
        }
    }

    /// Whether `live` can be the same element of the same view. The label
    /// of a text or a window is content, which changes in place.
    pub fn matches(&self, live: &Self) -> bool {
        self.role == live.role
            && self.subrole == live.subrole
            && (matches!(self.role.as_str(), "AXStaticText" | "AXWindow")
                || self.label == live.label)
    }

    /// What an accessibility press on it sends. A button, checkbox, radio
    /// button or pop-up works in its view; anything else may open another.
    pub fn press(&self) -> Option<Sent> {
        let stays = match self.role.as_str() {
            "AXButton" | "AXCheckBox" | "AXPopUpButton" | "AXMenuButton" => true,
            "AXRadioButton" => self.subrole.as_deref() != Some("AXTabButton"),
            _ => false,
        };
        (!stays).then_some(Sent::Navigate)
    }

    fn in_menu(&self) -> bool {
        matches!(self.role.as_str(), "AXMenuItem" | "AXMenuBarItem")
    }

    fn takes_text(&self) -> bool {
        matches!(
            self.role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox"
        )
    }

    /// A control its label names: the same label after navigation is the
    /// same control.
    fn named_control(&self) -> bool {
        self.label.is_some()
            && matches!(
                self.role.as_str(),
                "AXButton"
                    | "AXCheckBox"
                    | "AXRadioButton"
                    | "AXPopUpButton"
                    | "AXMenuButton"
                    | "AXLink"
                    | "AXMenuItem"
                    | "AXMenuBarItem"
            )
    }

    /// Lists reuse these for other content as they scroll.
    fn recycled(&self) -> bool {
        matches!(self.role.as_str(), "AXStaticText" | "AXRow" | "AXCell")
    }
}

/// An element as the app describes it now, with its window's title. A title
/// is None where the window has none or the element is a menu's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Live {
    pub face: Face,
    pub title: Option<String>,
}

impl Live {
    /// Whether `now` still shows the element in the same view.
    pub fn matches(&self, now: &Self) -> bool {
        self.face.matches(&now.face)
            && (self.face.in_menu()
                || match (&self.title, &now.title) {
                    (Some(before), Some(now)) => title::plain(before) == title::plain(now),
                    _ => true,
                })
    }
}

/// Input that went out to a display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sent {
    /// A press at a global point.
    Click((f64, f64)),
    /// Input that may show another view, such as Return.
    Navigate,
    Scroll,
}

impl Sent {
    /// What an element's action sends, on an element with `face` at `frame`,
    /// when no click has to stand in for it. An edit keeps the view
    /// ([`Numbers::edited`]).
    pub fn of_action(action: &str, face: &Face, frame: Option<Rect>) -> Option<Self> {
        match action {
            "press" => face.press(),
            "click" | "double_click" | "right_click" => {
                Some(frame.map_or(Self::Navigate, |f| Self::Click(f.mid())))
            }
            "scroll_into_view" => Some(Self::Scroll),
            _ => None,
        }
    }
}

/// Whether an element's action edits its value.
pub fn edits(action: &str) -> bool {
    matches!(
        action,
        "set_value" | "insert_text" | "increment" | "decrement"
    )
}

/// Why a number no longer names what the agent saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stale {
    /// Its role or label differs.
    Face,
    /// Its window's title changed, or the window left the display.
    View,
    /// Input since may have changed the view.
    Input,
    /// No tree the agent got had it.
    Unseen,
}

impl Stale {
    /// For the agent. It names no title or label, which may be private.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Face => "its role or label changed since you read it",
            Self::View => {
                "the window's title changed, or the window left the display, since you read it"
            }
            Self::Input => {
                "input went to this display since you read it, and may have changed the view"
            }
            Self::Unseen => "it appeared after your last read",
        }
    }
}

/// A moment in a window's input, taken before a tree walk begins: input
/// during the walk then counts as after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Epoch(u64);

/// An element in a tree the agent got.
#[derive(Clone, Debug)]
struct Seen {
    face: Face,
    frame: Option<Rect>,
    /// The window's plain title then.
    title: Option<String>,
    /// The title changed since.
    retitled: bool,
    at: u64,
}

#[derive(Debug)]
pub struct Numbers<E> {
    known: FxHashMap<E, usize>,
    elements: FxHashMap<usize, E>,
    next: usize,
    seen: FxHashMap<usize, Seen>,
    /// The window's plain title, as last read.
    title: Option<String>,
    /// Counts the input and departures below.
    clock: u64,
    navigated: u64,
    scrolled: u64,
    left: u64,
}

impl<E> Default for Numbers<E> {
    fn default() -> Self {
        Self {
            known: FxHashMap::default(),
            elements: FxHashMap::default(),
            next: 0,
            seen: FxHashMap::default(),
            title: None,
            clock: 0,
            navigated: 0,
            scrolled: 0,
            left: 0,
        }
    }
}

impl<E: Hash + Eq + Clone> Numbers<E> {
    /// Number a new snapshot of the whole window, in walk order. Elements
    /// no longer in the window lose their numbers for good.
    pub fn renumber(&mut self, snapshot: Vec<E>) -> Vec<usize> {
        let mut before = core::mem::take(&mut self.known);
        self.elements.clear();
        let numbers = snapshot
            .into_iter()
            .map(|e| {
                let n = before.remove(&e).unwrap_or_else(|| self.fresh());
                self.add(n, e)
            })
            .collect();
        self.seen.retain(|n, _| self.elements.contains_key(n));
        numbers
    }

    /// Only a complete whole-window read can retire missing numbers.
    /// Subtree, shallow and budget-limited reads leave other numbers in
    /// place. The platform validates a retained element is still in this
    /// window before using it as a root or taking an action on it.
    pub fn refresh(&mut self, snapshot: Vec<E>, complete: bool) -> Vec<usize> {
        if complete {
            self.renumber(snapshot)
        } else {
            self.extend(snapshot)
        }
    }

    /// Number elements listed on top of the snapshot, such as a menu's
    /// items, keeping every number the window has.
    pub fn extend(&mut self, more: Vec<E>) -> Vec<usize> {
        more.into_iter()
            .map(|e| {
                let n = self.known.get(&e).copied().unwrap_or_else(|| self.fresh());
                self.add(n, e)
            })
            .collect()
    }

    pub fn get(&self, number: usize) -> Option<&E> {
        self.elements.get(&number)
    }

    /// Whether the number was ever given out in this window.
    pub fn issued(&self, number: usize) -> bool {
        number < self.next
    }

    pub fn len(&self) -> usize {
        self.elements.len()
    }

    pub fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    pub fn epoch(&self) -> Epoch {
        Epoch(self.clock)
    }

    /// The agent got a tree with these numbers, each with its element's face
    /// and global frame, from a walk that began at `at` in a window titled
    /// `title`.
    pub fn saw(&mut self, shown: &[(usize, Face, Option<Rect>)], title: Option<&str>, at: Epoch) {
        self.retitle(title);
        let at = at.0.min(self.clock);
        for (n, face, frame) in shown {
            if !self.elements.contains_key(n) {
                continue;
            }
            // A click during the walk that kept this element still does.
            let at = match self.seen.get(n) {
                Some(before) if !before.retitled && before.face == *face => at.max(before.at),
                _ => at,
            };
            self.seen.insert(
                *n,
                Seen {
                    face: face.clone(),
                    frame: *frame,
                    title: self.title.clone(),
                    retitled: false,
                    at,
                },
            );
        }
    }

    /// Input went out to the window's display. A click in a text field
    /// keeps that field.
    pub fn sent(&mut self, what: Sent) {
        self.clock += 1;
        match what {
            Sent::Click(point) => {
                for seen in self.seen.values_mut() {
                    if seen.face.takes_text()
                        && seen.at >= self.navigated
                        && seen.at >= self.left
                        && seen.frame.is_some_and(|f| f.contains(point))
                    {
                        seen.at = self.clock;
                    }
                }
                self.navigated = self.clock;
            }
            Sent::Navigate => self.navigated = self.clock,
            Sent::Scroll => self.scrolled = self.clock,
        }
    }

    /// The window left the display, so anyone may have used it. Its numbers
    /// stay used up.
    pub fn left(&mut self) {
        self.clock += 1;
        self.left = self.clock;
    }

    /// Whether number `n` still names what the agent saw, given the element
    /// and window title as they are now.
    pub fn check(&mut self, n: usize, live: &Face, title: Option<&str>) -> Result<(), Stale> {
        self.retitle(title);
        let seen = self.seen.get(&n).ok_or(Stale::Unseen)?;
        if seen.at < self.left || (seen.retitled && !seen.face.in_menu()) {
            return Err(Stale::View);
        }
        if !seen.face.matches(live) {
            return Err(Stale::Face);
        }
        let navigated = seen.at < self.navigated && !seen.face.named_control();
        let scrolled = seen.at < self.scrolled && seen.face.recycled();
        if navigated || scrolled {
            return Err(Stale::Input);
        }
        Ok(())
    }

    /// The agent edited an element, which may have changed the title its
    /// window shows for the same view.
    pub fn edited(&mut self, title: Option<&str>) {
        let Some(title) = title.map(title::plain) else {
            return;
        };
        for seen in self.seen.values_mut() {
            if !seen.retitled && seen.title == self.title {
                seen.title = Some(title.clone());
            }
        }
        self.title = Some(title);
    }

    /// The global frame number `n` had when the agent saw it.
    pub fn frame(&self, n: usize) -> Option<Rect> {
        self.seen.get(&n)?.frame
    }

    /// A title that changes back still showed another view in between.
    fn retitle(&mut self, title: Option<&str>) {
        let Some(title) = title.map(title::plain) else {
            return;
        };
        if self.title.as_ref() == Some(&title) {
            return;
        }
        for seen in self.seen.values_mut() {
            seen.retitled |= seen.title.as_ref().is_some_and(|t| *t != title);
        }
        self.title = Some(title);
    }

    fn fresh(&mut self) -> usize {
        self.next += 1;
        self.next - 1
    }

    fn add(&mut self, n: usize, e: E) -> usize {
        self.known.insert(e.clone(), n);
        self.elements.insert(n, e);
        n
    }
}

/// A tree whose lines start with walk-order numbers, such as "  [3] button",
/// with the numbers `numbers[3]` gives in their place.
pub fn relabel(tree: &str, numbers: &[usize]) -> String {
    tree.lines()
        .map(|line| {
            let body = line.trim_start();
            let indent = &line[..line.len() - body.len()];
            let walk = body
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .and_then(|(n, rest)| Some((numbers.get(n.parse::<usize>().ok()?)?, rest)));
            match walk {
                Some((n, rest)) => format!("{indent}[{n}]{rest}"),
                None => line.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
