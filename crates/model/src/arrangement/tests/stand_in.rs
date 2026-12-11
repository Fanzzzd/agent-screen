use super::*;

#[test]
fn with_the_lid_closed_no_spot_verifies_without_a_stand_in() {
    // Where macOS put the new display in the log: beside the closet,
    // above or left of it. With the closet passed in too, as Fixed,
    // nothing changes.
    let closet = Screen {
        id: 1759,
        rect: CLOSET,
        role: Role::Fixed,
    };
    for (x, y) in [(1728., -800.), (-1280., 0.)] {
        let alone = [ours_at(19, 1, x, y, 1280., 800.)];
        let with_closet = [alone[0], closet];
        for s in [&alone[..], &with_closet[..]] {
            // No corner to grow from: no plan, and parked_safely
            // refuses every spot, so park_owned gives up.
            assert!(plan(s, R).is_empty() && plan(s, L).is_empty());
            assert!(!parked_safely(19, s, R) && !parked_safely(19, s, L));
        }
    }
}

#[test]
fn with_the_lid_closed_a_display_parks_off_where_the_main_display_returns() {
    for side in Side::ALL {
        let s = with_stand_in(
            &[ours_at(19, 1, -1280., 0., 1280., 800.)],
            false,
            Some(CLOSET),
        );
        let parked = applied(&s, side);
        assert!(parked_safely(19, &parked, side), "{side:?}");
        let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
        let expected_x = if side == R { 1728. } else { -1280. };
        assert_eq!((rect.x, rect.y), (expected_x, -800.), "{side:?}");
        // Touching the closet, so WindowServer keeps it there.
        assert!(touches(&rect, &CLOSET), "{side:?}");
        // The lid opens: the built-in display comes back at 0,0. The
        // display is still parked safely, so the plan leaves it where
        // it is and its windows stay with it.
        let back = [user(1, 0., 0., MAIN.0, MAIN.1), parked[0]];
        assert!(parked_safely(19, &back, side), "{side:?}");
        assert_eq!(plan(&back, side), vec![(19, (rect.x, rect.y))]);
    }
}

#[test]
fn with_the_lid_closed_more_displays_join_the_grid_and_parked_ones_stay() {
    // One parked earlier off the stand-in; a second just made.
    let s = with_stand_in(
        &[
            ours_at(19, 1, 1728., -800., 1280., 800.),
            ours_at(20, 2, -1280., 0., 1280., 800.),
        ],
        false,
        Some(CLOSET),
    );
    let parked = applied(&s, R);
    assert_eq!(plan(&s, R)[0], (19, (1728., -800.)));
    assert!(parked_safely(19, &parked, R) && parked_safely(20, &parked, R));
    assert!(connected(&parked));
}

#[test]
fn the_stand_in_is_the_closet_and_no_larger() {
    // A wider main display seen before the lid closed (an external one
    // unplugged, a scaled mode) does not widen it: a spot past the
    // closet's edge would snap back to touch it and never verify.
    let s = with_stand_in(&[ours(19, 1, 1280., 800.)], false, Some(CLOSET));
    let stand_in = s.iter().find(|d| d.id == STAND_IN).unwrap();
    assert_eq!(stand_in.role, Role::User);
    assert_eq!(stand_in.rect, CLOSET);
    let parked = applied(&s, R);
    let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
    assert_eq!((rect.x, rect.y), (1728., -800.));
}

#[test]
fn a_smaller_built_in_display_coming_back_pulls_a_parked_display_in() {
    // Parked off the closet; the built-in display returns at a smaller
    // scaled size. On the right the display no longer touches it: the
    // plan moves it to the new corner and it parks safely there. On the
    // left the corner at 0,0 is unchanged and nothing moves.
    let small = user(1, 0., 0., 1512., 982.);
    let right = [small, ours_at(19, 1, 1728., -800., 1280., 800.)];
    assert_eq!(plan(&right, R), vec![(19, (1512., -800.))]);
    assert!(parked_safely(19, &applied(&right, R), R));
    let left = [small, ours_at(19, 1, -1280., -800., 1280., 800.)];
    assert!(parked_safely(19, &left, L));
    assert_eq!(plan(&left, L), vec![(19, (-1280., -800.))]);
}

