use super::*;

#[test]
fn six_displays_beside_a_narrow_built_in_pack_into_two_columns() {
    let mut s = vec![built_in()];
    for i in 0..6 {
        s.push(ours(10 + i, u64::from(i), 1280., 800.));
    }
    // A row as wide as the built-in holds one display: a column six
    // high. The audit's numbers for two and three columns.
    assert_eq!(union_after(&s, &forced(&s, 1, 1280.)), (3008., 5917.));
    assert_eq!(union_after(&s, &forced(&s, 2, 1280.)), (4288., 3517.));
    assert_eq!(union_after(&s, &forced(&s, 3, 1280.)), (5568., 2717.));
    // Longer sides 5917, 4288 and 5568: two columns, three rows.
    let planned = plan(&s, R);
    assert_eq!(planned, forced(&s, 2, 1280.));
    assert_eq!(
        planned.iter().map(|p| p.1).collect::<Vec<_>>(),
        vec![
            (1728., -800.),
            (3008., -800.),
            (1728., -1600.),
            (3008., -1600.),
            (1728., -2400.),
            (3008., -2400.),
        ]
    );
    assert_plan_safe(&s);
}

#[test]
fn on_the_left_the_packed_grid_is_the_mirror_image() {
    let mut s = vec![built_in()];
    for i in 0..6 {
        s.push(ours(10 + i, u64::from(i), 1280., 800.));
    }
    let left = plan(&s, L);
    assert_eq!(
        left.iter().map(|p| p.1).collect::<Vec<_>>(),
        vec![
            (-1280., -800.),
            (-2560., -800.),
            (-1280., -1600.),
            (-2560., -1600.),
            (-1280., -2400.),
            (-2560., -2400.),
        ]
    );
    assert_eq!(union_after(&s, &left), (4288., 3517.));
    assert!(outer_edge_is_users(&with_origins(&s, &left), L));
}

#[test]
fn mixed_sizes_are_scored_by_the_box_they_make() {
    let mut s = vec![built_in()];
    s.extend([
        ours(10, 1, 1920., 1080.),
        ours(11, 2, 1280., 800.),
        ours(12, 3, 1440., 900.),
        ours(13, 4, 1280., 800.),
    ]);
    // Two of the widest a row would make a box 4928 wide; the column is
    // 4697 high. The column is closer to square, so it stays.
    assert_eq!(union_after(&s, &forced(&s, 1, 1920.)), (3648., 4697.));
    assert_eq!(union_after(&s, &forced(&s, 2, 1920.)), (4928., 3097.));
    assert_eq!(plan(&s, R), forced(&s, 1, 1920.));
    assert_plan_safe(&s);
    // A fifth makes the column 5417 high: rows two of the widest wide.
    // The 1280 one sits beside the taller 1920 one, the next row on the
    // taller's top, the last on the 1440 one.
    s.push(ours(14, 5, 1280., 720.));
    let planned = plan(&s, R);
    assert_eq!(union_after(&s, &forced(&s, 1, 1920.)), (3648., 5417.));
    assert_eq!(planned, forced(&s, 2, 1920.));
    assert_eq!(
        planned.iter().map(|p| p.1).collect::<Vec<_>>(),
        vec![
            (1728., -1080.),
            (3648., -800.),
            (1728., -1980.),
            (3168., -1880.),
            (1728., -2700.),
        ]
    );
    assert_eq!(union_after(&s, &planned), (4928., 3817.));
    assert_plan_safe(&s);
}

#[test]
fn a_column_already_parked_stays_and_a_new_display_packs_beside_it() {
    // Six parked one above the other before rows widened, windows on
    // them: they stay six high until they end (#204).
    let mut s = vec![built_in()];
    for k in 0..6 {
        s.push(ours_at(
            10 + k,
            u64::from(k),
            1728.,
            -800. * f64::from(k + 1),
            1280.,
            800.,
        ));
    }
    let pinned: Vec<(u32, (f64, f64))> = s[1..]
        .iter()
        .map(|d| (d.id, (d.rect.x, d.rect.y)))
        .collect();
    assert_eq!(plan(&s, R), pinned);
    assert_plan_safe(&s);
    // A seventh goes beside the column's foot, not on its top.
    s.push(ours(16, 6, 1280., 800.));
    let planned = plan(&s, R);
    assert_eq!(planned[..6], pinned[..]);
    assert_eq!(planned[6], (16, (3008., -800.)));
    assert_plan_safe(&s);
}

