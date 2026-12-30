//! What a picture of a display does to the guards of the agent's next click.
//! A settings window lies over its app's larger window, so it has a pop-up's
//! shape itself, and its pop-up button's menu opens over the button.

use super::*;
use agent_screen_model::open_menu::MENU_LAYER;

const BUTTON: (f64, f64) = (824.0, 369.0);
const MAIN: Listed = Listed {
    window: 1,
    pid: 7,
    layer: 0,
    alpha: 1.0,
    bounds: Rect::new(0.0, 0.0, 1100.0, 760.0),
};
const SETTINGS: Listed = Listed {
    window: 2,
    bounds: Rect::new(300.0, 200.0, 640.0, 438.0),
    ..MAIN
};
const MENU: Listed = Listed {
    window: 3,
    layer: MENU_LAYER,
    bounds: Rect::new(798.0, 348.0, 157.0, 82.0),
    ..MAIN
};
const OPEN: [Listed; 3] = [MENU, SETTINGS, MAIN];
const CLOSED: [Listed; 2] = [SETTINGS, MAIN];

struct Stage {
    id: DisplayId,
    displays: Displays<()>,
}

impl Stage {
    /// A display whose last click reported the menu it opened.
    fn new(id: DisplayId) -> Self {
        let mut displays = Displays::default();
        displays.add(id, String::new(), (1152.0, 800.0), None, ());
        let mut stage = Self { id, displays };
        stage.open_menu();
        stage
    }

    fn open_menu(&mut self) {
        let click = json!({"popup": {
            "windowId": MENU.window,
            "frame": {"x": 798, "y": 348, "width": 157, "height": 82}
        }});
        let generation = self.displays.live_generation(self.id).unwrap();
        record_input_popup(
            &mut self.displays,
            self.id,
            generation,
            click.as_object().unwrap(),
        );
        MENUS.with(|m| m.borrow_mut().insert(self.id, vec![MENU.window]));
    }

    fn start(&self, retires: bool) -> ShotStart {
        ShotStart::new(&self.displays, self.id, retires).unwrap()
    }

    fn capture(&self, start: ShotStart, windows: &[Listed]) -> u64 {
        let menus = agent_screen_model::open_menu::popups(windows, MAIN.bounds);
        remember_shot(self.id, Some(start), Some((menus, windows.to_vec()))).unwrap()
    }

    /// A picture the agent asked for and got, as its next call says.
    fn look(&mut self, windows: &[Listed]) {
        let serial = self.capture(self.start(true), windows);
        assert!(self.saw(&[serial]));
    }

    fn saw(&mut self, serials: &[u64]) -> bool {
        confirm_shots(&mut self.displays, self.id, serials)
    }

    fn shown(&self) -> Vec<u32> {
        let aims = shown_aims(self.id, BUTTON);
        aims.into_iter().flatten().map(|aim| aim.window).collect()
    }

    /// Whether a real click on the button goes out over the windows `now`.
    fn clicks(&self, now: &[Listed]) -> bool {
        let reported = self.displays.get(self.id).unwrap().reported_popup;
        let mut aims = shown_aims(self.id, BUTTON);
        if aims.is_empty() {
            aims.push(None);
        }
        aims.into_iter().all(|shown| {
            let aim = match reported {
                Some(popup) => popup.real_click_aim(BUTTON, shown, MAIN.bounds, 1.0),
                None => Ok(shown),
            };
            aim.is_ok_and(|aim| {
                aim.is_none_or(|aim| agent_screen_model::open_menu::aim_holds(&aim, BUTTON, now))
            })
        })
    }
}

#[test]
fn one_picture_without_the_menu_lets_its_button_open_it_again() {
    for windows in [&CLOSED[..], &[SETTINGS], &[]] {
        let mut stage = Stage::new(45);
        assert!(!stage.clicks(windows));
        stage.look(windows);
        assert!(stage.clicks(windows));
        assert!(open_menus(45).is_empty());
    }
}

#[test]
fn a_picture_that_did_not_arrive_changes_no_guard() {
    let mut stage = Stage::new(46);
    stage.look(&OPEN);
    // Cancelled after the app got the request: the capture still ends.
    let lost = stage.capture(stage.start(true), &CLOSED);
    // The next call names the picture the agent has, or none.
    for saw in [&[][..], &[lost - 1]] {
        assert!(stage.saw(saw));
        assert!(!stage.clicks(&CLOSED));
        assert_eq!(open_menus(46), vec![MENU.window]);
        assert_eq!(stage.shown(), [MENU.window]);
    }
    stage.look(&CLOSED);
    assert!(stage.clicks(&CLOSED));
}

#[test]
fn a_picture_whose_window_list_failed_changes_no_guard() {
    let mut stage = Stage::new(47);
    stage.look(&OPEN);
    assert_eq!(remember_shot(47, Some(stage.start(true)), None), None);
    assert!(!stage.clicks(&CLOSED));
    assert_eq!(open_menus(47), vec![MENU.window]);
    // An empty list that was read is an answer: nothing is on the display.
    stage.look(&[]);
    assert!(stage.clicks(&CLOSED));
    assert!(open_menus(47).is_empty());
}

