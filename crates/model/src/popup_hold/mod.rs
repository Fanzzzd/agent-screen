//! A pop-up a real click opened stays open for the agent's next action
//! (#348, ADR 0028). Some apps draw their own pop-ups, as a chat app's
//! profile card and its "more" menu, and show them only while the app is
//! in front. A grant the Autonomy Mode opened ends as soon as its loan is
//! over and puts the user's front app back (ADR 0025), which closed the
//! pop-up the click had just opened: the agent saw it in the reply's
//! screenshot, and its next click landed on the window under it.
//!
//! So when a real click in such a grant opens a pop-up, the grant is held:
//! the app stays in front, with the Red Glow and the Input Bar, until the
//! session's next input on that display has run, the pop-up closes, the
//! user touches the mouse or keyboard, or `POPUP_HOLD_CAP_MS` passes. Then
//! it ends and restores as before. Keys and typed text the session sends
//! meanwhile keep it (`Next`): a search box's results show only while its
//! app is in front, and the agent types before it chooses.
//!
//! On the background route nothing brings the app to the front, so such a
//! pop-up closes as it opens, or never shows. The reply then says why, and
//! to make the click that opens one with `real_input`.

use crate::control_method::ControlMethod;
use crate::input_queue::Opened;
use crate::keychord::KeyChord;
use crate::model::Rect;
use crate::open_menu::{Listed, MENU_LAYER, Menu};
#[cfg(not(test))]
use crate::prelude::*;

/// Idle hold duration for an open pop-up, in ms, renewed by typing up to
/// `POPUP_HOLD_MAX_MS`.
pub const POPUP_HOLD_CAP_MS: u64 = 5_000;

/// Absolute bound on a pop-up hold from the click that opened it, in ms,
/// matching the hard input-lock dead-man switch (`MAX_LOCK_MS`).
pub const POPUP_HOLD_MAX_MS: u64 = crate::input_lock::MAX_LOCK_MS;

/// How long a real click's pop-up gets to show before the loan ends, in
/// ms, and how often to look.
pub const OPENS_WAIT_MS: u64 = 400;
pub const OPENS_LOOK_MS: u64 = 20;

/// How often to look whether a held pop-up is still open, in ms.
pub const HELD_LOOK_MS: u64 = 200;

/// How long a background click's pop-up is watched for, in ms, and how
/// often to look for one to open. A look reads only which windows are on
/// screen, so it can come more than once in a frame of the display: a
/// pop-up on screen for a frame is seen, however soon its app closed it.
pub const WATCH_MS: u64 = 600;
pub const WATCH_LOOK_MS: u64 = 5;

/// How often to look once a pop-up is open, in ms: what is left to see is
/// that it closes, and a window that left the screen stays gone, so a
/// later look sees it as surely as an early one.
pub const WATCH_OPEN_LOOK_MS: u64 = 25;

/// A pop-up of the agent's app on its display, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transient {
    pub window: u32,
    pub bounds: Rect,
}

/// Whether a window is on a display: by its middle, as a pop-up that
/// hangs over the display's edge still is.
fn on(display: &Rect, bounds: &Rect) -> bool {
    display.contains(bounds.mid())
}

/// Whether window `window` is in `listed` and shows at all. An app can keep
/// a pop-up on screen fully transparent and only raise its alpha to open it.
pub fn visible(listed: &[Listed], window: u32) -> bool {
    listed.iter().any(|w| w.window == window && w.alpha > 0.0)
}

/// The pop-up a click in app `pid` opened on `display`: a window of that
/// app, visible after the click (`after`) and not before it (`before`),
/// both front to back, that is a menu or lies over a larger window of its
/// app (`open_menu::Menu::of`). An app that keeps one panel and orders it
/// in and out counts too: before the click it was not visible.
pub fn opened(before: &[Listed], after: &[Listed], pid: i32, display: Rect) -> Option<Transient> {
    after.iter().enumerate().find_map(|(i, w)| {
        if w.pid != pid || w.alpha <= 0.0 || !on(&display, &w.bounds) || visible(before, w.window) {
            return None;
        }
        Menu::of(w, &after[i + 1..]).map(|m| Transient {
            window: m.window,
            bounds: m.bounds,
        })
    })
}

/// The menu a press in app `pid` opened on `display`: at the menu level, and
/// visible after the press but not just before it. `opened` also takes a
/// panel for a pop-up by its shape, and one of the user's can come with the
/// app as it comes forward: that is news for the agent, and never says whose
/// the window is.
pub fn opened_menu(before: &[Listed], after: &[Listed], pid: i32, display: Rect) -> Option<u32> {
    after
        .iter()
        .find(|w| {
            w.pid == pid
                && w.layer == MENU_LAYER
                && w.alpha > 0.0
                && on(&display, &w.bounds)
                && !visible(before, w.window)
        })
        .map(|w| w.window)
}

