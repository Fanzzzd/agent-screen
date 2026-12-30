//! Which pop-up menus on an Agent Display count as open for the agent's
//! next input (#48, #79, #276). macOS closes an app's open menu at the
//! user's next click or key anywhere, so a click or key the agent meant
//! for a menu that closed since its last call would land on the window
//! under it, and is refused instead.
//!
//! A menu closed by a choice stays on screen a moment: `AppKit` flashes the
//! chosen item for about 70 ms with the menu opaque, then fades the menu
//! out over about 250 ms. Seen in that time, right after the agent's own
//! click, Return or press chose an item, it looked open, and the agent's
//! next input was refused as if the user had closed it. A menu is open
//! only while opaque, and after an input a menu that was open at the
//! agent's last call gets a moment to show it is closing.
//!
//! Chrome drops a click that comes while the menu a Return closed is
//! still fading: `AppKit` has not ended the menu's session yet. So the
//! agent's next click or key waits until a menu its last input closed
//! is gone, 400 ms at most.
//!
//! Some apps draw their own pop-ups: a chat app's profile card and its
//! "more" menu are borderless windows of the app at a document's level,
//! not `AppKit` menus, and close when the app leaves the front (#348, ADR
//! 0028). Such a pop-up is told by its shape, a window over a larger
//! window of its own app. A click aimed at one that the agent's last
//! screenshot showed, and that has closed since, is refused the same way.
//! Only that click: a status bubble or a tooltip has the same shape and
//! leaves by itself, and must not stop a key or a click elsewhere.

use crate::model::Rect;
#[cfg(not(test))]
use crate::prelude::*;
use crate::viewer_press::LIST_SHARE;

/// The level of a pop-up menu window (kCGPopUpMenuWindowLevel).
pub const MENU_LAYER: i64 = 101;

/// Whether a new window is a pop-up the app anchors itself, as a menu, a
/// completer's results or a search panel are.
pub fn is_popup(subrole: Option<&str>, layer: Option<i64>) -> bool {
    subrole == Some("AXSystemDialog") || layer == Some(MENU_LAYER)
}

/// Whether a window may be such a pop-up for all anyone knows: as an app
/// makes one, Accessibility describes it before `WindowServer` lists it
/// with its level (#702). A standard window never is.
pub fn may_be_popup(subrole: Option<&str>, layer: Option<i64>) -> bool {
    is_popup(subrole, layer) || (layer.is_none() && subrole != Some("AXStandardWindow"))
}

/// Preserve the app's anchor only when the whole pop-up fits on the
/// target display. Use the display edges, before the usual placement inset.
pub fn keep_popup_frame(
    display: Rect,
    frame: Option<Rect>,
    subrole: Option<&str>,
    layer: Option<i64>,
) -> bool {
    may_be_popup(subrole, layer)
        && frame.is_some_and(|f| f.width > 0.0 && f.height > 0.0 && f.kept_inside(&display) == f)
}

/// The levels of document windows, floating panels and modal panels: where
/// an app puts a pop-up it draws itself. Above them are the menu bar, the
/// Dock and tooltips.
pub const PANEL_LAYERS: core::ops::RangeInclusive<i64> = 0..=8;

/// A pop-up an app draws itself is at least this wide and tall, in points:
/// smaller windows are badges and resize handles.
pub const POPUP_MIN_SIDE: f64 = 40.0;

/// An on-screen window, as `WindowServer` lists it, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listed {
    pub window: u32,
    pub pid: i32,
    pub layer: i64,
    pub alpha: f64,
    pub bounds: Rect,
}

/// What makes a window a pop-up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// At the pop-up menu level: an `AppKit` menu, a web page's select.
    Menu,
    /// Drawn by the app: a window over a larger window of its own app.
    Transient,
}

/// A pop-up window on the display: a menu, or one the app draws itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Menu {
    pub window: u32,
    pub alpha: f64,
    pub kind: Kind,
    /// In global points.
    pub bounds: Rect,
}

