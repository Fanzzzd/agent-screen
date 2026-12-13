use super::*;

#[test]
fn one_display_touches_the_users_only_at_the_top_right_corner() {
    let mut s = desk();
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (2923., -1880.))]);
}

#[test]
fn displays_fill_rows_as_wide_as_the_users_and_stack_upward() {
    let mut s = desk();
    for i in 0..5 {
        s.push(ours(10 + i, u64::from(i), 1280., 800.));
    }
    let placed = rects(&s, &plan(&s, R));
    // Two to a row on a desk 2923 wide: three rows, not a strip 6400 wide.
    assert_eq!(
        placed.iter().map(|r| (r.x, r.y)).collect::<Vec<_>>(),
        vec![
            (2923., -1880.),
            (4203., -1880.),
            (2923., -2680.),
            (4203., -2680.),
            (2923., -3480.),
        ]
    );
    for (i, r) in placed.iter().enumerate() {
        assert!(out_of_the_way(r, &s, R));
        assert!(s[..2].iter().all(|u| !r.intersects(&u.rect)));
        assert!(placed[i + 1..].iter().all(|o| !r.intersects(o)));
    }
}

#[test]
fn the_same_set_lands_in_the_same_places_whatever_the_order_listed() {
    let mut a = desk();
    a.extend([
        ours(10, 3, 1280., 800.),
        ours(11, 1, 1728., 1117.),
        ours(12, 2, 1280., 800.),
    ]);
    let mut b = a.clone();
    b.reverse();
    let (mut pa, mut pb) = (plan(&a, R), plan(&b, R));
    pa.sort_by_key(|p| p.0);
    pb.sort_by_key(|p| p.0);
    assert_eq!(pa, pb);
    // Serial order: 11 first, at the corner.
    assert_eq!(plan(&a, R)[0], (11, (2923., -2197.)));
}

#[test]
fn a_display_wider_than_a_row_still_gets_a_row_of_its_own() {
    let mut s = vec![user(1, 0., 0., 1000., 800.)];
    s.extend([ours(10, 1, 1728., 1117.), ours(11, 2, 1728., 1117.)]);
    assert_eq!(
        plan(&s, R),
        vec![(10, (1000., -1117.)), (11, (1000., -2234.))]
    );
}

#[test]
fn another_instances_displays_are_kept_clear_of_and_the_closet_is_not_in_the_way() {
    let mut s = desk();
    s.push(Screen {
        id: 50,
        rect: Rect::new(2923., -1880., 1280., 800.),
        role: Role::Fixed,
    });
    // AeroSpace's closet, off the built-in display's bottom-right corner.
    s.push(Screen {
        id: 82,
        rect: Rect::new(1728., 1117., 1728., 1117.),
        role: Role::Fixed,
    });
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (4203., -1880.))]);
}

#[test]
fn nothing_moves_without_a_user_display_to_arrange_around() {
    assert!(plan(&[ours(10, 1, 1280., 800.)], R).is_empty());
}

#[test]
fn where_macos_puts_a_display_on_unaligned_screens_is_parked_and_planned() {
    // macOS attaches the display to the built-in's top-right corner, 190
    // below the union's: displays.log in #155 had it at 4288,-610 for
    // 1280x800 and 4288,-530 for 1280x720, and both were released.
    for (h, y) in [(800., -610.), (720., -530.)] {
        let mut s = unaligned();
        s.push(at(10, 4288., y, 1280., h));
        assert!(parked_safely(10, &s, R), "{h} tall at 4288,{y}");
        assert_eq!(plan(&s, R), vec![(10, (4288., y))]);
    }
}

#[test]
fn displays_on_unaligned_screens_stack_up_from_the_rightmost_corner() {
    let mut s = unaligned();
    for i in 0..5 {
        s.push(ours(10 + i, u64::from(i), 1280., 800.));
    }
    assert_eq!(
        plan(&s, R).iter().map(|p| p.1).collect::<Vec<_>>(),
        vec![
            (4288., -610.),
            (5568., -610.),
            (6848., -610.),
            (4288., -1410.),
            (5568., -1410.),
        ]
    );
    assert_plan_safe(&s);
}

#[test]
fn aligned_tops_keep_the_union_corner() {
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., 0., 1728., 1117.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (4288., -800.))]);
    assert_plan_safe(&s);
}

#[test]
fn the_corner_follows_the_rightmost_screen_taller_shorter_or_lower() {
    // Taller, reaching above the main display: the union's corner.
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., -300., 1080., 1920.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (3640., -1100.))]);
    assert_plan_safe(&s);
    // Shorter and lower than the main display's bottom.
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., 1000., 1728., 1117.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (4288., 200.))]);
    assert_plan_safe(&s);
}

