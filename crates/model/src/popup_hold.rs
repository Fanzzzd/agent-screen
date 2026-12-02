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
//! it ends and restores as before.
//!
//! On the background route nothing brings the app to the front, so such a
//! pop-up closes as it opens, or never shows. The reply then says why, and
//! to make the click that opens one with `real_input`.

use crate::input_queue::Opened;
use crate::model::Rect;
use crate::open_menu::{Listed, MENU_LAYER, Menu};

/// The longest a held grant keeps the agent's app in front, in ms.
pub const POPUP_HOLD_CAP_MS: u64 = 20_000;

/// How long a real click's pop-up gets to show before the loan ends, in
/// ms, and how often to look.
pub const OPENS_WAIT_MS: u64 = 400;
pub const OPENS_LOOK_MS: u64 = 20;

/// How often to look whether a held pop-up is still open, in ms.
pub const HELD_LOOK_MS: u64 = 200;

/// How long a background click's pop-up is watched for, in ms, and how
/// often to look.
pub const WATCH_MS: u64 = 600;
pub const WATCH_LOOK_MS: u64 = 15;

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
    /// Another app is in front after: the user's front app came back, as
    /// macOS names it, not only as asked for.
    pub front_left: bool,
    /// The pop-up is still open after that.
    pub open_after: bool,
}

/// Whether a hold's end taught the same: the pop-up was open, with its app
/// in front, until the front app changed to another, and gone after, with
/// no input of the session's to close it. A grant whose end only checked
/// the user's front app, or whose restore failed, changed no front app and
/// teaches nothing: the pop-up closed for another reason.
pub fn learned_from_hold(end: HoldEnd) -> bool {
    !end.acted && end.open_before && end.front_before && end.front_left && !end.open_after
}

/// What happened to the app's pop-ups after a background click, from looks
/// at the window list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Watch {
    pub seen_open: bool,
    pub seen_closed: bool,
    /// A pop-up of the app opened off the display.
    pub elsewhere: bool,
    appeared: Vec<u32>,
}

impl Watch {
    /// One look: `before` is the window list before the click, `now` the
    /// list now, both front to back.
    pub fn look(&mut self, before: &[Listed], now: &[Listed], pid: i32, display: Rect) {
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
        self.seen_closed |= self
            .appeared
            .iter()
            .any(|a| !now.iter().any(|w| w.window == *a));
    }

    /// Nothing more to learn by looking again.
    pub fn settled(&self) -> bool {
        self.seen_open && self.seen_closed
    }

    /// Whether a reply takes this click's watch away with its note: once
    /// what it saw settles the note (a pop-up came and went, or opened off
    /// the display), or its time is up (`over`). Until then the watch
    /// stays for a later reply, so a pop-up that opens and closes after the
    /// click's own screenshot is still told.
    pub fn taken(&self, over: bool) -> bool {
        over || self.elsewhere || self.settled()
    }