/// What a grant does once a real click's loan is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    /// End, and put the pointer and front app back, as before.
    Restore,
    /// Stay open, with the app in front, until `until` at the latest.
    Hold { until: u64 },
}

/// Whether the grant is held after a real click that opened `transient`,
/// at `now`. Only a grant the mode opened: it would end at once, while one
/// the user opened stays for its idle time, and a touch that ends it
/// leaves the front where it is (ADR 0013).
pub fn after_click(transient: Option<&Transient>, opened_by: Opened, now: u64) -> After {
    match (transient, opened_by) {
        (Some(_), Opened::Mode(_)) => After::Hold {
            until: now.saturating_add(POPUP_HOLD_CAP_MS),
        },
        _ => After::Restore,
    }
}

/// Whether display-scoped operation `op` is an input that, once it has run for
/// the holding session on the held display, ends the hold: it chose in the
/// pop-up, or went elsewhere. A pointer move and a press still held end
/// nothing: a hover opens a submenu, and the release follows.
pub const fn is_next_input(op: ControlMethod) -> bool {
    matches!(
        op,
        ControlMethod::Click
            | ControlMethod::MouseUp
            | ControlMethod::Drag
            | ControlMethod::Scroll
            | ControlMethod::Key
            | ControlMethod::HoldKey
            | ControlMethod::Type
            | ControlMethod::ElementAction
    )
}

/// What the holding session's next input on the held display does to the
/// pop-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// Typed text, or keys without Return, Enter, Escape or Tab: it edits
    /// the field the click put the caret in, or moves a highlight with
    /// the arrows. A search box's results show only while its app is in
    /// front, so the hold goes on.
    Typing,
    /// Return, Enter, Escape or Tab, alone or among other keys or text: it
    /// chooses, cancels or leaves the field. The hold goes on only while a
    /// pop-up of the app is still open after it.
    MovesOn,
    /// A click, a scroll, a drag or an element action: a choice in the
    /// pop-up, or elsewhere.
    Other,
}

impl Next {
    /// What display-scoped operation `op` is, with its `keys` for a key and its
    /// `text` for typed text. Keys that do not parse are `Other`: the call
    /// is refused before it sends anything.
    pub fn of(op: Option<ControlMethod>, keys: Option<&str>, text: Option<&str>) -> Self {
        /// Return, keypad Enter, Tab and Escape.
        const MOVE_ON: [u16; 4] = [36, 76, 48, 53];
        match op {
            Some(ControlMethod::Key | ControlMethod::HoldKey) => {
                match keys.map(KeyChord::parse_sequence) {
                    Some(Ok(chords)) if chords.iter().any(|c| MOVE_ON.contains(&c.code)) => {
                        Self::MovesOn
                    }
                    Some(Ok(_)) => Self::Typing,
                    _ => Self::Other,
                }
            }
            Some(ControlMethod::Type) => match text {
                Some(text) if text.contains(['\n', '\r', '\t']) => Self::MovesOn,
                Some(_) => Self::Typing,
                None => Self::Other,
            },
            _ => Self::Other,
        }
    }
}

/// What came of an input the holding session sent to the held display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// It went out, whole or in part.
    Sent,
    /// Nothing went out: it was refused first, as a click whose target
    /// changed, or it waits.
    Nothing,
}

/// What a hold does once its session's next input is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    /// It goes on, for the input the agent sends next, until another of
    /// its ends: the pop-up closes, the user touches, the cap.
    Stays,
    /// It is over: the grant ends and the user's front app comes back
    /// before anything else runs.
    Ends,
}

/// Whether a hold goes on after its session's next input on the display,
/// which did not open a pop-up of its own (`after_click` holds for that
/// one). `open_after` says whether a pop-up of the held app is still on
/// the display once the input ran. Typing keeps the hold: the app's
/// results show only while it is in front. Return, Enter, Escape or Tab
/// keep it only while a pop-up is still open, as results that stay after
/// Tab. Any other input that sent something ends it, whatever waits in
/// the queue. One that sent nothing chose nothing: the pop-up is still
/// what the agent acts on next.
pub fn after_next_input(next: Next, input: Input, open_after: bool) -> Held {
    match (input, next) {
        (Input::Nothing, _) | (Input::Sent, Next::Typing) => Held::Stays,
        (Input::Sent, Next::MovesOn) if open_after => Held::Stays,
        (Input::Sent, _) => Held::Ends,
    }
}