#[test]
fn screens_left_of_main_and_vertical_stacks_use_the_rightmost_top_corner() {
    // A screen left of the main one, lower: the main one is rightmost.
    let mut s = vec![
        user(1, -1920., 300., 1920., 1080.),
        user(2, 0., 0., 2560., 1440.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (2560., -800.))]);
    assert_plan_safe(&s);
    // A narrower screen above: the one below is rightmost.
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 320., -1080., 1920., 1080.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (2560., -800.))]);
    assert_plan_safe(&s);
    // Two of the same width, flush right: the top one's corner.
    let mut s = vec![
        user(1, 0., 0., 1728., 1117.),
        user(2, 0., -1080., 1728., 1080.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, R), vec![(10, (1728., -1880.))]);
    assert_plan_safe(&s);
}

#[test]
fn three_screens_use_the_rightmost_ones_corner() {
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., -200., 1920., 1080.),
        user(3, 4480., 300., 1728., 1117.),
    ];
    for i in 0..4 {
        s.push(ours(10 + i, u64::from(i), 1280., 800.));
    }
    assert_eq!(plan(&s, R)[0], (10, (6208., -500.)));
    assert_plan_safe(&s);
}

#[test]
fn a_display_sharing_an_edge_overlapping_or_between_screens_is_refused() {
    let s = unaligned();
    for (x, y) in [
        // Beside the main display's left edge, where #132's display stayed.
        (-1280., 0.),
        // Down the built-in's right edge, 210 of it shared.
        (4288., -400.),
        // On the built-in's top edge, between it and the main display.
        (2560., -610.),
        // Over the built-in.
        (4000., -500.),
        // Between the screens, meeting the main display at a corner only.
        (2560., -800.),
        // The built-in's bottom-right corner.
        (4288., 1307.),
    ] {
        let r = Rect::new(x, y, 1280., 800.);
        assert!(!out_of_the_way(&r, &s, R), "{r:?}");
        let mut placed = s.clone();
        placed.push(at(10, x, y, 1280., 800.));
        assert!(!parked_safely(10, &placed, R), "{r:?}");
    }
    // One pixel more and it shares no edge: macOS's corner placement.
    assert!(out_of_the_way(&Rect::new(4288., -610., 1280., 800.), &s, R));
    assert!(!out_of_the_way(
        &Rect::new(4288., -609., 1280., 800.),
        &s,
        R
    ));
}

#[test]
fn a_display_dragged_next_to_the_users_is_in_the_way() {
    let s = desk();
    assert!(out_of_the_way(
        &Rect::new(2923., -1880., 1280., 800.),
        &s,
        R
    ));
    assert!(!out_of_the_way(&Rect::new(1728., 0., 1280., 800.), &s, R));
    assert!(!out_of_the_way(
        &Rect::new(-1280., -800., 1280., 800.),
        &s,
        R
    ));
}

#[test]
fn a_new_display_with_a_lower_serial_leaves_parked_displays_where_they_are() {
    // Issue #204: displays 379 (serial 5) and 381 (serial 6) are already
    // parked with windows on them; new display 638 leases freed serial 1.
    let mut s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., 0., 1728., 1117.),
        Screen {
            id: 379,
            rect: Rect::new(4288., -800., 1280., 800.),
            role: Role::Ours { order: 5 },
        },
        Screen {
            id: 381,
            rect: Rect::new(5568., -800., 1280., 800.),
            role: Role::Ours { order: 6 },
        },
        Screen {
            id: 638,
            rect: Rect::new(-1280., 0., 1280., 800.),
            role: Role::Ours { order: 1 },
        },
    ];
    let planned = plan(&s, R);
    assert!(planned.contains(&(379, (4288., -800.))), "{planned:?}");
    assert!(planned.contains(&(381, (5568., -800.))), "{planned:?}");
    assert!(planned.contains(&(638, (6848., -800.))), "{planned:?}");
    assert_plan_safe(&s);

    // When a new display arrives right as the corner slot was vacated, the
    // new display fills 4288,-800 so all three end up connected without
    // moving 379 or 381.
    s[2].rect = Rect::new(5568., -800., 1280., 800.);
    s[3].rect = Rect::new(6848., -800., 1280., 800.);
    let planned = plan(&s, R);
    assert!(planned.contains(&(638, (4288., -800.))), "{planned:?}");
    assert!(planned.contains(&(379, (5568., -800.))), "{planned:?}");
    assert!(planned.contains(&(381, (6848., -800.))), "{planned:?}");
    assert_plan_safe(&s);
}