#[test]
fn a_client_that_does_not_confirm_keeps_the_reported_guard() {
    let stage = Stage::new(48);
    let serial = stage.capture(stage.start(true), &CLOSED);
    shot_sent(48, serial);
    assert_eq!(stage.shown(), [SETTINGS.window]);
    assert!(open_menus(48).is_empty());
    assert!(!stage.clicks(&CLOSED));
}

#[test]
fn the_picture_of_an_action_or_a_zoom_keeps_the_reported_guard() {
    let mut stage = Stage::new(49);
    let serial = stage.capture(stage.start(false), &CLOSED);
    stage.saw(&[serial]);
    assert!(!stage.clicks(&CLOSED));
}

#[test]
fn a_menu_the_picture_shows_keeps_its_guard() {
    let mut stage = Stage::new(50);
    let fading = Listed { alpha: 0.4, ..MENU };
    stage.look(&[fading, SETTINGS, MAIN]);
    assert!(!stage.clicks(&CLOSED));
    stage.look(&OPEN);
    assert!(stage.clicks(&OPEN));
    assert!(!stage.clicks(&CLOSED));
    let replaced = Listed { window: 4, ..MENU };
    assert!(!stage.clicks(&[replaced, SETTINGS, MAIN]));
    let moved = Listed {
        bounds: MENU.bounds.offset(0.0, 15.0),
        ..MENU
    };
    assert!(!stage.clicks(&[moved, SETTINGS, MAIN]));
}

#[test]
fn a_picture_begun_before_a_newer_click_keeps_what_that_click_opened() {
    let mut stage = Stage::new(51);
    let early = stage.start(true);
    // The app shows the same window at the same place again.
    stage.open_menu();
    let serial = stage.capture(early, &CLOSED);
    stage.saw(&[serial]);
    assert!(!stage.clicks(&CLOSED));
    assert_eq!(open_menus(51), vec![MENU.window]);
}

#[test]
fn a_picture_of_an_ended_display_says_nothing_about_the_next_one() {
    let mut stage = Stage::new(52);
    let serial = stage.capture(stage.start(true), &CLOSED);
    stage.displays.remove(52).unwrap();
    stage
        .displays
        .add(52, String::new(), (1152.0, 800.0), None, ());
    stage.open_menu();
    stage.saw(&[serial]);
    assert!(!stage.clicks(&CLOSED));
}

/// Without a report, only the picture guards the menu's place.
fn unreported(id: DisplayId) -> Stage {
    let mut stage = Stage::new(id);
    stage.displays.get_mut(id).unwrap().reported_popup = None;
    stage
}

#[test]
fn a_lost_picture_leaves_the_guard_of_the_one_beside_it() {
    let mut stage = unreported(53);
    let first = stage.capture(stage.start(true), &OPEN);
    stage.capture(stage.start(true), &OPEN);
    stage.saw(&[first]);
    assert_eq!(stage.shown(), [MENU.window]);
    assert!(stage.clicks(&OPEN));
    assert!(!stage.clicks(&CLOSED));
    stage.look(&CLOSED);
    assert!(stage.clicks(&CLOSED));
}

#[test]
fn a_click_can_be_aimed_at_any_picture_taken_at_once() {
    for named_together in [true, false] {
        for menu_first in [true, false] {
            let mut stage = Stage::new(54);
            let (old, new) = if menu_first {
                (&OPEN[..], &CLOSED[..])
            } else {
                (&CLOSED[..], &OPEN[..])
            };
            let old = stage.capture(stage.start(true), old);
            let new = stage.capture(stage.start(true), new);
            if !named_together {
                stage.saw(&[new]);
            }
            stage.saw(&[old, new]);
            // Naming them again changes nothing.
            stage.saw(&[new, old]);
            assert!(!stage.clicks(&CLOSED), "{named_together} {menu_first}");
            stage.displays.get_mut(54).unwrap().reported_popup = None;
            assert!(!stage.clicks(&CLOSED), "{named_together} {menu_first}");
            let menus = if menu_first {
                vec![]
            } else {
                vec![MENU.window]
            };
            assert_eq!(open_menus(54), menus);
            stage.look(&CLOSED);
            assert!(stage.clicks(&CLOSED));
        }
    }
}

#[test]
fn a_picture_dropped_before_it_was_named_leaves_the_aim_unknown() {
    let mut stage = unreported(55);
    let first = stage.capture(stage.start(true), &OPEN);
    let kept = stage.capture(stage.start(true), &OPEN);
    for _ in 1..UNSEEN_MAX {
        stage.capture(stage.start(true), &CLOSED);
    }
    assert!(!stage.saw(&[first]));
    assert!(!stage.saw(&[first, kept]));
    assert_eq!(stage.shown(), [MENU.window]);
    stage.look(&CLOSED);
    assert!(stage.clicks(&CLOSED));
}

#[test]
fn cancelled_pictures_never_make_a_seen_one_unknown() {
    let mut stage = unreported(56);
    let seen = stage.capture(stage.start(true), &OPEN);
    for _ in 0..3 * UNSEEN_MAX {
        // Each call names what its caller has.
        assert!(stage.saw(&[seen]));
        stage.capture(stage.start(true), &CLOSED);
    }
    assert!(stage.saw(&[seen]));
    assert!(!stage.clicks(&CLOSED));
}
