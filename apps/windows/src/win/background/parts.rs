//! What a press on each part of a window stands for.

use crate::win::ccd::ScreenRect;
use crate::win::windows::window_belongs_to_display;

/// The window edges a press on the title bar or border moves: left, top, right, bottom.
/// 1 follows the pointer and 0 stays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Edges(pub(super) [i32; 4]);

impl Edges {
    pub(super) const ALL: Self = Self([1; 4]);

    /// `from` after the pointer moved by `dx`, `dy`, kept inside `area` so a window never
    /// reaches a neighbouring display. `None` when it would still stick out in a new place, or
    /// leave less on `display` than its agent needs to reach it.
    pub(super) fn apply(
        self,
        from: ScreenRect,
        (dx, dy): (i32, i32),
        least: (i32, i32),
        area: ScreenRect,
        display: ScreenRect,
    ) -> Option<ScreenRect> {
        let [left, top, right, bottom] = self.0;
        let (x, width) = follow(
            (from.x, from.right()),
            ((left, right), dx),
            least.0,
            (area.x, area.right()),
        );
        let (y, height) = follow(
            (from.y, from.bottom()),
            ((top, bottom), dy),
            least.1,
            (area.y, area.bottom()),
        );
        let to = ScreenRect::new(x, y, width, height);
        may_land(from, to, area, display).then_some(to)
    }
}

/// Whether a drag may take a window from `from` to `to`: not further out of `area` than it
/// was, and within its agent's reach on `display`.
pub(super) fn may_land(
    from: ScreenRect,
    to: ScreenRect,
    area: ScreenRect,
    display: ScreenRect,
) -> bool {
    let contained = area.contains(to) || from.contains(to);
    contained && window_belongs_to_display(to, display)
}

/// One axis of a move, where both ends shift alike, or of a resize, where one does. A resize
/// ends at `least`, the size below which the app keeps its window larger than asked.
fn follow(
    from: (i32, i32),
    (edges, by): ((i32, i32), i32),
    least: i32,
    area: (i32, i32),
) -> (i32, u32) {
    let least = least.min(from.1 - from.0).max(32);
    let (mut start, mut end) = (from.0 + edges.0 * by, from.1 + edges.1 * by);
    if edges == (1, 1) {
        let shift = (area.1 - end).min(0).max(area.0 - start);
        start += shift;
        end += shift;
    } else if edges.0 == 1 {
        start = start.max(area.0).min(end - least);
    } else if edges.1 == 1 {
        end = end.min(area.1).max(start + least);
    }
    (start, (end - start).unsigned_abs())
}

/// What a `WM_NCHITTEST` answer means for a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Client,
    /// No part of the window, which may have moved meanwhile.
    Outside,
    /// The window lets the press through to the one behind it.
    Through,
    /// A title bar or a resizable border.
    Frame(Edges),
    Close,
    Minimize,
    Maximize,
    ScrollBar {
        vertical: bool,
    },
    /// Menu bars and system menus, which follow the real cursor once opened.
    Modal,
}

pub(super) fn part_of(hit: isize) -> Part {
    match hit {
        -1 => Part::Through,
        0 => Part::Outside,
        1 | 18 => Part::Client,
        2 => Part::Frame(Edges::ALL),
        3 | 5 | 21 => Part::Modal,
        6 => Part::ScrollBar { vertical: false },
        7 => Part::ScrollBar { vertical: true },
        8 => Part::Minimize,
        9 => Part::Maximize,
        10 => Part::Frame(Edges([1, 0, 0, 0])),
        11 => Part::Frame(Edges([0, 0, 1, 0])),
        12 => Part::Frame(Edges([0, 1, 0, 0])),
        13 => Part::Frame(Edges([1, 1, 0, 0])),
        14 => Part::Frame(Edges([0, 1, 1, 0])),
        15 => Part::Frame(Edges([0, 0, 0, 1])),
        16 => Part::Frame(Edges([1, 0, 0, 1])),
        4 | 17 => Part::Frame(Edges([0, 0, 1, 1])),
        20 => Part::Close,
        _ => Part::Client,
    }
}

/// A standard scroll bar, measured along its axis in pixels from its first arrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Track {
    pub(super) length: i32,
    pub(super) arrow: i32,
    pub(super) thumb_start: i32,
    pub(super) thumb_end: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grab {
    LineBack,
    LineForward,
    PageBack,
    PageForward,
    Thumb,
}

