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

use crate::input_queue::Opened;
use crate::keychord::KeyChord;
use crate::model::Rect;
use crate::open_menu::{Listed, MENU_LAYER, Menu};

/// The longest a held grant keeps the agent's app in front, in ms, from
/// the click that began the hold or from the session's last typing.
pub const POPUP_HOLD_CAP_MS: u64 = 20_000;

/// The longest a hold lasts from the click that began it, in ms, however
/// long the session types.
pub const POPUP_HOLD_MAX_MS: u64 = 60_000;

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

/// The pop-up a click in app `pid` opened on `display`: a window of that
/// app, on screen after the click (`after`) and not before it (`before`),
/// both front to back, that is a menu or lies over a larger window of its
/// app (`open_menu::Menu::of`). An app that keeps one panel and orders it
/// in and out counts too: before the click it was not on screen.
pub fn opened(before: &[Listed], after: &[Listed], pid: i32, display: Rect) -> Option<Transient> {
    after.iter().enumerate().find_map(|(i, w)| {
        if w.pid != pid
            || w.alpha <= 0.0
            || !on(&display, &w.bounds)
            || before.iter().any(|b| b.window == w.window)
        {
            return None;
        }
        Menu::of(w, &after[i + 1..]).map(|m| Transient {
            window: m.window,
            bounds: m.bounds,
        })
    })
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

/// Whether control method `method` is an input that, once it has run for
/// the holding session on the held display, ends the hold: it chose in the
/// pop-up, or went elsewhere. A pointer move and a press still held end
/// nothing: a hover opens a submenu, and the release follows.
pub fn is_next_input(method: &str) -> bool {
    matches!(
        method,
        "click" | "mouseUp" | "drag" | "scroll" | "key" | "holdKey" | "type" | "elementAction"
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
    /// What control method `method` is, with its `keys` for a key and its
    /// `text` for typed text. Keys that do not parse are `Other`: the call
    /// is refused before it sends anything.
    pub fn of(method: &str, keys: Option<&str>, text: Option<&str>) -> Next {
        /// Return, keypad Enter, Tab and Escape.
        const MOVE_ON: [u16; 4] = [36, 76, 48, 53];
        match method {
            "key" | "holdKey" => match keys.map(KeyChord::parse_sequence) {
                Some(Ok(chords)) if chords.iter().any(|c| MOVE_ON.contains(&c.code)) => {
                    Next::MovesOn
                }
                Some(Ok(_)) => Next::Typing,
                _ => Next::Other,
            },
            "type" => match text {
                Some(text) if text.contains(['\n', '\r', '\t']) => Next::MovesOn,
                Some(_) => Next::Typing,
                None => Next::Other,
            },
            _ => Next::Other,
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
            BackgroundNote::ClosedAtOnce => {
                "A pop-up of this app opened at the click and closed at once: the app shows pop-ups only while it is in front, and here it works in the background. Make the click that opens one with real_input: true. Agent Screen then keeps the app in front until your next action on this display, so you can choose in the pop-up."
            }
            BackgroundNote::Known => {
                "This app shows pop-ups only while it is in front, and it is in the background now. If this click was meant to open a pop-up, a menu or a list, make it with real_input: true."
            }
            BackgroundNote::Elsewhere => {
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
                || before.iter().any(|b| b.window == w.window)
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
        let closed = self
            .appeared
            .iter()
            .any(|a| !now.iter().any(|w| w.window == *a));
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
mod tests {
    use super::*;
    use crate::autonomy::Mode;

    const DISPLAY: Rect = Rect::new(2000.0, 0.0, 1280.0, 800.0);

    fn window(window: u32, pid: i32, layer: i64, bounds: Rect) -> Listed {
        Listed {
            window,
            pid,
            layer,
            alpha: 1.0,
            bounds,
        }
    }

    fn main() -> Listed {
        window(1, 7, 0, Rect::new(2100.0, 100.0, 800.0, 600.0))
    }

    fn card(id: u32) -> Listed {
        window(id, 7, 0, Rect::new(2300.0, 150.0, 240.0, 180.0))
    }

    #[test]
    fn a_card_over_its_apps_window_is_the_pop_up_the_click_opened() {
        let got = opened(&[main()], &[card(2), main()], 7, DISPLAY);
        assert_eq!(
            got,
            Some(Transient {
                window: 2,
                bounds: card(2).bounds
            })
        );
    }

    #[test]
    fn a_panel_the_app_reuses_counts_as_opened() {
        // Ordered out before the click, so not on screen then; the same id.
        assert!(opened(&[main()], &[card(2), main()], 7, DISPLAY).is_some());
        // Already open before the click: the click opened nothing.
        assert_eq!(
            opened(&[card(2), main()], &[card(2), main()], 7, DISPLAY),
            None
        );
    }

    #[test]
    fn a_menu_at_the_menu_level_needs_no_window_under_it() {
        let menu = window(3, 7, MENU_LAYER, Rect::new(2900.0, 300.0, 200.0, 300.0));
        assert!(opened(&[main()], &[menu, main()], 7, DISPLAY).is_some());
    }

    #[test]
    fn another_apps_window_or_one_off_the_display_is_not_it() {
        // Another app's panel.
        let theirs = window(4, 9, 0, card(4).bounds);
        assert_eq!(opened(&[main()], &[theirs, main()], 7, DISPLAY), None);
        // The app's menu at the real pointer, on the user's screen.
        let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
        assert_eq!(opened(&[main()], &[away, main()], 7, DISPLAY), None);
        // Still invisible.
        let clear = Listed {
            alpha: 0.0,
            ..card(6)
        };
        assert_eq!(opened(&[main()], &[clear, main()], 7, DISPLAY), None);
    }

    #[test]
    fn a_second_document_window_is_not_a_pop_up() {
        // About the size of the first: two documents, stacked.
        let second = window(8, 7, 0, Rect::new(2150.0, 120.0, 780.0, 590.0));
        assert_eq!(opened(&[main()], &[second, main()], 7, DISPLAY), None);
    }

    #[test]
    fn only_a_grant_the_mode_opened_is_held_and_only_for_a_pop_up() {
        let t = Transient {
            window: 2,
            bounds: card(2).bounds,
        };
        assert_eq!(
            after_click(Some(&t), Opened::Mode(Mode::Auto), 1_000),
            After::Hold {
                until: 1_000 + POPUP_HOLD_CAP_MS
            }
        );
        assert_eq!(
            after_click(Some(&t), Opened::Mode(Mode::Yolo), 0),
            After::Hold {
                until: POPUP_HOLD_CAP_MS
            }
        );
        assert_eq!(
            after_click(None, Opened::Mode(Mode::Auto), 0),
            After::Restore
        );
        assert_eq!(after_click(Some(&t), Opened::User, 0), After::Restore);
    }

    #[test]
    fn the_next_input_is_one_that_acts_not_a_hover_or_a_look() {
        for method in [
            "click",
            "key",
            "type",
            "scroll",
            "drag",
            "mouseUp",
            "elementAction",
        ] {
            assert!(is_next_input(method), "{method}");
        }
        for method in [
            "move",
            "mouseDown",
            "screenshot",
            "windowState",
            "listWindows",
            "settle",
        ] {
            assert!(!is_next_input(method), "{method}");
        }
    }

    #[test]
    fn a_pop_up_that_opened_and_closed_in_the_background_gets_the_note() {
        assert_eq!(
            background_note(true, true, false, false),
            Some(BackgroundNote::ClosedAtOnce)
        );
        // It stayed open: nothing to say.
        assert_eq!(background_note(true, false, false, false), None);
        assert_eq!(background_note(true, false, false, true), None);
        // Nothing opened, in an app not known to do so.
        assert_eq!(background_note(false, false, false, false), None);
    }

    #[test]
    fn a_known_app_in_the_background_gets_the_note_when_nothing_opened() {
        assert_eq!(
            background_note(false, false, false, true),
            Some(BackgroundNote::Known)
        );
        assert_eq!(
            background_note(true, true, false, true),
            Some(BackgroundNote::ClosedAtOnce)
        );
    }

    #[test]
    fn a_display_hears_once_that_an_app_is_known_for_it() {
        assert!(tells(BackgroundNote::Known, true));
        assert!(!tells(BackgroundNote::Known, false));
        // What this click showed is said every time.
        for note in [BackgroundNote::ClosedAtOnce, BackgroundNote::Elsewhere] {
            assert!(tells(note, true) && tells(note, false));
        }
    }

    #[test]
    fn an_app_in_front_gets_no_note() {
        for (open, closed, learned) in [
            (true, true, false),
            (true, true, true),
            (false, false, true),
            (true, false, true),
        ] {
            assert_eq!(background_note(open, closed, true, learned), None);
        }
    }

    #[test]
    fn what_teaches_that_an_app_closes_its_pop_ups_in_the_background() {
        assert!(learns(true, true, false));
        assert!(!learns(true, true, true));
        assert!(!learns(true, false, false));
        assert!(!learns(false, false, false));
    }

    #[test]
    fn an_input_that_sent_something_ends_the_hold_and_one_that_sent_nothing_keeps_it() {
        assert_eq!(after_next_input(Next::Other, Input::Sent, true), Held::Ends);
        assert_eq!(
            after_next_input(Next::Other, Input::Sent, false),
            Held::Ends
        );
        // Refused before its press, as a click whose target changed: the
        // pop-up is still what the agent acts on next.
        for next in [Next::Other, Next::Typing, Next::MovesOn] {
            assert_eq!(after_next_input(next, Input::Nothing, false), Held::Stays);
        }
    }

    #[test]
    fn typing_into_the_field_keeps_the_hold_so_its_results_can_show() {
        // A search box whose results show only while the app is in front:
        // Select All, then the query, then a look at the results.
        for (method, keys, text) in [
            ("key", Some("cmd+a"), None),
            ("type", None, Some("Atticus")),
            ("key", Some("down down"), None),
            ("key", Some("backspace"), None),
            ("holdKey", Some("shift"), None),
        ] {
            let next = Next::of(method, keys, text);
            assert_eq!(next, Next::Typing, "{method} {keys:?} {text:?}");
            // Whether the app's pop-up is still open does not matter: its
            // results may come later.
            assert_eq!(after_next_input(next, Input::Sent, false), Held::Stays);
            assert_eq!(after_next_input(next, Input::Sent, true), Held::Stays);
        }
    }

    #[test]
    fn return_escape_and_tab_end_the_hold_unless_a_pop_up_is_still_open() {
        for (method, keys, text) in [
            ("key", Some("Return"), None),
            ("key", Some("enter"), None),
            ("key", Some("kp_enter"), None),
            ("key", Some("Escape"), None),
            ("key", Some("shift+tab"), None),
            ("key", Some("cmd+a Return"), None),
            ("type", None, Some("Atticus\n")),
            ("type", None, Some("a\tb")),
        ] {
            let next = Next::of(method, keys, text);
            assert_eq!(next, Next::MovesOn, "{method} {keys:?} {text:?}");
            // It chose a result, or closed the results: the user's front
            // app comes back.
            assert_eq!(after_next_input(next, Input::Sent, false), Held::Ends);
            // The results are still open, as after Tab: the agent chooses
            // in them next.
            assert_eq!(after_next_input(next, Input::Sent, true), Held::Stays);
        }
    }

    #[test]
    fn clicks_scrolls_drags_and_element_actions_are_not_typing() {
        for method in ["click", "mouseUp", "drag", "scroll", "elementAction"] {
            assert_eq!(Next::of(method, None, None), Next::Other, "{method}");
        }
        // Keys that do not parse are refused before they send anything.
        assert_eq!(Next::of("key", Some("cmd+nosuchkey"), None), Next::Other);
        assert_eq!(Next::of("type", None, None), Next::Other);
    }

    #[test]
    fn typing_renews_the_cap_up_to_an_absolute_bound() {
        assert_eq!(renewed(1_000, 5_000), 5_000 + POPUP_HOLD_CAP_MS);
        // Never later than the bound after the click, however long the
        // session types.
        assert_eq!(renewed(1_000, 50_000), 1_000 + POPUP_HOLD_MAX_MS);
        assert_eq!(renewed(1_000, 90_000), 1_000 + POPUP_HOLD_MAX_MS);
    }

    #[test]
    fn a_hold_follows_the_results_window_only_after_typing() {
        // The app drew the results for the new text in a new window.
        assert_eq!(follows(77, true, Some(78)), Some(78));
        // Nothing typed: the pop-up closed, and with it the hold.
        assert_eq!(follows(77, false, Some(78)), None);
        assert_eq!(follows(77, true, None), None);
        assert_eq!(follows(77, true, Some(77)), None);
    }

    #[test]
    fn a_hold_teaches_only_when_a_confirmed_restore_changed_the_front_app() {
        // Open, in front, until the user's app 9 was put back and is in
        // front; gone after.
        let taught = HoldEnd {
            acted: false,
            open_before: true,
            front_before: true,
            restored_to: Some(9),
            front_after: Some(9),
            open_after: false,
        };
        assert!(learned_from_hold(7, taught));
        // Already closed before the front went back, or still open after.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                open_before: false,
                ..taught
            }
        ));
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                open_after: true,
                ..taught
            }
        ));
        // The grant's end only checked the user's front app, the restore
        // failed or was not confirmed, or the app to put back is unknown.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                restored_to: None,
                ..taught
            }
        ));
        // macOS names no front app after: unknown is no change.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                front_after: None,
                ..taught
            }
        ));
        // Another app than the one put back is in front after.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                front_after: Some(11),
                ..taught
            }
        ));
        // The pop-up's own app was the one put back, or came back.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                restored_to: Some(7),
                front_after: Some(7),
                ..taught
            }
        ));
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                front_after: Some(7),
                ..taught
            }
        ));
        // The app was no longer in front as the hold ended.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                front_before: false,
                ..taught
            }
        ));
        // The agent's next input ran: a choice in the pop-up closes it.
        assert!(!learned_from_hold(
            7,
            HoldEnd {
                acted: true,
                ..taught
            }
        ));
        assert!(!learned_from_hold(7, HoldEnd::default()));
    }

    const BACK: fn() -> bool = || false;
    const FRONT: fn() -> bool = || true;

    #[test]
    fn a_watch_sees_a_pop_up_appear_and_go() {
        let mut watch = Watch::default();
        let before = [main()];
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(!watch.seen_open && !watch.seen_closed);
        watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
        assert!(watch.seen_open && !watch.seen_closed && !watch.settled());
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(watch.seen_closed && watch.settled());
        assert_eq!(watch.note(false), Some(BackgroundNote::ClosedAtOnce));
        assert!(watch.teaches());
    }

    #[test]
    fn the_front_app_is_read_with_the_look_that_saw_the_pop_up_gone() {
        let before = [main()];
        // In front as its pop-up closed: it closed for another reason,
        // whatever is in front when the reply comes.
        let mut watch = Watch::default();
        watch.look(&before, &[card(2), main()], 7, DISPLAY, || {
            panic!("asked before the pop-up was gone")
        });
        watch.look(&before, &[main()], 7, DISPLAY, FRONT);
        assert_eq!(watch.note(false), None);
        assert_eq!(watch.note(true), None);
        assert!(!watch.teaches());
        // Asked once: a later look does not read it again.
        watch.look(&before, &[main()], 7, DISPLAY, || {
            panic!("asked a second time")
        });
        // In the background then, and brought forward only after: told.
        let mut watch = Watch::default();
        watch.look(&before, &[card(2), main()], 7, DISPLAY, FRONT);
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        watch.end(true);
        assert_eq!(watch.note(false), Some(BackgroundNote::ClosedAtOnce));
        assert!(watch.teaches());
    }

    #[test]
    fn a_watch_looks_often_for_a_pop_up_to_open_and_less_often_for_it_to_close() {
        let before = [main()];
        let mut watch = Watch::default();
        // Nothing yet: a pop-up may come and go between two looks.
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert_eq!(watch.look_in_ms(), WATCH_LOOK_MS);
        // Open: its close stays to be seen.
        watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
        assert_eq!(watch.look_in_ms(), WATCH_OPEN_LOOK_MS);
        const { assert!(WATCH_OPEN_LOOK_MS > WATCH_LOOK_MS) };
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(watch.finished());
    }

    #[test]
    fn a_watch_has_no_note_until_it_is_finished() {
        let mut watch = Watch::default();
        let before = [main()];
        // Nothing yet, 200 ms after the click, in an app known for it: the
        // pop-up may still open, so the watch stays and says nothing.
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(!watch.finished());
        assert_eq!(watch.note(true), None);
        // It opens late, and shows in the click's own screenshot: still
        // watched, still nothing to say.
        watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
        assert!(!watch.finished());
        assert_eq!(watch.note(true), None);
        // It closes after that reply: the next reply tells.
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(watch.finished());
        assert_eq!(watch.note(true), Some(BackgroundNote::ClosedAtOnce));
        // Nothing ever opened: finished when its time is up, and only
        // then known for it.
        let mut quiet = Watch::default();
        quiet.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(!quiet.finished());
        assert_eq!(quiet.note(true), None);
        quiet.end(false);
        assert!(quiet.finished());
        assert_eq!(quiet.note(true), Some(BackgroundNote::Known));
        assert_eq!(quiet.note(false), None);
        // In front as its time was up: an app in front shows its pop-ups.
        let mut front = Watch::default();
        front.end(true);
        assert_eq!(front.note(true), None);
        // A pop-up off the display settles it at once.
        let mut away = Watch::default();
        let menu = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
        away.look(&before, &[menu, main()], 7, DISPLAY, BACK);
        assert!(away.finished());
    }

    #[test]
    fn a_watch_the_next_input_cut_short_does_not_say_nothing_opened() {
        let before = [main()];
        let mut watch = Watch::default();
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        watch.cut();
        // Finished, so a reply takes it away, with no note: its time was
        // not up, and the pop-up might have opened yet.
        assert!(watch.finished());
        assert_eq!(watch.note(true), None);
        // It looks no more: the input may close a pop-up itself.
        watch.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert!(!watch.seen_open && !watch.seen_closed);
        watch.end(false);
        assert_eq!(watch.note(true), None);
        // What it saw before the input stays.
        let mut seen = Watch::default();
        seen.look(&before, &[card(2), main()], 7, DISPLAY, BACK);
        seen.look(&before, &[main()], 7, DISPLAY, BACK);
        seen.cut();
        assert_eq!(seen.note(false), Some(BackgroundNote::ClosedAtOnce));
        // An ended watch stays ended.
        let mut ended = Watch::default();
        ended.end(false);
        ended.cut();
        assert_eq!(ended.note(true), Some(BackgroundNote::Known));
    }

    #[test]
    fn a_watch_ignores_what_was_open_before_and_other_apps() {
        let mut watch = Watch::default();
        let before = [card(2), main()];
        // The card open before the click closes: the click closed it.
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        // Another app's panel comes and goes.
        watch.look(
            &before,
            &[window(4, 9, 0, card(4).bounds), main()],
            7,
            DISPLAY,
            BACK,
        );
        watch.look(&before, &[main()], 7, DISPLAY, BACK);
        assert_eq!(watch, Watch::default());
        assert_eq!(watch.note(false), None);
    }

    #[test]
    fn a_watch_reports_a_menu_that_opened_off_the_display() {
        let mut watch = Watch::default();
        let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
        watch.look(&[main()], &[away, main()], 7, DISPLAY, BACK);
        assert!(watch.elsewhere && !watch.seen_open);
        assert_eq!(watch.note(false), Some(BackgroundNote::Elsewhere));
        // In front too: the pointer is the user's either way.
        let mut watch = Watch::default();
        watch.look(&[main()], &[away, main()], 7, DISPLAY, FRONT);
        watch.end(true);
        assert_eq!(watch.note(false), Some(BackgroundNote::Elsewhere));
        // A new document window elsewhere is not a pop-up.
        let mut watch = Watch::default();
        let document = window(6, 7, 0, Rect::new(100.0, 100.0, 600.0, 400.0));
        watch.look(&[main()], &[document, main()], 7, DISPLAY, BACK);
        assert!(!watch.elsewhere);
    }
}
