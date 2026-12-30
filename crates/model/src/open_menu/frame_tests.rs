//! A pop-up is what the agent saw only where the agent saw it.

use super::*;

const MAIN: Listed = Listed {
    window: 1,
    pid: 7,
    layer: 0,
    alpha: 1.0,
    bounds: Rect::new(2100.0, 100.0, 800.0, 600.0),
};
const CARD: Listed = Listed {
    window: 2,
    bounds: Rect::new(2300.0, 150.0, 240.0, 180.0),
    ..MAIN
};

fn menu(bounds: Rect) -> Listed {
    Listed {
        window: 3,
        layer: MENU_LAYER,
        bounds,
        ..MAIN
    }
}

#[test]
fn a_reported_popup_is_checked_at_its_frame_on_a_scaled_display() {
    let (area, scale) = (Rect::new(2000.0, -300.0, 2560.0, 1600.0), 0.53);
    let menu = menu(Rect::new(2801.0, 47.0, 157.0, 83.0));
    let px = |points: f64| (points * scale).round();
    let popup = ReportedPopup {
        window: 3,
        frame: Rect::new(px(801.0), px(347.0), px(157.0), px(83.0)),
    };
    let at = (2850.0, 80.0);
    let pixel = ((at.0 - area.x) * scale, (at.1 - area.y) * scale);
    let aim = popup
        .real_click_aim(pixel, None, area, scale)
        .unwrap()
        .unwrap();
    assert!(aim_holds(&aim, at, &[menu]));
    let moved = Listed {
        bounds: menu.bounds.offset(0.0, 15.0),
        ..menu
    };
    assert!(!aim_holds(&aim, at, &[moved]));
}

#[test]
fn a_reported_popup_shown_at_another_place_is_not_the_one_reported() {
    let (area, scale) = (Rect::new(2000.0, -300.0, 2560.0, 1600.0), 0.53);
    let px = |points: f64| (points * scale).round();
    let popup = ReportedPopup {
        window: 3,
        frame: Rect::new(px(801.0), px(347.0), px(157.0), px(83.0)),
    };
    let bounds = Rect::new(2801.0, 47.0, 157.0, 83.0);
    // In both places, and only in the one shown.
    for at in [(2850.0, 80.0), (2850.0, 140.0)] {
        let pixel = ((at.0 - area.x) * scale, (at.1 - area.y) * scale);
        let aim = |bounds, window| {
            let shown = Aim {
                window,
                alpha: 1.0,
                bounds,
            };
            let got = popup.real_click_aim(pixel, Some(shown), area, scale);
            got.map(|aim| aim == Some(shown))
        };
        assert_eq!(aim(bounds, 3), Ok(true));
        assert_eq!(aim(bounds.offset(0.0, 15.0), 3), Err(ConflictingPopups));
        let beside = !popup.frame.contains(pixel);
        assert_eq!(aim(bounds, 4).is_ok(), beside);
    }
}

#[test]
fn a_pop_up_that_moved_or_changed_size_under_the_point_is_refused() {
    let inside = (2400.0, 200.0);
    let menu = menu(Rect::new(2380.0, 180.0, 180.0, 90.0));
    for popup in [menu, CARD] {
        let seen = [popup, MAIN];
        let b = popup.bounds;
        for bounds in [
            b.offset(0.0, -15.0),
            b.offset(-10.0, 0.0),
            Rect {
                height: b.height + 36.0,
                ..b
            },
            Rect {
                width: b.width - 20.0,
                ..b
            },
        ] {
            assert!(bounds.contains(inside));
            let now = [Listed { bounds, ..popup }, MAIN];
            assert!(!click_may_go(&seen, inside, &now), "{bounds:?}");
            assert!(click_may_go(&seen, (2700.0, 500.0), &now));
        }
        assert!(click_may_go(&seen, inside, &seen));
    }
}