impl Track {
    pub(super) fn grab(self, at: i32) -> Grab {
        if at < self.arrow {
            Grab::LineBack
        } else if at >= self.length - self.arrow {
            Grab::LineForward
        } else if at < self.thumb_start {
            Grab::PageBack
        } else if at >= self.thumb_end {
            Grab::PageForward
        } else {
            Grab::Thumb
        }
    }

    /// Scroll position after the thumb moves `delta` pixels from `start`, where
    /// `min..=max` are the positions the bar reaches.
    pub(super) fn dragged(self, start: i32, delta: i32, min: i32, max: i32) -> i32 {
        let room = self.length - 2 * self.arrow - (self.thumb_end - self.thumb_start);
        if room <= 0 || max <= min {
            return start;
        }
        if delta == 0 {
            return start;
        }
        // The thumb stands on a whole pixel, so `start` and the pixels moved from it do not add
        // up to the ends.
        let place = i64::from(self.thumb_start - self.arrow) + i64::from(delta);
        let (place, room) = (place.clamp(0, i64::from(room)), i64::from(room));
        let range = i64::from(max) - i64::from(min);
        let to = i64::from(min) + (place * range + room / 2) / room;
        i32::try_from(to).unwrap_or(start)
    }
}

/// Message type of click `n` (from 0) at one place: the system sends every second press
/// as a double click to windows that ask for it.
pub(super) fn is_double(n: u8, wants_double: bool) -> bool {
    wants_double && n % 2 == 1
}

/// Ask `gate` while `ready` holds. The answer takes a moment, in which the app may move or
/// disable a control and the user may switch windows, so `ready` has to hold after it as well.
pub(super) fn while_ready<E>(
    ready: impl Fn() -> Result<(), E>,
    gate: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    ready()?;
    gate()?;
    ready()
}

/// Line ends as the Enter key types them.
pub(super) fn typed(text: &str) -> String {
    text.replace("\r\n", "\r").replace('\n', "\r")
}

/// Whether scroll positions survive the 16 bits a scroll message has for them.
pub(super) fn fits_a_message((min, max): (i32, i32)) -> bool {
    let within = |low: i32, high: i32| low <= min && max <= high;
    within(0, i32::from(u16::MAX)) || within(i32::from(i16::MIN), i32::from(i16::MAX))
}

pub(super) const MOUSE_BUTTONS: [usize; 5] = [0x01, 0x02, 0x04, 0x05, 0x06];
/// Left Alt and the Windows keys. The right Alt key types characters on many layouts, so it
/// counts only with Tab, and where the user picks a window.
const SWITCH_KEYS: [usize; 3] = [0xA4, 0x5B, 0x5C];
const RIGHT_ALT: usize = 0xA5;
const TAB: usize = 0x09;
pub(super) const ENTER: usize = 0x0D;

/// Whether the user may have gone to another window between two readings of every key, as
/// `GetAsyncKeyState` gives them, from key 0. Clicks, Enter, Alt, the Windows keys and
/// shortcuts with them do that. Typing does not. `clicks` says whether clicks and Enter count,
/// which may open a link in another app, and `picks` whether the user picks a window where they
/// are, as in Start or the switcher, with those or by letting go of Alt.
pub(super) fn may_have_switched(before: &[i16], now: &[i16], clicks: bool, picks: bool) -> bool {
    let key = |keys: &[i16], vk: usize| keys.get(vk).copied().unwrap_or(0);
    let pressed = |vk| key(before, vk) >= 0 && key(now, vk) != 0;
    let held = SWITCH_KEYS.iter().any(|vk| key(now, *vk) < 0);
    let released = |vk: &usize| key(before, *vk) < 0 && key(now, *vk) >= 0;
    // A click acts once the button is up.
    let clicked = MOUSE_BUTTONS.iter().any(|vk| pressed(*vk) || released(vk));
    let any = (clicks || picks) && (clicked || pressed(ENTER))
        || SWITCH_KEYS.iter().copied().any(pressed);
    let next = key(now, RIGHT_ALT) < 0 && pressed(TAB);
    let let_go = released(&RIGHT_ALT) || SWITCH_KEYS.iter().any(released);
    any || next || held && (0..now.len()).any(pressed) || picks && let_go
}