/// When a hold that began at `began` ends at the latest, once its session
/// typed at `now`: `POPUP_HOLD_CAP_MS` from then, and never later than
/// `POPUP_HOLD_MAX_MS` after the click.
pub fn renewed(began: u64, now: u64) -> u64 {
    now.saturating_add(POPUP_HOLD_CAP_MS)
        .min(began.saturating_add(POPUP_HOLD_MAX_MS))
}

/// The window a hold follows once its pop-up `window` left the screen:
/// `successor`, another pop-up of the same app on the display, when the
/// session typed since the click (`typed`), since an app may draw its
/// results for the new text in a new window. Otherwise None, and the hold
/// ends.
pub fn follows(window: u32, typed: bool, successor: Option<u32>) -> Option<u32> {
    successor.filter(|next| typed && *next != window)
}

/// What a background click's reply adds about the app's pop-ups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundNote {
    /// A pop-up opened at the click and the app closed it at once.
    ClosedAtOnce,
    /// Nothing opened, in an app known to close its pop-ups in the
    /// background.
    Known,
    /// A pop-up opened off the display, as one the app places at the real
    /// pointer.
    Elsewhere,
}

impl BackgroundNote {
    pub fn text(self) -> &'static str {
        match self {
            Self::ClosedAtOnce => {
                "A pop-up of this app opened at the click and closed at once: the app shows pop-ups only while it is in front, and here it works in the background. Make the click that opens one with real_input: true. Agent Screen then keeps the app in front until your next action on this display, so you can choose in the pop-up."
            }
            Self::Known => {
                "This app shows pop-ups only while it is in front, and it is in the background now. If this click was meant to open a pop-up, a menu or a list, make it with real_input: true."
            }
            Self::Elsewhere => {
                "The click opened a pop-up at the user's pointer, off this display, where you can't see or use it: the app places it at the real pointer. Make the click that opens it with real_input: true, which puts the pointer on this display first."
            }
        }
    }
}

/// The note for a background click, if any: a pop-up of the app was seen
/// to open (`seen_open`) and to close again (`seen_closed`) right after
/// it, the app is in front or not (`app_front`), and its pop-ups are known
/// to close when it leaves the front (`learned`). An app in front shows
/// its pop-ups, and one that closed there closed for another reason.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "public API: each flag is one independent fact"
)]
pub fn background_note(
    seen_open: bool,
    seen_closed: bool,
    app_front: bool,
    learned: bool,
) -> Option<BackgroundNote> {
    if app_front {
        return None;
    }
    match (seen_open, seen_closed) {
        (true, true) => Some(BackgroundNote::ClosedAtOnce),
        (false, _) if learned => Some(BackgroundNote::Known),
        _ => None,
    }
}

/// Whether `note` goes into the reply: what a click showed always does,
/// and that the app is known for it only the first time a display hears
/// it (`first`), since most clicks open no pop-up.
pub fn tells(note: BackgroundNote, first: bool) -> bool {
    note != BackgroundNote::Known || first
}

/// Whether a background click taught that the app closes its pop-ups in
/// the background.
pub fn learns(seen_open: bool, seen_closed: bool, app_front: bool) -> bool {
    background_note(seen_open, seen_closed, app_front, false) == Some(BackgroundNote::ClosedAtOnce)
}

/// How a hold ended, for `learned_from_hold`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about how a hold ended"
)]
pub struct HoldEnd {
    /// The session acted on the display after the click that opened the
    /// pop-up: that input may have closed it, as a choice in a menu does.
    pub acted: bool,
    /// The pop-up was open as the hold ended, before anything was put back.
    pub open_before: bool,
    /// The pop-up's app was the front app then.
    pub front_before: bool,
    /// The app the grant's end put back in front, when it did and macOS
    /// confirmed it. None when the end only checked the front app, when
    /// the restore failed or was not confirmed, and when the app to put
    /// back is not known.
    pub restored_to: Option<i32>,
    /// The front app after that, as macOS names it. None when it names
    /// none.
    pub front_after: Option<i32>,
    /// The pop-up is still open after that.
    pub open_after: bool,
}

/// Whether a hold's end taught that app `owner` shows its pop-ups only in
/// front: the pop-up was open, with its app in front, until a confirmed
/// restore put another, known app in front, which is still there, and the
/// pop-up is gone, with no input of the session's to close it. A grant
/// whose end only checked the user's front app, whose restore failed, or
/// after which macOS names no front app or the pop-up's own, changed no
/// front app for sure and teaches nothing: the pop-up closed for another
/// reason.
pub fn learned_from_hold(owner: i32, end: HoldEnd) -> bool {
    !end.acted
        && end.open_before
        && end.front_before
        && end
            .restored_to
            .is_some_and(|to| to != owner && end.front_after == Some(to))
        && !end.open_after
}