    /// The note for the click's reply (`background_note`): a pop-up off
    /// the display comes first, as it is still open there.
    pub fn note(&self, app_front: bool, learned: bool) -> Option<BackgroundNote> {
        if self.elsewhere {
            return Some(BackgroundNote::Elsewhere);
        }
        background_note(self.seen_open, self.seen_closed, app_front, learned)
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
    fn a_hold_teaches_only_when_the_front_app_changed_under_an_open_pop_up() {
        // Open, in front, until the user's front app came back; gone after.
        let taught = HoldEnd {
            acted: false,
            open_before: true,
            front_before: true,
            front_left: true,
            open_after: false,
        };
        assert!(learned_from_hold(taught));
        // Already closed before the front went back, or still open after.
        assert!(!learned_from_hold(HoldEnd {
            open_before: false,
            ..taught
        }));
        assert!(!learned_from_hold(HoldEnd {
            open_after: true,
            ..taught
        }));
        // The grant's end only checked the user's front app, or the restore
        // failed: no front app changed, so the pop-up closed another way.
        assert!(!learned_from_hold(HoldEnd {
            front_left: false,
            ..taught
        }));
        // The app was no longer in front as the hold ended.
        assert!(!learned_from_hold(HoldEnd {
            front_before: false,
            ..taught
        }));
        // The agent's next input ran: a choice in the pop-up closes it.
        assert!(!learned_from_hold(HoldEnd {
            acted: true,
            ..taught
        }));
        assert!(!learned_from_hold(HoldEnd::default()));
    }

    #[test]
    fn a_watch_sees_a_pop_up_appear_and_go() {
        let mut watch = Watch::default();
        let before = [main()];
        watch.look(&before, &[main()], 7, DISPLAY);
        assert!(!watch.seen_open && !watch.seen_closed);
        watch.look(&before, &[card(2), main()], 7, DISPLAY);
        assert!(watch.seen_open && !watch.seen_closed && !watch.settled());
        watch.look(&before, &[main()], 7, DISPLAY);
        assert!(watch.seen_closed && watch.settled());
        assert_eq!(watch.note(false, false), Some(BackgroundNote::ClosedAtOnce));
        assert_eq!(watch.note(true, false), None);
    }

    #[test]
    fn a_reply_takes_a_watch_only_once_it_is_settled_or_over() {
        let mut watch = Watch::default();
        let before = [main()];
        // Nothing yet, 200 ms after the click: the watch stays.
        watch.look(&before, &[main()], 7, DISPLAY);
        assert!(!watch.taken(false));
        // The pop-up shows in the click's own screenshot: still watched.
        watch.look(&before, &[card(2), main()], 7, DISPLAY);
        assert!(!watch.taken(false));
        assert_eq!(watch.note(false, false), None);
        // It closes after that reply: the next reply tells.
        watch.look(&before, &[main()], 7, DISPLAY);
        assert!(watch.taken(false));
        assert_eq!(watch.note(false, false), Some(BackgroundNote::ClosedAtOnce));
        // Nothing ever opened: taken when its time is up.
        let quiet = Watch::default();
        assert!(!quiet.taken(false));
        assert!(quiet.taken(true));
        // A pop-up off the display settles it at once.
        let mut away = Watch::default();
        let menu = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
        away.look(&before, &[menu, main()], 7, DISPLAY);
        assert!(away.taken(false));
    }

    #[test]
    fn a_watch_ignores_what_was_open_before_and_other_apps() {
        let mut watch = Watch::default();
        let before = [card(2), main()];
        // The card open before the click closes: the click closed it.
        watch.look(&before, &[main()], 7, DISPLAY);
        // Another app's panel comes and goes.
        watch.look(
            &before,
            &[window(4, 9, 0, card(4).bounds), main()],
            7,
            DISPLAY,
        );
        watch.look(&before, &[main()], 7, DISPLAY);
        assert_eq!(watch, Watch::default());
        assert_eq!(watch.note(false, false), None);
    }

    #[test]
    fn a_watch_reports_a_menu_that_opened_off_the_display() {
        let mut watch = Watch::default();
        let away = window(5, 7, MENU_LAYER, Rect::new(300.0, 300.0, 180.0, 90.0));
        watch.look(&[main()], &[away, main()], 7, DISPLAY);
        assert!(watch.elsewhere && !watch.seen_open);
        assert_eq!(watch.note(false, false), Some(BackgroundNote::Elsewhere));
        // In front too: the pointer is the user's either way.
        assert_eq!(watch.note(true, false), Some(BackgroundNote::Elsewhere));
        // A new document window elsewhere is not a pop-up.
        let mut watch = Watch::default();
        let document = window(6, 7, 0, Rect::new(100.0, 100.0, 600.0, 400.0));
        watch.look(&[main()], &[document, main()], 7, DISPLAY);
        assert!(!watch.elsewhere);
    }
}
