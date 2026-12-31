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
/// Without the settings window, no pop-up is left under the menu.
const PLAIN_OPEN: [Listed; 2] = [MENU, MAIN];
const PLAIN: [Listed; 1] = [MAIN];

/// One agent's display, and the pictures its next call is made with, as the
/// client's connection names them.
struct Stage {
    id: DisplayId,
    displays: Displays<()>,
    has: Vec<u64>,
}

impl Stage {
    /// A display whose last click reported the menu it opened.
    fn new(id: DisplayId) -> Self {
        let mut displays = Displays::default();
        displays.add(id, String::new(), (1152.0, 800.0), None, ());
        let mut stage = Self {
            id,
            displays,
            has: vec![],
        };
        stage.open_menu();
        stage
    }

    /// Without a report, only the pictures guard the menu's place.
    fn unreported(id: DisplayId) -> Self {
        let mut stage = Self::new(id);
        stage.input(&json!({}));
        stage
    }

    fn input(&mut self, reply: &Value) {
        let generation = self.displays.live_generation(self.id).unwrap();
        let reply = reply.as_object().unwrap();
        record_input_popup(&mut self.displays, self.id, generation, reply);
        self.has.clear();
    }

    fn open_menu(&mut self) {
        self.input(&json!({"popup": {
            "windowId": MENU.window,
            "frame": {"x": 798, "y": 348, "width": 157, "height": 82}
        }}));
        remember_menus(self.id, vec![MENU.window]);
    }

    /// A picture of the whole display, `asked` for or with an action's reply.
    fn start(&self, asked: bool) -> ShotStart {
        ShotStart::new(&self.displays, self.id, true, true, !asked).unwrap()
    }

    fn zoom(&self, named: bool, windows: &[Listed]) -> u64 {
        let start = ShotStart::new(&self.displays, self.id, named, false, false);
        self.capture(start.unwrap(), windows)
    }

    fn capture(&self, start: ShotStart, windows: &[Listed]) -> u64 {
        let menus = agent_screen_model::open_menu::popups(windows, MAIN.bounds);
        remember_shot(self.id, Some(start), Some(menus), Some(windows.to_vec()))
    }

    /// A picture the agent asked for and got.
    fn look(&mut self, windows: &[Listed]) -> u64 {
        let shot = self.capture(self.start(true), windows);
        self.has = vec![shot];
        shot
    }

    fn menus(&self) -> Vec<u32> {
        open_menus(self.id, Some(&self.has))
    }

    /// Whether the agent's next real click on the button goes out over the
    /// windows `now`.
    fn clicks(&self, now: &[Listed]) -> bool {
        self.clicks_with(Some(&self.has), now)
    }