impl Menu {
    /// `window` as a pop-up, given the windows behind it (`under`, front
    /// to back), or None for any other window: one at the menu level, or
    /// one that lies over a window of its own app and covers at most
    /// `LIST_SHARE` of it, as a list does over the window it belongs to
    /// in the Viewer. A second document window is
    /// about the size of the first, and an invisible window is a panel the
    /// app keeps around, ordered in with alpha 0.
    pub fn of(window: &Listed, under: &[Listed]) -> Option<Self> {
        let area = |r: &Rect| r.width * r.height;
        let kind = if window.layer == MENU_LAYER {
            Kind::Menu
        } else if PANEL_LAYERS.contains(&window.layer)
            && window.alpha > 0.0
            && window.bounds.width >= POPUP_MIN_SIDE
            && window.bounds.height >= POPUP_MIN_SIDE
            && under.iter().any(|u| {
                u.pid == window.pid
                    && PANEL_LAYERS.contains(&u.layer)
                    && u.alpha > 0.0
                    && u.bounds.intersects(&window.bounds)
                    && area(&window.bounds) <= LIST_SHARE * area(&u.bounds)
            })
        {
            Kind::Transient
        } else {
            return None;
        };
        Some(Self {
            window: window.window,
            alpha: window.alpha,
            kind,
            bounds: window.bounds,
        })
    }
}

/// The pop-ups among the on-screen windows `listed`, front to back, that
/// touch `display`.
pub fn popups(listed: &[Listed], display: Rect) -> Vec<Menu> {
    listed
        .iter()
        .enumerate()
        .filter(|(_, w)| w.bounds.intersects(&display))
        .filter_map(|(i, w)| Menu::of(w, &listed[i + 1..]))
        .collect()
}

/// How long, after an input, a menu that was open at the agent's last
/// call gets to start fading out, in ms: the chosen item's flash and some
/// margin.
pub const CLOSING_WAIT_MS: u64 = 300;

/// How often to look again during that wait, in ms.
pub const LOOK_EVERY_MS: u64 = 15;

/// How long the agent's next input waits at most for a menu its last
/// input closed to fade out, in ms: the fade and some margin.
pub const FADED_WAIT_MS: u64 = 400;

/// Whether `menu` is open: a menu fading out, after a choice or Escape,
/// is closing.
pub fn is_open(menu: &Menu) -> bool {
    menu.alpha >= 0.99
}

/// The open menus among `listed`: those at the menu level. A pop-up an app
/// drew itself is judged by `click_may_go` only.
pub fn open(listed: &[Menu]) -> Vec<u32> {
    listed
        .iter()
        .filter(|m| m.kind == Kind::Menu && is_open(m))
        .map(|m| m.window)
        .collect()
}

/// The menus to remember after an input, from what is listed now, or None
/// to look again: a menu open at the agent's last call (`seen`) that is
/// still opaque may be flashing the item the input chose. Once the wait
/// is over (`waited`), what is open stays open, as a menu after an arrow
/// key, a typed letter or a click on a submenu's item.
pub fn after_input(seen: &[u32], listed: &[Menu], waited: bool) -> Option<Vec<u32>> {
    let now = open(listed);
    if !waited && now.iter().any(|w| seen.contains(w)) {
        return None;
    }
    Some(now)
}

/// The menus an input closed: open before it (`seen`) and not after.
pub fn closed_by(seen: &[u32], after: &[u32]) -> Vec<u32> {
    seen.iter()
        .filter(|w| !after.contains(w))
        .copied()
        .collect()
}

/// Whether a menu the agent's last input closed (`closed`) is still
/// fading out, so its next input should wait: a click then gets lost.
pub fn closing(closed: &[u32], listed: &[Menu]) -> bool {
    listed
        .iter()
        .any(|m| m.kind == Kind::Menu && closed.contains(&m.window) && !is_open(m))
}