/// What happened to the app's pop-ups after a background click, from looks
/// at the window list.
#[derive(Clone, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent sightings of the app's pop-ups, read by the macOS side"
)]
pub struct Watch {
    pub seen_open: bool,
    pub seen_closed: bool,
    /// A pop-up of the app opened off the display.
    pub elsewhere: bool,
    /// The app was in front at the look that saw its pop-up gone: it
    /// closed for another reason than the background.
    closed_in_front: bool,
    /// The watch ran its whole time (`end`), and whether the app was in
    /// front then.
    over: Option<bool>,
    /// The session's next input cut the watch short (`cut`).
    cut: bool,
    appeared: Vec<u32>,
}

impl Watch {
    /// One look: `before` is the window list before the click, `now` the
    /// list now, both front to back. `app_front` tells whether the app is
    /// in front, and is asked only at the look that first sees a pop-up
    /// gone: the front app is read with the change it explains, not when
    /// a reply comes for it. A watch that is over looks no more.
    pub fn look(
        &mut self,
        before: &[Listed],
        now: &[Listed],
        pid: i32,
        display: Rect,
        app_front: impl FnOnce() -> bool,
    ) {
        if self.over.is_some() || self.cut {
            return;
        }
        for (i, w) in now.iter().enumerate() {
            if w.pid != pid
                || w.alpha <= 0.0
                || self.appeared.contains(&w.window)
                || visible(before, w.window)
            {
                continue;
            }
            if !on(&display, &w.bounds) {
                // A new document window elsewhere is ADR 0007's: only a
                // menu or a floating panel is a pop-up there.
                self.elsewhere |= w.layer == MENU_LAYER || (1..=8).contains(&w.layer);
            } else if Menu::of(w, &now[i + 1..]).is_some() {
                self.seen_open = true;
                self.appeared.push(w.window);
            }
        }
        let closed = self.appeared.iter().any(|a| !visible(now, *a));
        if closed && !self.seen_closed {
            self.seen_closed = true;
            self.closed_in_front = app_front();
        }
    }

    /// How long until the next look, in ms: short while a pop-up may come
    /// and go between two looks, longer while one is open.
    pub fn look_in_ms(&self) -> u64 {
        if self.seen_open && !self.seen_closed {
            WATCH_OPEN_LOOK_MS
        } else {
            WATCH_LOOK_MS
        }
    }

    /// Nothing more to learn by looking again.
    pub fn settled(&self) -> bool {
        self.seen_open && self.seen_closed
    }

    /// The watch's time is up: it looks no more. `app_front` is whether
    /// the app is in front now, for a watch that saw nothing open.
    pub fn end(&mut self, app_front: bool) {
        if !self.cut {
            self.over.get_or_insert(app_front);
        }
    }

    /// The session's next input went out, which may close a pop-up itself:
    /// the watch looks no more. What it saw stays. That nothing opened it
    /// can no longer say, its time not being up.
    pub fn cut(&mut self) {
        self.cut |= self.over.is_none();
    }

    /// Whether the watch has its result: a pop-up came and went, one
    /// opened off the display, or it looks no more. Only then does a reply
    /// take it, with its note. Until then it has none, so a pop-up that
    /// opens late is not told as one that never opened, and one that
    /// closes after the click's own screenshot is still told, with a later
    /// reply.
    pub fn finished(&self) -> bool {
        self.over.is_some() || self.cut || self.elsewhere || self.settled()
    }

    /// The note for the click's reply (`background_note`), None while the
    /// watch is not `finished`: a pop-up off the display comes first, as
    /// it is still open there. The app counts as in front by what the
    /// watch read with the change: at the look that saw the pop-up gone,
    /// or as the watch's time was up with nothing opened.
    pub fn note(&self, learned: bool) -> Option<BackgroundNote> {
        if self.elsewhere {
            return Some(BackgroundNote::Elsewhere);
        }
        if self.settled() {
            return background_note(true, true, self.closed_in_front, learned);
        }
        // That nothing opened, or that what opened stayed, is known only
        // once the watch ran its whole time.
        background_note(self.seen_open, self.seen_closed, self.over?, learned)
    }

    /// Whether the watch taught that the app closes its pop-ups in the
    /// background (`learns`).
    pub fn teaches(&self) -> bool {
        learns(self.seen_open, self.seen_closed, self.closed_in_front)
    }
}

#[cfg(test)]
mod tests;