#[test]
fn vacating_the_corner_with_no_new_display_reconnects_floating_displays() {
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., 0., 1728., 1117.),
        Screen {
            id: 379,
            rect: Rect::new(5568., -800., 1280., 800.),
            role: Role::Ours { order: 5 },
        },
        Screen {
            id: 381,
            rect: Rect::new(6848., -800., 1280., 800.),
            role: Role::Ours { order: 6 },
        },
    ];
    assert!(!connected(&s));
    let planned = plan(&s, R);
    assert!(planned.contains(&(381, (4288., -800.))), "{planned:?}");
    assert!(planned.contains(&(379, (5568., -800.))), "{planned:?}");
    assert_plan_safe(&s);

    let single = vec![
        user(1, 0., 0., 2560., 1440.),
        Screen {
            id: 379,
            rect: Rect::new(3840., -800., 1280., 800.),
            role: Role::Ours { order: 5 },
        },
    ];
    assert!(!connected(&single));
    assert_eq!(plan(&single, R), vec![(379, (2560., -800.))]);
    assert_plan_safe(&single);
}

#[test]
fn a_fixed_display_to_the_right_does_not_shove_parked_displays_past_it() {
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        user(2, 2560., 0., 1728., 1117.),
        Screen {
            id: 379,
            rect: Rect::new(4288., -800., 1280., 800.),
            role: Role::Ours { order: 5 },
        },
        Screen {
            id: 381,
            rect: Rect::new(5568., -800., 1280., 800.),
            role: Role::Ours { order: 6 },
        },
        Screen {
            id: 900,
            rect: Rect::new(6848., -800., 1280., 800.),
            role: Role::Fixed,
        },
        ours(638, 1, 1280., 800.),
    ];
    let planned = plan(&s, R);
    assert!(planned.contains(&(379, (4288., -800.))), "{planned:?}");
    assert!(planned.contains(&(381, (5568., -800.))), "{planned:?}");
    // 6848 is taken by Fixed 900, and 8128 + 1280 > 4288 + 4288, so 638
    // stacks onto the second row at 4288,-1600.
    assert!(planned.contains(&(638, (4288., -1600.))), "{planned:?}");
    assert_plan_safe(&s);
}

#[test]
fn another_instances_corner_display_bridges_our_displays_without_moving_them() {
    // Another Agent Screen instance holds the corner slot (Role::Fixed at
    // 2560,-800); our display 379 sits to its right at 3840,-800 and stays
    // connected through the Fixed bridge when 380 is created at 5120,-800.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        Screen {
            id: 900,
            rect: Rect::new(2560., -800., 1280., 800.),
            role: Role::Fixed,
        },
        Screen {
            id: 379,
            rect: Rect::new(3840., -800., 1280., 800.),
            role: Role::Ours { order: 2 },
        },
        ours(380, 1, 1280., 800.),
    ];
    let planned = plan(&s, R);
    assert!(planned.contains(&(379, (3840., -800.))), "{planned:?}");
    assert_plan_safe(&s);
}

#[test]
fn one_display_touches_the_users_only_at_the_top_left_corner() {
    let mut s = desk();
    s.push(ours(10, 1, 1280., 800.));
    // The built-in display is leftmost; its top-left corner is 0,0.
    assert_eq!(corner(&s, L), Some((0., 0.)));
    assert_eq!(plan(&s, L), vec![(10, (-1280., -800.))]);
    let r = Rect::new(-1280., -800., 1280., 800.);
    assert!(out_of_the_way(&r, &s, L));
    assert!(!out_of_the_way(&r, &s, R));
    assert!(desk().iter().all(|u| !shares_edge(&r, &u.rect)));
    assert_plan_safe(&s);
}