    /// The same for a call made with pictures `saw`.
    fn clicks_with(&self, saw: Option<&[u64]>, now: &[Listed]) -> bool {
        guards(&self.displays, self.id, saw, BUTTON).is_some_and(|guards| {
            guards.aims.into_iter().all(|shown| {
                let aim = match guards.reported {
                    Some(popup) => popup.real_click_aim(BUTTON, shown, MAIN.bounds, 1.0),
                    None => Ok(shown),
                };
                aim.is_ok_and(|aim| {
                    aim.is_none_or(|aim| {
                        agent_screen_model::open_menu::aim_holds(&aim, BUTTON, now)
                    })
                })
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
        assert!(stage.menus().is_empty());
        // The menu it opens again is guarded again.
        stage.open_menu();
        assert!(!stage.clicks(windows));
        assert_eq!(stage.menus(), [MENU.window]);
    }
}

#[test]
fn a_picture_that_did_not_arrive_changes_no_guard() {
    for seen in [None, Some(&OPEN[..])] {
        let mut stage = Stage::new(46);
        if let Some(windows) = seen {
            stage.look(windows);
        }
        for _ in 0..3 {
            stage.capture(stage.start(true), &CLOSED);
        }
        assert!(!stage.clicks(&CLOSED));
        assert!(stage.clicks(&OPEN));
        assert_eq!(stage.menus(), [MENU.window]);
        stage.look(&CLOSED);
        assert!(stage.clicks(&CLOSED));
    }
}

/// Such as a `wait` before a click: the menu closes meanwhile, and another
/// call takes and uses a picture without it.
#[test]
fn a_call_in_flight_is_held_to_the_picture_it_was_made_with() {
    for mut stage in [Stage::new(57), Stage::unreported(57)] {
        let old = [stage.look(&OPEN)];
        stage.look(&CLOSED);
        assert!(stage.clicks(&CLOSED));
        assert!(!stage.clicks_with(Some(&old), &CLOSED));
        // Nor does what another call's click did let it through.
        stage.input(&json!({}));
        assert!(!stage.clicks_with(Some(&old), &CLOSED));
        // Refusing it once does not let it through the next time.
        assert!(!stage.clicks_with(Some(&old), &CLOSED));
    }
}

#[test]
fn a_call_made_before_any_picture_keeps_the_reported_guard() {
    let mut stage = Stage::new(58);
    stage.look(&CLOSED);
    assert!(stage.clicks(&CLOSED));
    assert!(!stage.clicks_with(Some(&[]), &CLOSED));
}

/// The client has the picture, so what it shows is unknown, not empty.
#[test]
fn a_picture_whose_window_list_failed_lets_no_input_through() {
    let menus = || Some(agent_screen_model::open_menu::popups(&OPEN, MAIN.bounds));
    let windows = || Some(OPEN.to_vec());
    // With and without a report, as the first picture and after one of the menu.
    for (reported, looked) in [(false, false), (false, true), (true, false), (true, true)] {
        for (menus, windows) in [(menus(), None), (None, windows()), (None, None)] {
            for named in [true, false] {
                let mut stage = Stage::new(47);
                if !reported {
                    stage.input(&json!({}));
                    remember_menus(47, vec![]);
                }
                let old = if looked {
                    vec![stage.look(&OPEN)]
                } else {
                    vec![]
                };
                let start = ShotStart::new(&stage.displays, 47, named, true, false);
                let shot = [remember_shot(47, start, menus.clone(), windows.clone())];
                let saw = named.then_some(&shot[..]);
                for now in [&OPEN[..], &CLOSED] {
                    assert!(!stage.clicks_with(saw, now));
                }
                // It ends no guard: a cancel gives the pictures before it back.
                stage.has = old;
                assert_eq!(stage.clicks(&CLOSED), !reported && !looked);
                assert!(stage.clicks(&OPEN));
                // One picture that says what is open is enough. An empty list
                // that was read does: nothing is.
                let zoom = stage.zoom(named, &[]);
                let saw = [shot[0], zoom];
                assert!(!stage.clicks_with(named.then_some(&saw[..]), &CLOSED));
                stage.look(&[]);
                assert!(stage.clicks(&CLOSED));
                assert!(stage.menus().is_empty());
            }
        }
    }
}

/// One it took before the display's id was given to a new one.
#[test]
fn a_client_that_names_no_picture_starts_afresh_on_a_new_display() {
    let mut stage = Stage::new(60);
    let start = ShotStart::new(&stage.displays, 60, false, true, false);
    remember_shot(60, start, None, None);
    assert!(!stage.clicks_with(None, &CLOSED));
    stage.displays.remove(60).unwrap();
    stage
        .displays
        .add(60, String::new(), (1152.0, 800.0), None, ());
    assert!(stage.clicks_with(None, &CLOSED));
}

#[test]
fn a_client_that_names_no_picture_keeps_the_reported_guard() {
    let mut stage = Stage::new(48);
    let look = |stage: &Stage, windows: &[Listed]| {
        let start = ShotStart::new(&stage.displays, 48, false, true, false).unwrap();
        stage.capture(start, windows);
    };
    look(&stage, &CLOSED);
    assert!(!stage.clicks_with(None, &CLOSED));
    assert!(open_menus(48, None).is_empty());
    // Its last picture alone guards once an input reported nothing.
    stage.input(&json!({}));
    assert!(stage.clicks_with(None, &CLOSED));
    look(&stage, &OPEN);
    assert!(!stage.clicks_with(None, &CLOSED));
    assert!(stage.clicks_with(None, &OPEN));
}

#[test]
fn the_picture_of_an_action_or_a_zoom_keeps_the_reported_guard() {
    let mut stage = Stage::new(49);
    let full = stage.look(&CLOSED);
    stage.has = vec![stage.capture(stage.start(false), &CLOSED)];
    assert!(!stage.clicks(&CLOSED));
    let zoom = stage.zoom(true, &CLOSED);
    stage.has = vec![zoom];
    assert!(!stage.clicks(&CLOSED));
    // A full one beside the zoom still says that the menu is gone.
    stage.has = vec![full, zoom];
    assert!(stage.clicks(&CLOSED));
}

/// The menu moves by a few points, so the button's place is in it before and
/// after. Only a whole picture the agent asked for says so.
#[test]
fn a_reported_menu_that_moved_is_refused_until_a_whole_picture_shows_where() {
    let moved = Listed {
        bounds: MENU.bounds.offset(0.0, 15.0),
        ..MENU
    };
    for (open, now, closed) in [
        (&OPEN[..], &[moved, SETTINGS, MAIN][..], &CLOSED[..]),
        (&PLAIN_OPEN, &[moved, MAIN], &PLAIN),
    ] {
        let mut stage = Stage::new(66);
        let early = stage.start(true);
        stage.open_menu();
        let early = stage.capture(early, now);
        let action = stage.capture(stage.start(false), now);
        for shot in [stage.zoom(true, now), action, early] {
            stage.has = vec![shot];
            assert!(!stage.clicks(now));
            assert!(!stage.clicks(closed));
        }
        // Unmoved, neither is in the way.
        let action = stage.capture(stage.start(false), open);
        stage.has = vec![action, stage.zoom(true, open)];
        assert!(stage.clicks(open));
        assert!(!stage.clicks(now));
        // A zoom beside a whole picture that has the menu elsewhere, or not.
        for before in [open, closed] {
            let whole = stage.look(before);
            stage.has = vec![whole, stage.zoom(true, now)];
            assert!(!stage.clicks(now));
        }
        let whole = stage.look(now);
        for has in [vec![whole], vec![whole, stage.zoom(true, now)]] {
            stage.has = has;
            assert!(stage.clicks(now));
            assert!(!stage.clicks(open));
            assert!(!stage.clicks(closed));
        }
        // One that shows the menu away from the button frees the button.
        let away = Listed {
            bounds: MENU.bounds.offset(0.0, 200.0),
            ..MENU
        };
        let away = [&[away], closed].concat();
        stage.look(&away);
        assert!(stage.clicks(&away));
    }
}

#[test]
fn a_client_that_names_no_picture_goes_on_with_a_menu_that_moved() {
    let moved = Listed {
        bounds: MENU.bounds.offset(0.0, 15.0),
        ..MENU
    };
    let now = [moved, SETTINGS, MAIN];
    let stage = Stage::new(67);
    stage.zoom(false, &now);
    assert!(!stage.clicks_with(None, &now));
    let start = ShotStart::new(&stage.displays, 67, false, true, false).unwrap();
    stage.capture(start, &now);
    for _ in 0..2 {
        assert!(stage.clicks_with(None, &now));
        assert!(!stage.clicks_with(None, &OPEN));
        stage.zoom(false, &now);
    }
}

/// Without a report. The zoom can be of another part of the display, and the
/// agent did not see that the menu closed.
#[test]
fn a_zoom_keeps_the_menu_of_the_whole_picture_before_it() {
    for named in [true, false] {
        let mut stage = Stage::unreported(61);
        let start = ShotStart::new(&stage.displays, 61, named, true, false).unwrap();
        stage.has = vec![stage.capture(start, &PLAIN_OPEN)];
        for _ in 1..SHOTS_MAX {
            let zoom = stage.zoom(named, &PLAIN);
            stage.has.push(zoom);
            let saw = named.then_some(&stage.has[..]);
            assert!(!stage.clicks_with(saw, &PLAIN));
            assert!(stage.clicks_with(saw, &PLAIN_OPEN));
            assert_eq!(open_menus(61, saw), [MENU.window]);
        }
        // More zooms than are kept leave the first picture unknown.
        for _ in 0..3 {
            let zoom = stage.zoom(named, &PLAIN);
            stage.has.push(zoom);
            assert!(!stage.clicks_with(named.then_some(&stage.has[..]), &PLAIN_OPEN));
        }
        let start = ShotStart::new(&stage.displays, 61, named, true, false).unwrap();
        stage.has = vec![stage.capture(start, &PLAIN)];
        let saw = named.then_some(&stage.has[..]);
        assert!(stage.clicks_with(saw, &PLAIN));
        assert!(open_menus(61, saw).is_empty());
    }
}

/// A zoom with no window list pushes no picture out, so only its number tells.
#[test]
fn a_client_that_names_no_picture_is_refused_after_one_more_than_are_kept() {
    for listed in [[false, true], [true, false], [false, false], [true, true]] {
        let stage = Stage::unreported(65);
        let take = |stage: &Stage, whole, windows: &[Listed], [menus, list]: [bool; 2]| {
            let start = ShotStart::new(&stage.displays, 65, false, whole, false);
            let popups = agent_screen_model::open_menu::popups(windows, MAIN.bounds);
            let list = list.then(|| windows.to_vec());
            remember_shot(65, start, menus.then_some(popups), list);
        };
        take(&stage, true, &PLAIN, [true; 2]);
        for _ in 1..SHOTS_MAX {
            take(&stage, false, &PLAIN, [true; 2]);
        }
        assert!(stage.clicks_with(None, &PLAIN));
        take(&stage, false, &PLAIN_OPEN, listed);
        for _ in 0..=SHOTS_MAX {
            assert!(!stage.clicks_with(None, &PLAIN));
            take(&stage, false, &PLAIN, [true; 2]);
        }
        SHOTS.with(|m| {
            let shots = &m.borrow()[&65];
            assert_eq!(shots.list.len(), SHOTS_MAX);
            assert!(shots.unnamed.1.len() <= SHOTS_MAX + 1);
        });
        take(&stage, true, &PLAIN, [true; 2]);
        assert!(stage.clicks_with(None, &PLAIN));
    }
}

#[test]
fn a_menu_only_a_zoom_shows_is_guarded() {
    for named in [true, false] {
        let mut stage = Stage::unreported(62);
        let start = ShotStart::new(&stage.displays, 62, named, true, false).unwrap();
        stage.has = vec![stage.capture(start, &PLAIN)];
        let zoom = stage.zoom(named, &PLAIN_OPEN);
        stage.has.push(zoom);
        let saw = named.then_some(&stage.has[..]);
        assert!(stage.clicks_with(saw, &PLAIN_OPEN));
        assert!(!stage.clicks_with(saw, &PLAIN));
        assert_eq!(open_menus(62, saw), [MENU.window]);
        stage.input(&json!({}));
        assert!(stage.clicks_with(named.then_some(&[]), &PLAIN));
    }
}

/// For a key, the last call can know of a menu that no picture shows.
#[test]
fn only_a_whole_picture_ends_the_key_check_of_an_opened_menu() {
    let mut stage = Stage::new(64);
    stage.has = vec![stage.zoom(true, &PLAIN)];
    assert_eq!(stage.menus(), [MENU.window]);
    stage.look(&PLAIN);
    assert!(stage.menus().is_empty());
}

/// Two pictures with different pop-ups at the point. One whole one settles it.
#[test]
fn a_zoom_that_shows_another_pop_up_is_refused_until_a_whole_picture() {
    let mut stage = Stage::unreported(63);
    let whole = stage.look(&CLOSED);
    stage.has = vec![whole, stage.zoom(true, &OPEN)];
    assert!(!stage.clicks(&OPEN));
    stage.look(&OPEN);
    assert!(stage.clicks(&OPEN));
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
    stage.has = vec![stage.capture(early, &CLOSED)];
    assert!(!stage.clicks(&CLOSED));
    assert_eq!(stage.menus(), [MENU.window]);
}

#[test]
fn a_picture_of_an_ended_display_says_nothing_about_the_next_one() {
    let mut stage = Stage::new(52);
    let shot = stage.look(&CLOSED);
    stage.displays.remove(52).unwrap();
    stage
        .displays
        .add(52, String::new(), (1152.0, 800.0), None, ());
    stage.open_menu();
    assert!(!stage.clicks_with(Some(&[shot]), &CLOSED));
    stage.displays.remove(52).unwrap();
    stage
        .displays
        .add(53, String::new(), (1152.0, 800.0), None, ());
    ShotStart::new(&stage.displays, 53, false, true, false).unwrap();
    assert!(SHOTS.with(|m| m.borrow().is_empty()));
}

#[test]
fn a_click_can_be_aimed_at_any_picture_taken_at_once() {
    for (first, second) in [(&OPEN[..], &CLOSED[..]), (&CLOSED, &OPEN)] {
        for mut stage in [Stage::new(54), Stage::unreported(54)] {
            let shots = [
                stage.capture(stage.start(true), first),
                stage.capture(stage.start(true), second),
            ];
            for has in [shots, [shots[1], shots[0]]] {
                stage.has = has.to_vec();
                assert!(!stage.clicks(&CLOSED));
                assert_eq!(stage.menus(), [MENU.window]);
            }
            stage.look(&CLOSED);
            assert!(stage.clicks(&CLOSED));
        }
    }
}

#[test]
fn a_call_whose_picture_is_no_longer_kept_does_not_click() {
    let mut stage = Stage::unreported(55);
    let first = stage.look(&OPEN);
    for _ in 1..SHOTS_MAX {
        stage.look(&CLOSED);
    }
    assert!(stage.clicks_with(Some(&[first]), &OPEN));
    let last = stage.look(&CLOSED);
    for saw in [&[first][..], &[first, last]] {
        assert!(!stage.clicks_with(Some(saw), &OPEN));
        assert!(!stage.clicks_with(Some(saw), &CLOSED));
    }
    assert!(stage.clicks(&CLOSED));
}