#[test]
fn an_external_screen_coming_back_over_the_parked_spot_moves_the_display() {
    // Parked right of the closet; an external screen returns where the
    // display sits, overlapping it, beside the built-in display.
    let screens = [
        user(1, 0., 0., MAIN.0, MAIN.1),
        user(2, 1728., -1080., 1920., 1080.),
        ours_at(19, 1, 1728., -800., 1280., 800.),
    ];
    assert!(!parked_safely(19, &screens, R));
    let parked = applied(&screens, R);
    assert!(parked_safely(19, &parked, R));
    let rect = parked.iter().find(|d| d.id == 19).unwrap().rect;
    assert!(screens[..2].iter().all(|u| !rect.intersects(&u.rect)));
    // A main external screen larger than the closet, the lid still
    // closed: the display leaves its spot for the new corner.
    let big = [
        user(3, 0., 0., 2560., 1440.),
        ours_at(19, 1, 1728., -800., 1280., 800.),
    ];
    assert!(!parked_safely(19, &big, R));
    assert_eq!(plan(&big, R), vec![(19, (2560., -800.))]);
}

#[test]
fn no_stand_in_beside_a_user_display_asleep_or_without_a_closet() {
    let mut desk = desk();
    desk.push(ours(19, 1, 1280., 800.));
    assert_eq!(with_stand_in(&desk, false, Some(CLOSET)), desk);
    // The user's displays sleep: online, not active. No spot can be
    // verified out of their way (#286).
    let alone = [ours(19, 1, 1280., 800.)];
    assert_eq!(with_stand_in(&alone, true, Some(CLOSET)), alone);
    // No closet, or none read: macOS put the sole virtual display at
    // 0,0, and creation fails closed as before.
    assert_eq!(with_stand_in(&alone, false, None), alone);
    for bad in [
        Rect::new(0., 0., 0., 1117.),
        Rect::new(0., 0., 1728., 0.),
        Rect::new(0., 0., f64::NAN, 1117.),
        Rect::new(0., 0., f64::INFINITY, 1117.),
        Rect::new(f64::NAN, 0., 1728., 1117.),
    ] {
        assert_eq!(with_stand_in(&alone, false, Some(bad)), alone, "{bad:?}");
    }
}

/// A 0.1.51 VM log: main display 1280x720 at 0,0. The first Agent
/// Display was made at 1512,-800, 232 pt clear of the main display's
/// corner, and verified there. The second came at 1280,-1600, and macOS
/// attached the first at the corner, 1280,-800. Putting it back at 1512
/// would leave it floating, so parking never verified and every new
/// display was released.
#[test]
fn a_display_floating_before_a_new_one_stays_where_macos_attached_it() {
    let main = user(1, 0., 0., 1280., 720.);
    let first = ours_at(144, 1, 1512., -800., 1280., 800.);
    // Out of the way, but attached to nothing: macOS moves it at the
    // next display change.
    assert!(parked_safely(144, &[main, first], R));
    assert!(!attached(144, &[main, first]));
    let before = [(1, (0., 0.)), (144, (1512., -800.))];
    let now = [
        main,
        ours_at(144, 1, 1280., -800., 1280., 800.),
        ours_at(145, 2, 1280., -1600., 1280., 800.),
    ];
    assert_eq!(put_back(&now, &before, 145), vec![]);
    // Nothing to move: both stay, out of the way and attached.
    assert_eq!(
        plan(&now, R),
        vec![(144, (1280., -800.)), (145, (1280., -1600.))]
    );
    for id in [144, 145] {
        assert!(parked_safely(id, &now, R) && attached(id, &now), "{id}");
    }
}

#[test]
fn displays_macos_moved_for_a_new_one_go_back() {
    let main = user(1, 0., 0., 1728., 1117.);
    // The user's monitor and a parked display, both attached before.
    let before = [
        (1, (0., 0.)),
        (2, (1728., 0.)),
        (144, (4288., -800.)),
        (146, (4288., -1600.)),
    ];
    let now = [
        main,
        user(2, 3008., 0., 2560., 1440.),
        ours_at(144, 1, 5568., -800., 1280., 800.),
        ours_at(146, 3, 4288., -1600., 1280., 800.),
        ours_at(145, 2, 1728., 0., 1280., 800.),
    ];
    assert_eq!(
        put_back(&now, &before, 145),
        vec![(2, (1728., 0.)), (144, (4288., -800.))]
    );
}

#[test]
fn parking_requires_the_target_and_user_to_be_enumerated() {
    assert!(!parked_safely(10, &desk(), R));
    assert!(!parked_safely(10, &[ours(10, 1, 1280., 800.)], R));
    assert!(!parked_safely(1, &desk(), R));
}