#[test]
fn a_vacated_bridge_is_refilled_rather_than_a_live_display_moved() {
    // The column's second display ended and a new one arrives: it takes
    // the gap, and no live display moves, though wider rows would make
    // a smaller box by moving the four above (#204).
    let mut s = parked_column();
    s.remove(2);
    s.push(ours(16, 6, 1280., 800.));
    let planned = plan(&s, R);
    for d in &s[1..6] {
        assert!(
            planned.contains(&(d.id, (d.rect.x, d.rect.y))),
            "{} moved",
            d.id
        );
    }
    assert!(planned.contains(&(16, (1728., -1600.))));
    assert_plan_safe(&s);
}

#[test]
fn a_vacated_bridge_moves_no_more_displays_than_the_users_width() {
    let mut s = parked_column();
    s.remove(2);
    let narrow = forced(&s, 1, 1280.);
    let still = |planned: &[(u32, (f64, f64))]| {
        s[1..]
            .iter()
            .filter(|d| planned.contains(&(d.id, (d.rect.x, d.rect.y))))
            .count()
    };
    assert!(still(&plan(&s, R)) >= still(&narrow));
    assert_plan_safe(&s);
}

#[test]
fn the_users_outer_edge_holds_for_every_plan_and_every_row_width() {
    let layouts = [
        vec![built_in()],
        desk(),
        unaligned(),
        vec![
            user(1, 0., 0., 2560., 1440.),
            user(2, 2560., -200., 1920., 1080.),
            user(3, 4480., 300., 1728., 1117.),
        ],
        vec![
            user(1, 0., 0., 1728., 1117.),
            user(2, 0., -1080., 1728., 1080.),
        ],
    ];
    let sizes = [(1280., 800.), (1920., 1080.), (1440., 900.), (1280., 720.)];
    for layout in layouts {
        for n in 1..=8u32 {
            let mut s = layout.clone();
            for i in 0..n {
                let (w, h) = sizes[i as usize % sizes.len()];
                s.push(ours(10 + i, u64::from(i), w, h));
            }
            assert_plan_safe(&s);
            for side in Side::ALL {
                let f = facing(&s, side);
                for columns in 1..=n as usize {
                    let planned = forced(&f, columns, 1920.);
                    assert!(
                        outer_edge_is_users(&with_origins(&f, &planned), R),
                        "{columns} columns {side:?} for {s:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn narrower_display_above_shorter_left_neighbor_settles_flush_instead_of_floating() {
    // Row 1 has a shorter display on the left (1280x800) and a taller one on
    // the right (1280x1080); row 2 starts with a narrower display (800x600)
    // that does not reach the taller display's x edge. Without settling onto
    // the shorter display below it, it would float 280 pt in mid-air.
    let s = vec![
        user(1, 0., 0., 2560., 1440.),
        ours(10, 1, 1280., 800.),
        ours(11, 2, 1280., 1080.),
        ours(12, 3, 800., 600.),
    ];
    let planned = plan(&s, R);
    assert_eq!(
        planned,
        vec![
            (10, (2560., -800.)),
            (11, (3840., -1080.)),
            (12, (2560., -1400.)),
        ]
    );
    assert_plan_safe(&s);

    // Exact five-display mixed-height layout discovered by proptest.
    let five = vec![
        user(1, 0., 0., 1692., 720.),
        user(2, 1692., 0., 2075., 720.),
        ours(100, 1, 640., 480.),
        ours(101, 2, 1722., 480.),
        ours(102, 3, 1406., 480.),
        ours(103, 4, 1617., 481.),
        ours(104, 5, 745., 480.),
    ];
    assert_plan_safe(&five);
}

#[test]
fn fixed_overhang_above_narrower_base_keeps_new_displays_connected() {
    // Another instance's second row overhangs its first row at the corner; a
    // short display of ours attaches to the first row under the overhang, and
    // a taller one clears the overhang and attaches to its right edge.
    let short = vec![
        user(1, 0., 0., 2560., 1440.),
        fixed(50, 2560., -800., 800., 800.),
        fixed(51, 2560., -1600., 1280., 800.),
        ours(10, 1, 800., 600.),
    ];
    assert_eq!(plan(&short, R), vec![(10, (3360., -600.))]);
    assert_plan_safe(&short);

    let tall = vec![
        user(1, 0., 0., 2560., 1440.),
        fixed(50, 2560., -800., 800., 800.),
        fixed(51, 2560., -1600., 1280., 800.),
        ours(10, 1, 800., 1000.),
    ];
    assert_eq!(plan(&tall, R), vec![(10, (3840., -1000.))]);
    assert_plan_safe(&tall);
}
