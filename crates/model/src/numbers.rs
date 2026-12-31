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

pub(crate) mod title;

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::sync::Arc;
use core::hash::Hash;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
use rustc_hash::FxHashMap;
use title::Title;

/// What tells an element apart from another view's element in the same
/// accessibility handle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Face {
    pub role: String,
    pub subrole: Option<String>,
    pub label: Option<String>,
}

impl Face {
    /// The role of an element whose app gives it none, and the subrole of one
    /// whose app fails to say it.
    pub const UNKNOWN: &'static str = "AXUnknown";

    /// Identity of a control described by the Linux or Windows tree vocabulary.
    pub fn from_tree_role(role: &str, label: Option<&str>) -> Self {
        let ax = match role {
            "textfield" | "spinner" => "AXTextField",
            "document" | "textarea" => "AXTextArea",
            "combobox" => "AXComboBox",
            "button" | "splitbutton" => "AXButton",
            "checkbox" => "AXCheckBox",
            "radiobutton" => "AXRadioButton",
            "link" => "AXLink",
            "menuitem" => "AXMenuItem",
            "statictext" => "AXStaticText",
            "window" => "AXWindow",
            "row" | "listitem" | "treeitem" | "dataitem" => "AXRow",
            "cell" => "AXCell",
            _ => role,
        };
        Self::new(ax, Some(role.into()), label, None)
    }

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
            "AXRadioButton" => {
                !matches!(self.subrole.as_deref(), Some("AXTabButton" | Self::UNKNOWN))
            }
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
        matches!(
            self.role.as_str(),
            "AXStaticText" | "AXRow" | "AXCell" | Self::UNKNOWN
        )
    }
}

/// An element as the app describes it now, with its window's title. A title
/// is None where the window has none or the element is a menu's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Live {
    pub face: Face,
    pub title: Option<String>,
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

/// Navigating input on its way to a display: from before it can go out
/// until [`Numbers::sent`] counted it, nothing vouches for the view.
#[derive(Clone, Debug, Default)]
pub struct Traffic(Arc<AtomicU64>);

impl Traffic {
    pub fn begin(&self) -> Delivery {
        self.0.fetch_add(1, SeqCst);
        Delivery(self.0.clone())
    }

    /// Whether any delivery but `own` ones goes out.
    fn navigating(&self, own: u64) -> bool {
        self.0.load(SeqCst) > own
    }
}

/// One delivery of navigating input, over once dropped.
#[derive(Debug)]
#[must_use]
pub struct Delivery(Arc<AtomicU64>);

impl Drop for Delivery {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

/// What happened to a window's view. Each [`Stamp`] reads it from any
/// thread, for as long as its action waits.
#[derive(Debug, Default)]
struct Clock {
    /// Counts the input and departures below.
    now: AtomicU64,
    navigated: AtomicU64,
    scrolled: AtomicU64,
    left: AtomicU64,
    /// Counts the titles the window had, for as many views.
    view: AtomicU64,
    traffic: Traffic,
}

impl Clock {
    fn tick(&self) -> u64 {
        self.now.fetch_add(1, SeqCst) + 1
    }
}

/// What the agent saw under a number. An action keeps the stamp it was
/// asked with, so a later read of the same number can't vouch for it.
#[derive(Clone, Debug)]
pub struct Stamp {
    face: Face,
    frame: Option<Rect>,
    title: Title,
    view: u64,
    at: u64,
    kept: Option<Kept>,
    /// The name the agent asked for it by, where its face doesn't hold it.
    said: Option<String>,
    /// Deliveries that are the action's own.
    own: u64,
    clock: Arc<Clock>,
}

/// A click in the text field itself, which kept it: whatever read the field
/// from `since` on, before the click at `at`, still names it.
#[derive(Clone, Copy, Debug)]
struct Kept {
    since: u64,
    at: u64,
}

impl Stamp {
    pub fn face(&self) -> &Face {
        &self.face
    }

    /// A name the element or, for a row, something in it must still have. A
    /// face leaves it out where it is a text's words or a row's content.
    pub fn said(&self) -> Option<&str> {
        self.said.as_deref()
    }