/// Whether the agent's input may go out: no menu was open at its last
/// call, or one of those is still open. Otherwise the menu it was meant
/// for closed in between, and the input would land under it.
pub fn input_may_go(seen: &[u32], listed: &[Menu]) -> bool {
    seen.is_empty() || open(listed).iter().any(|w| seen.contains(w))
}

/// The pop-up a click is aimed at: the window the agent's last screenshot
/// showed at the click's point, for native menus and app-drawn pop-ups.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aim {
    pub window: u32,
    /// As the screenshot showed it.
    pub alpha: f64,
    /// Where the screenshot or the click reply put it, in global points.
    pub bounds: Rect,
}

/// Whether two frames of a window are the same. A frame that went through
/// screenshot pixels is off by less than a point.
pub fn same_frame(a: &Rect, b: &Rect) -> bool {
    [a.x - b.x, a.y - b.y, a.width - b.width, a.height - b.height]
        .iter()
        .all(|d| d.abs() < 1.0)
}

/// A pop-up named in a click reply, in the screenshot pixels the agent received.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReportedPopup {
    pub window: u32,
    pub frame: Rect,
}

/// The screenshot and the click reply name different pop-ups at the point, or
/// put the same one at different places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConflictingPopups;

impl ReportedPopup {
    /// What a real click is aimed at, given what a screenshot showed at its
    /// point (`shown`). For a pop-up that no screenshot settled since the
    /// reply: one that shows it elsewhere can be a zoom of another part of the
    /// display, so the agent may only know the place in the reply.
    ///
    /// `area` is the display, in global points, and `scale` its screenshot
    /// pixels per point.
    pub fn real_click_aim(
        self,
        pixel: (f64, f64),
        shown: Option<Aim>,
        area: Rect,
        scale: f64,
    ) -> Result<Option<Aim>, ConflictingPopups> {
        let bounds = Rect::new(
            area.x + self.frame.x / scale,
            area.y + self.frame.y / scale,
            self.frame.width / scale,
            self.frame.height / scale,
        );
        match shown {
            Some(aim) if aim.window == self.window => same_frame(&aim.bounds, &bounds)
                .then_some(shown)
                .ok_or(ConflictingPopups),
            _ if !self.frame.contains(pixel) => Ok(shown),
            Some(_) => Err(ConflictingPopups),
            // Without a screenshot of this panel only visibility is known.
            None => Ok(Some(Aim {
                window: self.window,
                alpha: 0.0,
                bounds,
            })),
        }
    }
}

/// The front-most visible window at `at` among `listed`, front to back, and
/// the windows behind it.
fn front_at(listed: &[Listed], at: (f64, f64)) -> Option<(&Listed, &[Listed])> {
    let index = listed
        .iter()
        .position(|w| w.alpha > 0.0 && w.bounds.contains(at))?;
    Some((&listed[index], &listed[index + 1..]))
}

/// What a click at `at`, global points, is aimed at, when that is a menu
/// or pop-up: the front-most visible window at the point in what
/// the agent's last screenshot showed (`shown`, the windows a press can
/// reach, front to back). None for any other window there, and for a
/// pop-up behind one: a sheet or a document that covers a pop-up is what
/// the agent saw and clicks, whatever becomes of the pop-up under it.
pub fn aimed_popup(shown: &[Listed], at: (f64, f64)) -> Option<Aim> {
    let (front, under) = front_at(shown, at)?;
    let popup = Menu::of(front, under)?;
    Some(Aim {
        window: popup.window,
        alpha: popup.alpha,
        bounds: popup.bounds,
    })
}

/// Whether a click at `at` still reaches the pop-up it is aimed at, in
/// the windows a press can reach now (`now`, front to back): the front-most
/// visible window at the point is that pop-up, no fainter than it was
/// shown and with the same frame. Told by the window alone, not by its shape
/// again: a pop-up whose larger window moved or shrank is still the pop-up.
/// Otherwise it closed, is fading out, another window covers it, or it moved
/// or changed size, as a panel the app reuses for the next card: another
/// item is then at the point.
pub fn aim_holds(aim: &Aim, at: (f64, f64), now: &[Listed]) -> bool {
    front_at(now, at).is_some_and(|(front, _)| {
        front.window == aim.window
            && front.alpha >= aim.alpha * 0.99
            && same_frame(&front.bounds, &aim.bounds)
    })
}