/// The placement tests above that pin coordinates, run mirrored.
#[test]
fn every_placement_test_holds_mirrored_on_the_left() {
    let mut scenarios: Vec<Vec<Screen>> = Vec::new();
    for n in [1, 5] {
        let mut s = desk();
        for i in 0..n {
            s.push(ours(10 + i, u64::from(i), 1280., 800.));
        }
        scenarios.push(s);
    }
    let mut s = desk();
    s.extend([
        ours(10, 3, 1280., 800.),
        ours(11, 1, 1728., 1117.),
        ours(12, 2, 1280., 800.),
    ]);
    scenarios.push(s);
    let mut s = vec![user(1, 0., 0., 1000., 800.)];
    s.extend([ours(10, 1, 1728., 1117.), ours(11, 2, 1728., 1117.)]);
    scenarios.push(s);
    let mut s = desk();
    s.push(fixed(50, 2923., -1880., 1280., 800.));
    s.push(fixed(82, 1728., 1117., 1728., 1117.));
    s.push(ours(10, 1, 1280., 800.));
    scenarios.push(s);
    for (h, y) in [(800., -610.), (720., -530.)] {
        let mut s = unaligned();
        s.push(at(10, 4288., y, 1280., h));
        assert!(parked_safely(10, &mirrored(&s), L), "{h} tall");
        scenarios.push(s);
    }
    for s in &scenarios {
        assert_plan_safe(s);
    }
    // Mirrored, another instance's display at the corner is kept clear
    // of, and the closet below is not in the way.
    let m = mirrored(&scenarios[4]);
    assert_eq!(plan(&m, L), vec![(10, (-5483., -1880.))]);
    // The same set lands in the same places whatever the order listed.
    let a = mirrored(&scenarios[2]);
    let mut b = a.clone();
    b.reverse();
    let (mut pa, mut pb) = (plan(&a, L), plan(&b, L));
    pa.sort_by_key(|p| p.0);
    pb.sort_by_key(|p| p.0);
    assert_eq!(pa, pb);
    assert!(plan(&[ours(10, 1, 1280., 800.)], L).is_empty());
}

#[test]
fn on_the_left_a_display_sharing_an_edge_overlapping_or_between_screens_is_refused() {
    let s = mirrored(&unaligned());
    for (x, y) in [
        (-1280., 0.),
        (4288., -400.),
        (2560., -610.),
        (4000., -500.),
        (2560., -800.),
        (4288., 1307.),
    ] {
        let r = mirror(&Rect::new(x, y, 1280., 800.));
        assert!(!out_of_the_way(&r, &s, L), "{r:?}");
        let mut placed = s.clone();
        placed.push(at(10, r.x, r.y, 1280., 800.));
        assert!(!parked_safely(10, &placed, L), "{r:?}");
    }
    assert!(out_of_the_way(
        &mirror(&Rect::new(4288., -610., 1280., 800.)),
        &s,
        L
    ));
    assert!(!out_of_the_way(
        &mirror(&Rect::new(4288., -609., 1280., 800.)),
        &s,
        L
    ));
    // Dragged next to the user's displays, or parked on the right.
    let d = desk();
    assert!(!out_of_the_way(&Rect::new(-1280., 0., 1280., 800.), &d, L));
    assert!(!out_of_the_way(
        &Rect::new(2923., -1880., 1280., 800.),
        &d,
        L
    ));
    assert!(!parked_safely(10, &d, L));
    assert!(!parked_safely(1, &d, L));
}

#[test]
fn the_left_corner_follows_the_leftmost_screen() {
    // A screen left of the main one, lower: its own top-left corner.
    let mut s = vec![
        user(1, -1920., 300., 1920., 1080.),
        user(2, 0., 0., 2560., 1440.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, L), vec![(10, (-3200., -500.))]);
    assert_plan_safe(&s);
    // Two flush left: the top one's corner.
    let mut s = vec![
        user(1, 0., 0., 1728., 1117.),
        user(2, 0., -1080., 1920., 1080.),
    ];
    s.push(ours(10, 1, 1280., 800.));
    assert_eq!(plan(&s, L), vec![(10, (-1280., -1880.))]);
    assert_plan_safe(&s);
}

#[test]
fn the_outer_edge_belongs_to_the_user_only_on_the_side_away_from_ours() {
    let mut s = desk();
    s.push(ours(10, 1, 1280., 800.));
    let right = with_origins(&s, &plan(&s, R));
    assert!(outer_edge_is_users(&right, R));
    assert!(!outer_edge_is_users(&right, L));
    let left = with_origins(&s, &plan(&s, L));
    assert!(outer_edge_is_users(&left, L));
    assert!(!outer_edge_is_users(&left, R));
    // Another instance's grid and the closet on the right follow their
    // own rules; ours on the left still leave the edge to the user.
    let mut s = desk();
    s.push(fixed(50, 2923., -1880., 1280., 800.));
    s.push(fixed(82, 1728., 1117., 1728., 1117.));
    s.push(ours(10, 1, 1280., 800.));
    assert!(outer_edge_is_users(&with_origins(&s, &plan(&s, L)), L));
    assert!(!outer_edge_is_users(&[ours(10, 1, 1280., 800.)], L));
}

#[test]
fn the_side_reads_and_writes_its_names() {
    for side in Side::ALL {
        assert_eq!(Side::parse(side.as_str()), Some(side));
        assert_eq!(side.other().other(), side);
    }
    assert_eq!(Side::default(), R);
    assert_eq!(Side::parse("auto"), None);
    assert_eq!(Side::parse(""), None);
}