    /// For an action that runs within a [`Delivery`] of its own.
    #[must_use]
    pub fn delivering(self) -> Self {
        Self { own: 1, ..self }
    }

    /// The stamp once the app took its action's own edit, with the element
    /// as it is right after. A title read any later may be another view's.
    /// Without a title, or on another element, the one before holds.
    #[must_use]
    pub fn edited(self, now: &Live) -> Self {
        let title = now.title.as_deref();
        let own = title
            .filter(|now_titled| self.face.matches(&now.face) && !self.title.names(now_titled));
        Self {
            title: own.map_or(self.title, Title::of),
            // The edit may have been of the very text that named it.
            said: None,
            ..self
        }
    }

    /// Whether `now` still is what the agent saw, with no input since that
    /// may have changed the view.
    pub fn check(&self, now: &Live) -> Result<(), Stale> {
        self.compare(&now.face, now.title.as_deref())
    }

    /// As [`Self::check`], for a caller that can't ask the app again.
    pub fn still(&self) -> Result<(), Stale> {
        self.compare(&self.face, None)
    }

    fn compare(&self, face: &Face, title: Option<&str>) -> Result<(), Stale> {
        let retitled = title.is_some_and(|now| !self.title.names(now))
            || self.view != self.clock.view.load(SeqCst);
        if self.at < self.clock.left.load(SeqCst) || (retitled && !self.face.in_menu()) {
            return Err(Stale::View);
        }
        if !self.face.matches(face) {
            return Err(Stale::Face);
        }
        let navigated = (self.clock.traffic.navigating(self.own)
            || self.at < self.clock.navigated.load(SeqCst))
            && !self.face.named_control();
        let scrolled = self.at < self.clock.scrolled.load(SeqCst) && self.face.recycled();
        if navigated || scrolled {
            return Err(Stale::Input);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Numbers<E> {
    known: FxHashMap<E, usize>,
    elements: FxHashMap<usize, E>,
    next: usize,
    seen: FxHashMap<usize, Stamp>,
    /// As last read.
    title: Title,
    clock: Arc<Clock>,
}

/// Stamps outlive the numbers of a display that ended.
impl<E> Drop for Numbers<E> {
    fn drop(&mut self) {
        self.clock.left.store(u64::MAX, SeqCst);
    }
}

impl<E> Default for Numbers<E> {
    fn default() -> Self {
        Self {
            known: FxHashMap::default(),
            elements: FxHashMap::default(),
            next: 0,
            seen: FxHashMap::default(),
            title: Title::default(),
            clock: Arc::default(),
        }
    }
}

impl<E: Hash + Eq + Clone> Numbers<E> {
    /// Numbers of a window on the display `traffic` goes to.
    pub fn on(traffic: &Traffic) -> Self {
        let mut numbers = Self::default();
        numbers.clock = Arc::new(Clock {
            traffic: traffic.clone(),
            ..Clock::default()
        });
        numbers
    }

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

    pub fn epoch(&self) -> Epoch {
        Epoch(self.clock.now.load(SeqCst))
    }

    /// The agent got a tree with these numbers, each with its element's face
    /// and global frame, from a walk that began at `at` in a window titled
    /// `title`.
    pub fn saw(&mut self, shown: &[(usize, Face, Option<Rect>)], title: Option<&str>, at: Epoch) {
        self.retitle(title);
        let at = at.0.min(self.epoch().0);
        let view = self.clock.view.load(SeqCst);
        for (n, face, frame) in shown {
            if !self.elements.contains_key(n) {
                continue;
            }
            // A click during the walk that kept this element still does.
            let kept = self
                .seen
                .get(n)
                .filter(|before| before.view == view && before.face == *face)
                .and_then(|before| before.kept)
                .filter(|kept| kept.since <= at && at < kept.at);
            self.seen.insert(
                *n,
                Stamp {
                    face: face.clone(),
                    frame: *frame,
                    title: self.title.clone(),
                    view,
                    at: kept.map_or(at, |kept| kept.at),
                    kept,
                    said: None,
                    own: 0,
                    clock: self.clock.clone(),
                },
            );
        }
    }

    /// The number for an element the agent asked for by name, from a walk as
    /// in [`Self::saw`]. The agent saw nothing else of that walk, so every
    /// other number keeps naming what it did, and so does the element's own
    /// one: where that may name another view by now, or doesn't hold the
    /// name `said` ([`Stamp::said`]), the element gets a second number.
    pub fn found(
        &mut self,
        element: E,
        (face, frame): (Face, Option<Rect>),
        said: Option<String>,
        title: Option<&str>,
        at: Epoch,
    ) -> usize {
        let known = self.known.get(&element).copied();
        if let Some(n) = known
            && said.is_none()
            && self.stamp(n).is_some_and(|seen| seen.said.is_none())
            && self.check(n, &face, title).is_ok()
        {
            return n;
        }
        let n = self.fresh();
        if known.is_some() {
            self.elements.insert(n, element);
        } else {
            self.add(n, element);
        }
        self.saw(&[(n, face, frame)], title, at);
        if let Some(seen) = self.seen.get_mut(&n) {
            seen.said = said;
        }
        n
    }

    /// What the agent saw under number `n`, for an action to keep.
    pub fn stamp(&self, n: usize) -> Option<&Stamp> {
        self.seen.get(&n)
    }

    /// Input went out to the window's display. A click in a text field
    /// keeps that field.
    pub fn sent(&mut self, what: Sent) {
        let (navigated, left) = (&self.clock.navigated, &self.clock.left);
        let now = self.clock.tick();
        match what {
            Sent::Click(point) => {
                let since = navigated.load(SeqCst).max(left.load(SeqCst));
                for seen in self.seen.values_mut() {
                    if seen.face.takes_text()
                        && seen.at >= since
                        && seen.frame.is_some_and(|f| f.contains(point))
                    {
                        let before = seen.kept.filter(|kept| kept.at == seen.at);
                        seen.kept = Some(Kept {
                            since: before.map_or(since, |kept| kept.since),
                            at: now,
                        });
                        seen.at = now;
                    }
                }
                navigated.store(now, SeqCst);
            }
            Sent::Navigate => navigated.store(now, SeqCst),
            Sent::Scroll => self.clock.scrolled.store(now, SeqCst),
        }
    }

    /// The window left the display, so anyone may have used it. Its numbers
    /// stay used up.
    pub fn left(&mut self) {
        self.clock.left.store(self.clock.tick(), SeqCst);
    }

    /// Whether number `n` still names what the agent saw, given the element
    /// and window title as they are now.
    pub fn check(&mut self, n: usize, live: &Face, title: Option<&str>) -> Result<(), Stale> {
        self.retitle(title);
        let seen = self.seen.get(&n).ok_or(Stale::Unseen)?;
        seen.compare(live, title)
    }

    /// As [`Self::check`], excluding one navigating delivery of the caller's own.
    pub fn check_delivering(
        &mut self,
        n: usize,
        live: &Face,
        title: Option<&str>,
    ) -> Result<(), Stale> {
        self.retitle(title);
        let seen = self.seen.get(&n).ok_or(Stale::Unseen)?;
        seen.clone().delivering().compare(live, title)
    }

    /// An edit is over that left `after` ([`Stamp::edited`]): its view keeps
    /// its numbers under the title it has there. The numbers of a view that
    /// came since stay as they are.
    pub fn edited(&mut self, after: &Stamp) {
        let view = self.clock.view.load(SeqCst);
        if after.view != view || !Arc::ptr_eq(&after.clock, &self.clock) {
            return;
        }
        self.title = after.title.clone();
        for seen in self.seen.values_mut().filter(|seen| seen.view == view) {
            seen.title = self.title.clone();
        }
    }

    /// The window has this title now. One that changes back still showed
    /// another view in between.
    pub fn retitle(&mut self, title: Option<&str>) {
        if let Some(title) = title.filter(|now| !self.title.names(now)) {
            self.clock.view.fetch_add(1, SeqCst);
            self.title = Title::of(title);
        }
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