/// Whether a click at `at`, global points, may go out: it is not aimed at a
/// pop-up the agent's last screenshot showed (`aimed_popup`) that is no
/// longer at the point (`aim_holds`), where it would land on the window
/// under it.
#[cfg(test)]
fn click_may_go(shown: &[Listed], at: (f64, f64), now: &[Listed]) -> bool {
    aimed_popup(shown, at).is_none_or(|aim| aim_holds(&aim, at, now))
}

/// A window and its frame, in global points.
pub type Framed = (u32, Rect);

/// Whether a press aimed at pop-up `aim` may go out, as it is about to:
/// one of the windows it hits (`hit`, the app's window and the one that
/// takes the press, which can be a view another process draws in it) is
/// that pop-up, with the frame the agent saw. Checked after every wait
/// before the press, so one that closed, moved or changed size meanwhile
/// gets nothing, and neither does the window under it.
pub fn press_reaches(aim: Framed, hit: Option<[Framed; 2]>) -> bool {
    hit.into_iter()
        .flatten()
        .any(|(window, frame)| window == aim.0 && same_frame(&frame, &aim.1))
}

/// Why a loan with the user's pointer pressed nothing: its click or drag
/// was aimed at a pop-up that is no longer at its point (`press_reaches`).
pub const AIM_GONE: &str = "the pop-up it was aimed at is no longer at its point";

/// A press may already have acted, even if a later press was blocked.
pub const AIM_GONE_AFTER_PRESS: &str = "the pop-up left the target point after a press was sent. Check whether the action already took effect before repeating it";

/// Whether text the agent typed went to an open menu rather than a field:
/// a menu was open before the keys and still is. Type-ahead in a menu
/// moves its highlight and chooses nothing.
pub fn typed_into_menu(seen: &[u32], after: &[u32]) -> bool {
    after.iter().any(|w| seen.contains(w))
}