/// `before` as if the keys that are up `now` had been up already.
pub(super) fn without_released(before: &[i16], now: &[i16]) -> Vec<i16> {
    let is_up = |vk: usize| now.get(vk).is_none_or(|key| *key >= 0);
    let keys = before.iter().enumerate();
    keys.map(|(vk, key)| if is_up(vk) { 0 } else { *key })
        .collect()
}

/// The threads that `groups` join to `thread`, directly or through others.
pub(super) fn joined(groups: &[Vec<u32>], thread: u32) -> Vec<u32> {
    let mut found = vec![thread];
    let mut next = 0;
    while let Some(&thread) = found.get(next) {
        next += 1;
        let of_thread = groups.iter().filter(|group| group.contains(&thread));
        for &other in of_thread.flatten() {
            if !found.contains(&other) {
                found.push(other);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letting_go_begins_no_switch_and_a_new_press_does() {
        const DOWN: i16 = i16::MIN;
        let (left, alt) = (0x01, 0xA4);
        for key in [left, alt] {
            let [up, mut down, mut tapped] = [(); 3].map(|()| vec![0; 256]);
            (down[key], tapped[key]) = (DOWN, 1);
            for (before, now, begins) in [
                (&down, &up, false),
                (&down, &down, false),
                (&up, &down, true),
                (&down, &tapped, true),
            ] {
                let masked = without_released(before, now);
                assert_eq!(may_have_switched(&masked, now, true, true), begins, "{key}");
            }
        }
    }

    #[test]
    fn threads_join_through_the_windows_of_others() {
        let groups = [vec![1, 2], vec![4, 5], vec![2, 3]];
        assert_eq!(joined(&groups, 3), [3, 2, 1]);
        assert_eq!(joined(&groups, 5), [5, 4]);
        assert_eq!(joined(&groups, 6), [6]);
    }
    use std::cell::Cell;

    const WINDOW: ScreenRect = ScreenRect {
        x: 100,
        y: 50,
        width: 400,
        height: 300,
    };

    const AREA: ScreenRect = ScreenRect {
        x: 0,
        y: 0,
        width: 1000,
        height: 800,
    };

    fn dragged(hit: isize, dx: i32, dy: i32) -> ScreenRect {
        let Part::Frame(edges) = part_of(hit) else {
            panic!("{hit} moves or resizes");
        };
        edges
            .apply(WINDOW, (dx, dy), (0, 0), AREA, AREA)
            .expect("fits")
    }

    #[test]
    fn a_title_bar_drag_moves_the_window_and_a_border_drag_resizes_it() {
        assert_eq!(dragged(2, -30, 20), ScreenRect::new(70, 70, 400, 300));
        assert_eq!(dragged(17, 40, -10), ScreenRect::new(100, 50, 440, 290));
        assert_eq!(dragged(10, 25, 99), ScreenRect::new(125, 50, 375, 300));
    }

    #[test]
    fn a_drag_keeps_the_window_on_its_display_and_right_side_out() {
        for hit in [2, 10, 11, 12, 13, 14, 15, 16, 17] {
            for dx in [-5000, 0, 5000] {
                for dy in [-5000, 0, 5000] {
                    let to = dragged(hit, dx, dy);
                    assert!(
                        to.x >= 0 && to.y >= 0 && to.right() <= 1000 && to.bottom() <= 800,
                        "{hit} {dx},{dy}: {to:?}"
                    );
                    assert!(to.width >= 32 && to.height >= 32, "{hit} {dx},{dy}: {to:?}");
                }
            }
        }
    }

    #[test]
    fn a_border_stops_where_the_app_keeps_its_window_from_getting_smaller() {
        let resized = |edges, by| Edges(edges).apply(WINDOW, by, (300, 200), AREA, AREA);
        let left = ScreenRect::new(200, 150, 300, 200);
        assert_eq!(resized([1, 1, 0, 0], (5000, 5000)), Some(left));
        let right = ScreenRect::new(100, 50, 300, 200);
        assert_eq!(resized([0, 0, 1, 1], (-5000, -5000)), Some(right));
        // A window that is smaller already does not grow.
        let narrow = ScreenRect::new(100, 50, 200, 100);
        let same = Edges([1, 0, 0, 0]).apply(narrow, (50, 0), (300, 200), AREA, AREA);
        assert_eq!(same, Some(narrow));
    }

    #[test]
    fn a_window_as_wide_as_the_display_moves_with_its_unseen_borders_outside() {
        let shown = ScreenRect::new(0, 0, 1000, 300);
        let frame = ScreenRect::new(-7, 0, 1014, 307);
        let room = AREA.grown_by_border(frame, shown);
        assert_eq!(room, ScreenRect::new(-7, 0, 1014, 807));
        assert_eq!(
            Edges::ALL.apply(frame, (30, 40), (0, 0), room, AREA),
            Some(ScreenRect::new(-7, 40, 1014, 307))
        );
        // A corner that is mostly unseen border would be out of the agent's reach.
        let room = AREA.grown_by_border(ScreenRect::new(-14, 0, 1028, 314), shown);
        let small = ScreenRect::new(-14, 774, 400, 40);
        let right = Edges([0, 0, 1, 0]);
        assert_eq!(right.apply(small, (-5000, 0), (0, 0), room, AREA), None);
    }

    #[test]
    fn a_window_that_does_not_fit_never_reaches_further_out() {
        let display = ScreenRect::new(-1000, 0, 1000, 800);
        let wide = ScreenRect::new(-1200, 0, 1200, 300);
        for by in [(10, 0), (-10, 0), (0, 10)] {
            assert_eq!(
                Edges::ALL.apply(wide, by, (0, 0), display, display),
                None,
                "{by:?}"
            );
        }
        let bottom = Edges([0, 0, 0, 1]);
        assert_eq!(bottom.apply(wide, (0, 10), (0, 0), display, display), None);
        assert_eq!(
            bottom.apply(wide, (0, -10), (0, 0), display, display),
            Some(ScreenRect::new(-1200, 0, 1200, 290))
        );
        assert_eq!(
            Edges([1, 0, 0, 0]).apply(wide, (300, 0), (0, 0), display, display),
            Some(ScreenRect::new(-900, 0, 900, 300))
        );
        let mostly = ScreenRect::new(-1200, 0, 1000, 300);
        let right = Edges([0, 0, 1, 0]);
        assert!(
            right
                .apply(mostly, (-100, 0), (0, 0), display, display)
                .is_some()
        );
        assert_eq!(
            right.apply(mostly, (-700, 0), (0, 0), display, display),
            None
        );
    }

    #[test]
    fn window_buttons_and_menus_are_told_apart_from_content() {
        assert_eq!(part_of(1), Part::Client);
        assert_eq!(part_of(-1), Part::Through);
        assert_eq!(part_of(0), Part::Outside);
        assert_eq!(part_of(8), Part::Minimize);
        assert_eq!(part_of(9), Part::Maximize);
        assert_eq!(part_of(20), Part::Close);
        assert_eq!(part_of(5), Part::Modal);
    }

    #[test]
    fn a_scroll_bar_press_pages_steps_or_drags() {
        let track = Track {
            length: 200,
            arrow: 20,
            thumb_start: 60,
            thumb_end: 100,
        };
        assert_eq!(track.grab(5), Grab::LineBack);
        assert_eq!(track.grab(30), Grab::PageBack);
        assert_eq!(track.grab(70), Grab::Thumb);
        assert_eq!(track.grab(150), Grab::PageForward);
        assert_eq!(track.grab(190), Grab::LineForward);
        // 120 px of room covers the whole range of 0..=60.
        assert_eq!(track.dragged(20, 10, 0, 60), 25);
        assert_eq!(track.dragged(20, 500, 0, 60), 60);
        assert_eq!(track.dragged(20, -500, 0, 60), 0);
        assert_eq!(track.dragged(7, 50, 0, 0), 7);
    }

    #[test]
    fn a_thumb_dragged_all_the_way_reaches_the_end() {
        // Position 33 of 0..=100 puts the thumb at pixel 39.6 of 120, which Windows rounds.
        for thumb in [39, 40] {
            let track = Track {
                length: 200,
                arrow: 20,
                thumb_start: 20 + thumb,
                thumb_end: 60 + thumb,
            };
            let to = |delta| track.dragged(33, delta, 0, 100);
            assert_eq!((to(-thumb), to(120 - thumb)), (0, 100));
            assert_eq!((to(1 - thumb), to(119 - thumb)), (1, 99));
            assert_eq!(to(0), 33);
            assert!(to(-1) <= 33 && to(1) >= 33);
            // Positions below 0, and far more of them than pixels.
            let far = |delta| track.dragged(-5_000, delta, -30_000, 30_000);
            assert_eq!((far(-thumb), far(120 - thumb)), (-30_000, 30_000));
        }
    }

    #[test]
    fn every_second_press_is_a_double_click_where_the_window_asks_for_one() {
        let kinds: Vec<bool> = (0..4).map(|n| is_double(n, true)).collect();
        assert_eq!(kinds, [false, true, false, true]);
        assert!(!is_double(1, false));
    }

    #[test]
    fn a_control_has_to_be_ready_before_and_after_the_gate() {
        // How often it was ready, and whether the gate was asked.
        let ask = |ready_for: usize, allowed: bool| {
            let (looks, asked) = (Cell::new(0), Cell::new(false));
            let ready = || {
                looks.set(looks.get() + 1);
                (looks.get() <= ready_for).then_some(()).ok_or("not ready")
            };
            let gate = || {
                asked.set(true);
                allowed.then_some(()).ok_or("refused")
            };
            (while_ready(ready, gate), asked.get())
        };
        assert_eq!(ask(2, true), (Ok(()), true));
        assert_eq!(ask(1, true), (Err("not ready"), true));
        assert_eq!(ask(0, true), (Err("not ready"), false));
        assert_eq!(ask(2, false), (Err("refused"), true));
    }

    #[test]
    fn typed_line_ends_are_enter_presses() {
        assert_eq!(typed("a\r\nb\nc"), "a\rb\rc");
    }

    #[test]
    fn long_documents_do_not_scroll_to_a_cut_off_position() {
        assert!(fits_a_message((0, 65_535)));
        assert!(fits_a_message((-100, 32_767)));
        assert!(!fits_a_message((0, 70_000)));
        assert!(!fits_a_message((-1, 40_000)));
    }

    #[test]
    fn only_clicks_and_switching_keys_count_as_the_user_switching() {
        const UP: i16 = 0;
        const DOWN: i16 = i16::MIN;
        const TAPPED: i16 = 1;
        let keys = |set: &[(usize, i16)]| {
            let mut keys = vec![UP; 256];
            for (vk, state) in set {
                keys[*vk] = *state;
            }
            keys
        };
        let (letter, shift, tab) = (0x41, 0x10, 0x09);
        let (click, alt, alt_gr) = (0x01, 0xA4, 0xA5);
        for (before, now, switched) in [
            (keys(&[]), keys(&[]), false),
            (keys(&[]), keys(&[(letter, TAPPED), (shift, DOWN)]), false),
            (keys(&[]), keys(&[(alt_gr, DOWN), (letter, DOWN)]), false),
            (keys(&[]), keys(&[(click, TAPPED)]), true),
            (
                keys(&[(click, DOWN)]),
                keys(&[(click, i16::MIN | 1)]),
                false,
            ),
            (keys(&[(click, DOWN)]), keys(&[]), true),
            (keys(&[(click, TAPPED)]), keys(&[(click, DOWN)]), true),
            (keys(&[]), keys(&[(alt, DOWN)]), true),
            (keys(&[(alt, DOWN)]), keys(&[(alt, DOWN)]), false),
            (keys(&[(alt, DOWN)]), keys(&[]), false),
            (
                keys(&[(alt, DOWN)]),
                keys(&[(alt, DOWN), (tab, TAPPED)]),
                true,
            ),
            (
                keys(&[(alt_gr, DOWN)]),
                keys(&[(alt_gr, DOWN), (tab, TAPPED)]),
                true,
            ),
        ] {
            assert_eq!(may_have_switched(&before, &now, true, false), switched);
        }
        let click = keys(&[(click, TAPPED)]);
        assert!(!may_have_switched(&keys(&[]), &click, false, false));
        assert!(may_have_switched(&keys(&[]), &click, false, true));
        let enter = keys(&[(ENTER, DOWN)]);
        assert!(may_have_switched(&keys(&[]), &enter, false, true));
        assert!(may_have_switched(&keys(&[]), &enter, true, false));
        assert!(!may_have_switched(&keys(&[]), &enter, false, false));
        // The switcher switches once Alt is up. A shortcut has switched before.
        assert!(may_have_switched(
            &keys(&[(alt, DOWN)]),
            &keys(&[]),
            false,
            true
        ));
        let typed = keys(&[(letter, TAPPED)]);
        assert!(!may_have_switched(&keys(&[]), &typed, false, true));
    }
}