#[cfg(test)]
mod frame_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(window: u32, alpha: f64) -> Menu {
        Menu {
            window,
            alpha,
            kind: Kind::Menu,
            bounds: Rect::new(2900.0, 300.0, 200.0, 300.0),
        }
    }

    /// A display whose screenshot pixels are its global points.
    const PLAIN: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);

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

    /// A chat app's profile card over its main window.
    fn card(id: u32) -> Listed {
        window(id, 7, 0, Rect::new(2300.0, 150.0, 240.0, 180.0))
    }

    #[test]
    fn keep_popup_frame_at_the_click_or_below_the_search_field() {
        let display = Rect::new(1280.0, -800.0, 1280.0, 800.0);
        let menu = Some(Rect::new(1710.0, -534.0, 180.0, 90.0));
        let results = Some(Rect::new(1300.0, -266.0, 300.0, 96.0));
        let dialog = Some("AXSystemDialog");
        assert!(keep_popup_frame(display, menu, None, Some(MENU_LAYER)));
        assert!(keep_popup_frame(display, results, dialog, Some(0)));
        assert!(!keep_popup_frame(display, results, None, Some(0)));
        // Not listed yet, so of no known level: Qt's completer says AXDialog.
        assert!(keep_popup_frame(display, results, Some("AXDialog"), None));
        assert!(!keep_popup_frame(
            display,
            results,
            Some("AXStandardWindow"),
            None
        ));
        let moved = display.offset(1280.0, 0.0);
        assert!(!keep_popup_frame(moved, results, dialog, Some(0)));
    }

    #[test]
    fn keep_popup_frame_requires_a_wholly_visible_panel() {
        let edge = Rect::new(DISPLAY.x, DISPLAY.y, 180.0, 90.0);
        let keep = |frame| keep_popup_frame(DISPLAY, frame, None, Some(MENU_LAYER));
        assert!(keep(Some(edge)));
        assert!(!keep(Some(edge.offset(-1.0, 0.0))));
        assert!(!keep(Some(Rect { width: 0.0, ..edge })));
        assert!(!keep(None));
    }

    #[test]
    fn a_window_at_the_menu_level_is_a_menu() {
        let select = window(3, 7, MENU_LAYER, Rect::new(2900.0, 300.0, 200.0, 300.0));
        assert_eq!(Menu::of(&select, &[]).map(|m| m.kind), Some(Kind::Menu));
        // A tooltip and the Dock are above the panels and no menu.
        let tip = window(4, 7, 200, Rect::new(2300.0, 150.0, 120.0, 40.0));
        assert_eq!(Menu::of(&tip, &[main()]), None);
    }

    #[test]
    fn a_window_over_a_larger_window_of_its_app_is_a_pop_up() {
        let got = Menu::of(&card(2), &[main()]).unwrap();
        assert_eq!(got.kind, Kind::Transient);
        assert_eq!(got.bounds, card(2).bounds);
        // A floating panel too.
        let floating = Listed {
            layer: 3,
            ..card(2)
        };
        assert_eq!(
            Menu::of(&floating, &[main()]).map(|m| m.kind),
            Some(Kind::Transient)
        );
    }

    #[test]
    fn other_windows_are_no_pop_up() {
        // Nothing of its app under it.
        assert_eq!(Menu::of(&card(2), &[]), None);
        assert_eq!(Menu::of(&main(), &[]), None);
        // Over another app's window.
        let theirs = Listed { pid: 9, ..main() };
        assert_eq!(Menu::of(&card(2), &[theirs]), None);
        // Beside its app's window, not over it.
        let beside = window(2, 7, 0, Rect::new(3000.0, 100.0, 240.0, 180.0));
        assert_eq!(Menu::of(&beside, &[main()]), None);
        // A second document window, about the size of the first.
        let second = window(8, 7, 0, Rect::new(2150.0, 120.0, 780.0, 590.0));
        assert_eq!(Menu::of(&second, &[main()]), None);
        // A badge.
        let badge = window(9, 7, 0, Rect::new(2300.0, 150.0, 24.0, 24.0));
        assert_eq!(Menu::of(&badge, &[main()]), None);
        // The window under it is in front of it in the list: a pop-up lies
        // over its window.
        assert_eq!(popups(&[main(), card(2)], DISPLAY), vec![]);
    }

    #[test]
    fn pop_ups_are_listed_for_the_display_they_touch() {
        let select = window(3, 7, MENU_LAYER, Rect::new(2900.0, 300.0, 200.0, 300.0));
        let got = popups(&[select, card(2), main()], DISPLAY);
        assert_eq!(
            got.iter().map(|m| (m.window, m.kind)).collect::<Vec<_>>(),
            vec![(3, Kind::Menu), (2, Kind::Transient)]
        );
        // On another display.
        let away = Rect::new(0.0, 0.0, 1512.0, 982.0);
        assert_eq!(popups(&[select, card(2), main()], away), vec![]);
        // Ordered in but invisible, as a panel an app keeps around.
        let clear = Listed {
            alpha: 0.0,
            ..card(2)
        };
        assert_eq!(popups(&[clear, main()], DISPLAY), vec![]);
    }

    #[test]
    fn a_pop_up_the_app_drew_is_no_open_menu() {
        // A key, or a click elsewhere, is not held up by one that left.
        let listed = popups(&[card(2), main()], DISPLAY);
        assert_eq!(open(&listed), Vec::<u32>::new());
        assert_eq!(after_input(&[], &listed, false), Some(vec![]));
        assert!(!closing(
            &[2],
            &[Menu {
                alpha: 0.5,
                ..listed[0]
            }]
        ));
    }

    #[test]
    fn a_context_menu_that_closed_after_the_screenshot_blocks_the_next_press() {
        let menu = window(5, 7, MENU_LAYER, Rect::new(2380.0, 180.0, 180.0, 90.0));
        let shown = [menu, main()];
        let at = (2400.0, 200.0);
        assert!(!click_may_go(&shown, at, &[main()]));
        assert!(!click_may_go(
            &shown,
            at,
            &[Listed { window: 6, ..menu }, main()]
        ));
        let aim = aimed_popup(&shown, at).unwrap();
        assert!(aim_holds(&aim, at, &shown));
    }

    #[test]
    fn reported_popup_can_close_before_the_follow_up_screenshot() {
        let popup = ReportedPopup {
            window: 2,
            frame: Rect::new(300.0, 150.0, 240.0, 180.0),
        };
        let at = (2400.0, 200.0);
        let shown = aimed_popup(&[main()], at);
        let aim = popup
            .real_click_aim((400.0, 200.0), shown, DISPLAY, 1.0)
            .unwrap()
            .expect("reported panel");
        assert!(!aim_holds(&aim, at, &[main()]));
        assert!(!aim_holds(&aim, at, &[card(3), main()]));
        let hidden = Listed {
            alpha: 0.0,
            ..card(2)
        };
        assert!(!aim_holds(&aim, at, &[hidden, main()]));
        assert!(aim_holds(&aim, at, &[card(2), main()]));
        assert_eq!(
            popup.real_click_aim((540.0, 200.0), shown, PLAIN, 1.0),
            Ok(None)
        );
    }

    #[test]
    fn reported_popup_cannot_receive_a_click_meant_for_the_popup_above_it() {
        let panel = card(2);
        let above = window(3, 7, 0, Rect::new(2380.0, 180.0, 120.0, 90.0));
        let popup = ReportedPopup {
            window: panel.window,
            frame: panel.bounds,
        };
        let at = (2400.0, 200.0);
        let shown = aimed_popup(&[above, panel, main()], at);
        assert_eq!(shown.map(|a| a.window), Some(above.window));
        let now = [panel, main()];
        assert!(!aim_holds(&shown.unwrap(), at, &now));
        assert_eq!(
            popup.real_click_aim(at, shown, PLAIN, 1.0),
            Err(ConflictingPopups)
        );
    }

    #[test]
    fn reported_popup_preserves_the_screenshot_fade_check() {
        let popup = ReportedPopup {
            window: 2,
            frame: card(2).bounds,
        };
        let at = (2400.0, 200.0);
        let shown = aimed_popup(&[card(2), main()], at);
        assert_eq!(popup.real_click_aim(at, shown, PLAIN, 1.0), Ok(shown));
        assert_eq!(
            popup.real_click_aim((100.0, 100.0), shown, PLAIN, 1.0),
            Ok(shown)
        );
    }

    #[test]
    fn a_click_aimed_at_a_pop_up_that_closed_is_refused() {
        let seen = [card(2), main()];
        let inside = (2400.0, 200.0);
        let beside = (2700.0, 500.0);
        assert_eq!(
            aimed_popup(&seen, inside),
            Some(Aim {
                window: 2,
                alpha: 1.0,
                bounds: card(2).bounds,
            })
        );
        // Still open: the click goes out.
        assert!(click_may_go(&seen, inside, &[card(2), main()]));
        // Closed since the screenshot: the click would land on the window
        // under it.
        assert!(!click_may_go(&seen, inside, &[main()]));
        // A click elsewhere in the window goes out either way.
        assert_eq!(aimed_popup(&seen, beside), None);
        assert!(click_may_go(&seen, beside, &[main()]));
        // Nothing was shown.
        assert!(click_may_go(&[], inside, &[]));
    }

    #[test]
    fn a_pop_up_that_moved_or_fades_is_gone_for_the_click() {
        let seen = [card(2), main()];
        let inside = (2400.0, 200.0);
        // The app reuses the panel for another card, elsewhere.
        let moved = window(2, 7, 0, Rect::new(2600.0, 400.0, 240.0, 180.0));
        assert!(!click_may_go(&seen, inside, &[moved, main()]));
        // Fading out.
        let fading = Listed {
            alpha: 0.4,
            ..card(2)
        };
        assert!(!click_may_go(&seen, inside, &[fading, main()]));
        // Translucent by design, shown and still so.
        let glass = Listed {
            alpha: 0.9,
            ..card(2)
        };
        assert!(click_may_go(&[glass, main()], inside, &[glass, main()]));
    }

    #[test]
    fn the_front_most_pop_up_at_the_point_is_the_one_aimed_at() {
        // A menu the card opened, over the card.
        let more = window(5, 7, 0, Rect::new(2380.0, 180.0, 180.0, 90.0));
        let seen = [more, card(2), main()];
        let on_menu = (2400.0, 200.0);
        assert_eq!(aimed_popup(&seen, on_menu).map(|a| a.window), Some(5));
        // The menu closed and the card stayed: a click on an item would
        // press the card.
        assert!(!click_may_go(&seen, on_menu, &[card(2), main()]));
        // A click on the card beside the menu goes out.
        assert!(click_may_go(&seen, (2320.0, 300.0), &[card(2), main()]));
    }

    #[test]
    fn a_window_over_the_pop_up_is_what_the_click_is_aimed_at() {
        // A second document of the app covers the card in the screenshot:
        // the agent saw the document there, not the card.
        let document = window(8, 7, 0, Rect::new(2150.0, 120.0, 780.0, 590.0));
        let seen = [document, card(2), main()];
        let inside = (2400.0, 200.0);
        assert_eq!(aimed_popup(&seen, inside), None);
        // The hidden card closes: the click on the document still goes out.
        assert!(click_may_go(&seen, inside, &[document, main()]));
        // Another app's window over it, the same.
        let theirs = window(9, 9, 0, Rect::new(2200.0, 100.0, 500.0, 400.0));
        let seen = [theirs, card(2), main()];
        assert_eq!(aimed_popup(&seen, inside), None);
        assert!(click_may_go(&seen, inside, &[theirs, main()]));
        // A window ordered in but invisible covers nothing.
        let clear = Listed {
            alpha: 0.0,
            ..document
        };
        assert_eq!(
            aimed_popup(&[clear, card(2), main()], inside).map(|a| a.window),
            Some(2)
        );
    }

    #[test]
    fn a_pop_up_still_there_holds_whatever_its_larger_window_does() {
        let seen = [card(2), main()];
        let inside = (2400.0, 200.0);
        // The app's main window moved away under the card, shrank, or went:
        // the card is still what is at the point.
        let moved = window(1, 7, 0, Rect::new(3000.0, 100.0, 800.0, 600.0));
        assert!(click_may_go(&seen, inside, &[card(2), moved]));
        let shrunk = window(1, 7, 0, Rect::new(2300.0, 150.0, 250.0, 190.0));
        assert!(click_may_go(&seen, inside, &[card(2), shrunk]));
        assert!(click_may_go(&seen, inside, &[card(2)]));
    }

    #[test]
    fn a_window_that_came_over_the_pop_up_takes_the_click_from_it() {
        let seen = [card(2), main()];
        let inside = (2400.0, 200.0);
        // A sheet opened over the card since the screenshot: the press
        // would go to the sheet.
        let sheet = window(6, 7, 0, Rect::new(2250.0, 120.0, 400.0, 300.0));
        assert!(!click_may_go(&seen, inside, &[sheet, card(2), main()]));
    }

    #[test]
    fn a_press_goes_out_only_onto_the_pop_up_it_is_aimed_at() {
        let popup = (2, card(2).bounds);
        let view = (30, popup.1.inset(12.0, 12.0));
        // The pop-up takes the press itself, or a view another process
        // draws in it does.
        for hit in [[popup, popup], [popup, view]] {
            assert!(press_reaches(popup, Some(hit)));
        }
        // Screenshot pixels put the frame less than a point off.
        assert!(press_reaches(
            (2, popup.1.offset(0.9, -0.9)),
            Some([popup; 2])
        ));
        // It moved or changed size.
        for frame in [popup.1.offset(0.0, -15.0), popup.1.inset(0.0, -10.0)] {
            assert!(!press_reaches(popup, Some([(2, frame), view])));
        }
        // It closed: the window under it is there, or nothing.
        assert!(!press_reaches(popup, Some([(1, main().bounds); 2])));
        assert!(!press_reaches(popup, None));
    }

    #[test]
    fn a_fading_menu_is_closing() {
        assert!(is_open(&menu(1, 1.0)));
        assert!(!is_open(&menu(1, 0.92)));
        assert_eq!(open(&[menu(1, 0.5), menu(2, 1.0)]), vec![2]);
    }

    #[test]
    fn a_chosen_item_flashing_gets_a_look_again() {
        // Right after Return chose an item, the menu is still opaque.
        assert_eq!(after_input(&[7], &[menu(7, 1.0)], false), None);
        // Then it fades: nothing is open, and the next input goes out.
        assert_eq!(after_input(&[7], &[menu(7, 0.6)], false), Some(vec![]));
        assert_eq!(after_input(&[7], &[], false), Some(vec![]));
    }

    #[test]
    fn a_menu_that_stays_open_is_remembered_after_the_wait() {
        // An arrow key moved the highlight; the menu stays.
        assert_eq!(after_input(&[7], &[menu(7, 1.0)], true), Some(vec![7]));
    }

    #[test]
    fn a_menu_the_input_opened_is_remembered_at_once() {
        // A click opened a select's menu: no menu was open before it.
        assert_eq!(after_input(&[], &[menu(9, 1.0)], false), Some(vec![9]));
        // A click on an item that opens a submenu, while the first fades.
        assert_eq!(
            after_input(&[7], &[menu(7, 0.4), menu(9, 1.0)], false),
            Some(vec![9])
        );
    }

    #[test]
    fn input_goes_out_only_while_the_menu_it_was_meant_for_is_open() {
        assert!(input_may_go(&[], &[]));
        assert!(input_may_go(&[7], &[menu(7, 1.0)]));
        // The user's click closed it: gone, or still fading.
        assert!(!input_may_go(&[7], &[]));
        assert!(!input_may_go(&[7], &[menu(7, 0.3)]));
        // Another menu opened in its place.
        assert!(!input_may_go(&[7], &[menu(8, 1.0)]));
    }

    #[test]
    fn a_menu_the_input_closed_is_the_one_open_before_and_not_after() {
        assert_eq!(closed_by(&[7], &[]), vec![7]);
        assert_eq!(closed_by(&[7], &[7]), Vec::<u32>::new());
        assert_eq!(closed_by(&[7], &[9]), vec![7]);
        assert_eq!(closed_by(&[], &[9]), Vec::<u32>::new());
    }

    #[test]
    fn the_next_input_waits_while_the_menu_it_closed_fades() {
        // Return chose an item; the menu is still fading out.
        assert!(closing(&[7], &[menu(7, 0.96)]));
        // Gone: the input goes out.
        assert!(!closing(&[7], &[]));
        // Opaque again, or never closed: nothing to wait for.
        assert!(!closing(&[7], &[menu(7, 1.0)]));
        // A menu the last input did not close, fading or not.
        assert!(!closing(&[7], &[menu(8, 0.5)]));
        assert!(!closing(&[], &[menu(8, 0.5)]));
    }

    #[test]
    fn typing_into_a_menu_that_stays_open_is_noted() {
        assert!(typed_into_menu(&[7], &[7]));
        assert!(!typed_into_menu(&[7], &[]));
        assert!(!typed_into_menu(&[], &[9]));
    }
}
