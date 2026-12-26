use super::super::repark::window_shifts_with_owner;
use super::*;
use crate::model::DisplayId;

fn sample(target: WindowTarget, bounds: Rect, recorded_owner: Option<DisplayId>) -> WindowSample {
    WindowSample {
        target,
        bounds,
        recorded_owner,
        recover_if_bounced: recorded_owner.is_some(),
        pre_move_bounds: None,
    }
}

#[test]
fn sequential_creates_and_ends_stay_connected_and_preserve_live_origins() {
    let mut s = vec![user(1, 0., 0., 2560., 1440.)];
    // Create four displays in a row with serials 1..=4.
    for (id, serial) in [(10, 1), (11, 2), (12, 3), (13, 4)] {
        s.push(ours(id, serial, 1280., 800.));
        let planned = plan(&s, R);
        s = with_origins(&s, &planned);
        assert_plan_safe(&s);
    }
    let d11_before = s.iter().find(|d| d.id == 11).unwrap().rect;
    let d12_before = s.iter().find(|d| d.id == 12).unwrap().rect;

    // End the two middle/far displays (13, then 10 at the corner), then
    // create 14 with recycled serial 1.
    s.retain(|d| d.id != 13);
    let planned = plan(&s, R);
    s = with_origins(&s, &planned);
    assert_plan_safe(&s);
    assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);
    assert_eq!(s.iter().find(|d| d.id == 12).unwrap().rect, d12_before);

    // Ending corner display 10 moves only the furthest display (12) into
    // the corner bridge so 11 never moves.
    s.retain(|d| d.id != 10);
    let planned = plan(&s, R);
    s = with_origins(&s, &planned);
    assert_plan_safe(&s);
    assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);

    // Creating 14 and 15 with lower serials parks into free slots without
    // disturbing 11 or 12.
    let d12_bridged = s.iter().find(|d| d.id == 12).unwrap().rect;
    for (id, serial) in [(14, 1), (15, 3)] {
        s.push(ours(id, serial, 1280., 800.));
        let planned = plan(&s, R);
        s = with_origins(&s, &planned);
        assert_plan_safe(&s);
    }
    assert_eq!(s.iter().find(|d| d.id == 11).unwrap().rect, d11_before);
    assert_eq!(s.iter().find(|d| d.id == 12).unwrap().rect, d12_bridged);
}

#[test]
fn physical_display_layout_change_reanchors_displays_and_shifts_all_windows() {
    // User opens MacBook lid (1728x1117 at 0,0) beside 2560x1440 monitor,
    // shifting the rightmost user edge by +1728 pt (2560 -> 4288).
    let old_d1 = Rect::new(2560., -800., 1280., 800.);
    let old_d2 = Rect::new(3840., -800., 1280., 800.);
    let after_hotplug = vec![
        user(1, 0., 0., 1728., 1117.),
        user(2, 1728., 0., 2560., 1440.),
        Screen {
            id: 379,
            rect: old_d1,
            role: Role::Ours { order: 5 },
        },
        Screen {
            id: 381,
            rect: old_d2,
            role: Role::Ours { order: 6 },
        },
    ];
    // Old origins now overlap/lie left of the new rightmost user edge 4288,
    // so `plan` moves both into safe connected slots starting at 4288,-800.
    let planned = plan(&after_hotplug, R);
    assert_plan_safe(&after_hotplug);
    let settled = with_origins(&after_hotplug, &planned);
    let new_d1 = settled.iter().find(|s| s.id == 379).unwrap().rect;
    let new_d2 = settled.iter().find(|s| s.id == 381).unwrap().rect;
    assert_eq!(new_d1, Rect::new(4288., -800., 1280., 800.));
    assert_eq!(new_d2, Rect::new(5568., -800., 1280., 800.));

    let w1 = sample(
        WindowTarget {
            pid: 20,
            window_id: 101,
        },
        Rect::new(2660., -700., 800., 600.),
        Some(379),
    );
    let w2 = sample(
        WindowTarget {
            pid: 30,
            window_id: 102,
        },
        Rect::new(3940., -650., 700., 950.),
        None,
    );
    let user_win = sample(
        WindowTarget {
            pid: 40,
            window_id: 103,
        },
        Rect::new(1900., 100., 900., 700.),
        None,
    );
    let users = [
        Rect::new(0., 0., 1728., 1117.),
        Rect::new(1728., 0., 2560., 1440.),
    ];
    let shifts: Vec<_> = window_shifts_with_owner(
        &[(379, old_d1, new_d1), (381, old_d2, new_d2)],
        &users,
        &[],
        &[user_win, w1, w2],
    )
    .into_iter()
    .map(|(target, _, _, next, _)| (target, next))
    .collect();
    assert_eq!(
        shifts,
        vec![
            (w1.target, Rect::new(4388., -700., 800., 600.)),
            (w2.target, Rect::new(5668., -650., 700., 950.)),
        ]
    );
}

#[test]
fn record_backed_ownership_wins_over_transient_viewport_overlap() {
    // While on a virtual display, an active placement/handover record on
    // 379 keeps ownership with 379 even if 638 transiently occupies the
    // window's coordinates.
    assert_eq!(resolve_display_owner(Some(638), true, Some(379)), Some(379));
    // Unrecorded dialogs fall back to geometric display.
    assert_eq!(resolve_display_owner(Some(638), true, None), Some(638));
    // Once returned to the user's physical screen, virtual ownership is None.
    assert_eq!(resolve_display_owner(None, false, Some(379)), None);
}

#[test]
fn overlapping_reparks_serialize_and_never_shift_unrecorded_windows_twice() {
    let user_rect = Rect::new(0., 0., 4288., 1440.);
    let r1 = Rect::new(4288., -800., 1280., 800.);
    let r2 = Rect::new(5568., -800., 1280., 800.);
    let r3 = Rect::new(6848., -800., 1280., 800.);

    let mut repark = ReparkState::default();
    repark.note_adopted(10, r1);
    repark.note_adopted(20, r2);

    let unrecorded_a = WindowTarget {
        pid: 1,
        window_id: 101,
    };
    let recorded_a = WindowTarget {
        pid: 1,
        window_id: 102,
    };
    let mut frame_unrec = Rect::new(4388., -700., 500., 400.);
    let mut frame_rec = Rect::new(4450., -650., 500., 400.);

    let (gen1, _) = repark.begin(&[10, 20]).expect("first repark starts");
    // Second ScreensChanged arrives while first is in flight: coalesces into rerun.
    assert_eq!(repark.begin(&[10, 20]), None);

    // Chain move: display 10 moves r1 -> r2, display 20 moves r2 -> r3.
    let settled = [(10, r2), (20, r3)];
    let windows1 = [
        sample(unrecorded_a, frame_unrec, None),
        sample(recorded_a, frame_rec, Some(10)),
    ];
    let (shifts1, moved1) =
        repark.plan_shifts(gen1, &[10, 20], &settled, &[user_rect], &[], &windows1);
    assert_eq!(moved1.len(), 2);
    for shift in shifts1 {
        if shift.target == unrecorded_a {
            frame_unrec = shift.next;
        } else if shift.target == recorded_a {
            frame_rec = shift.next;
        }
    }
    assert_eq!(frame_unrec.x, 5668.0);
    assert_eq!(frame_rec.x, 5730.0);

    // Stale generation cannot shift windows or overwrite parked_rects.
    let (stale_shifts, _) = repark.plan_shifts(
        gen1.wrapping_sub(1),
        &[10, 20],
        &[(10, r1), (20, r2)],
        &[user_rect],
        &[],
        &windows1,
    );
    assert!(stale_shifts.is_empty());
    assert_eq!(repark.parked_rect(10), Some(r2));

    // Finish first pass: rerun was requested, so a second pass runs against
    // the updated baseline and shifts unrecorded_a zero times (stays at 5668,
    // never carried onto display 20 at 6948).
    assert!(repark.finish(gen1));
    let (gen2, _) = repark.begin(&[10, 20]).expect("coalesced rerun starts");
    let windows2 = [
        sample(unrecorded_a, frame_unrec, None),
        sample(recorded_a, frame_rec, Some(10)),
    ];
    let (shifts2, moved2) =
        repark.plan_shifts(gen2, &[10, 20], &settled, &[user_rect], &[], &windows2);
    assert!(moved2.is_empty());
    assert!(shifts2.is_empty());
    assert_eq!(frame_unrec.x, 5668.0);
    assert!(!repark.finish(gen2));
}

/// A display that goes leaves no baseline and no failed shift behind,
/// so its id, reused by a later display, never shifts that one's
/// windows (#289).
#[test]
fn a_removed_display_leaves_no_pending_shift_or_baseline() {
    let user_rect = Rect::new(0., 0., 4288., 1440.);
    let old = Rect::new(4288., -800., 1280., 800.);
    let new = Rect::new(5568., -800., 1280., 800.);
    let window = WindowTarget {
        pid: 1,
        window_id: 101,
    };
    let frame = Rect::new(4388., -700., 500., 400.);
    let mut repark = ReparkState::default();
    repark.note_adopted(10, old);
    let (generation, _) = repark.begin(&[10]).unwrap();
    let (shifts, _) = repark.plan_shifts(
        generation,
        &[10],
        &[(10, new)],
        &[user_rect],
        &[],
        &[sample(window, frame, None)],
    );
    assert_eq!(shifts.len(), 1);
    // The move failed: it waits to be tried again.
    repark.finish_with_failures(generation, &[(window, None)]);
    assert!(repark.has_pending_retries(&[10]));

    repark.remove_display(10);
    assert!(!repark.has_pending_retries(&[10]));
    assert_eq!(repark.parked_rect(10), None);
    let (_, snapshot) = repark.begin(&[10]).unwrap();
    assert!(snapshot.is_empty());
}

#[test]
fn window_shifts_honors_recorded_owner_when_center_straddles_neighbor() {
    // M7 revert-4 guard: window 501 is recorded on display 379 (4288..5568)
    // while overhanging into neighbor 381 (5568..6848) so its center
    // (5250 + 400 = 5650) lies inside 381's old rect. Display 379 moves by
    // +400 in x; display 381 moves by +1280 in x. Without the `recorded_owner`
    // branch, geometry attributes 501 to 381 (+1280) instead of 379 (+400).
    let user_rect = Rect::new(0., 0., 4288., 1440.);
    let old_a = Rect::new(4288., -800., 1280., 800.);
    let new_a = Rect::new(4688., -800., 1280., 800.);
    let old_b = Rect::new(5568., -800., 1280., 800.);
    let new_b = Rect::new(6848., -800., 1280., 800.);
    let w = WindowTarget {
        pid: 9,
        window_id: 501,
    };
    let bounds = Rect::new(5250., -700., 800., 500.);
    assert!(old_b.contains(bounds.mid()));
    let shifts: Vec<_> = window_shifts_with_owner(
        &[(379, old_a, new_a), (381, old_b, new_b)],
        &[user_rect],
        &[],
        &[sample(w, bounds, Some(379))],
    )
    .into_iter()
    .map(|(target, _, _, next, _)| (target, next))
    .collect();
    assert_eq!(shifts, vec![(w, Rect::new(5650., -700., 800., 500.))]);
}

#[test]
fn repark_restores_app_bounced_windows_and_preserves_user_and_native_windows() {
    let laptop = Rect::new(0., 0., 1512., 982.);
    let external = Rect::new(1512., 0., 2560., 1440.);
    let users = [laptop, external];
    let old = Rect::new(1512., -3140., 2560., 1440.);
    let new = Rect::new(5512., -2240., 2560., 1440.);
    let pre_displays = [(1, laptop), (3, external), (314, old)];

    // Unrecorded Gecko window tiled on `old` before `tuck_away`, bounced and shrunk to laptop.
    let gecko_unrec = WindowTarget {
        pid: 100,
        window_id: 201,
    };
    let gecko_pre = Rect::new(1520., -3098., 842., 691.);
    let gecko_bounced = Rect::new(3., 37., 663., 251.);

    // Recorded window bounced before repark even captured a pre-move snapshot.
    let rec_bounced = WindowTarget {
        pid: 101,
        window_id: 202,
    };
    let rec_bounced_frame = Rect::new(20., 40., 900., 600.);

    // Recorded window marked `left` (or on an ended Review Display): must NOT be pulled back (#413).
    let rec_left = WindowTarget {
        pid: 102,
        window_id: 203,
    };
    let rec_left_was_on_old = WindowTarget {
        pid: 105,
        window_id: 206,
    };

    // Unrecorded user window sitting on laptop before and after: must NOT be touched (#413).
    let user_win = WindowTarget {
        pid: 103,
        window_id: 204,
    };
    let user_frame = Rect::new(100., 120., 800., 600.);

    // Chrome window that macOS already moved natively onto `new`: must NOT be shifted again.
    let chrome_native = WindowTarget {
        pid: 104,
        window_id: 205,
    };
    let chrome_pre = Rect::new(1600., -3000., 1000., 700.);
    let chrome_now = Rect::new(5600., -2100., 1000., 700.);

    let mut repark = ReparkState::default();
    repark.note_adopted(314, old);
    let (gen1, _) = repark.begin(&[314]).unwrap();
    let (shifts, active) = repark.plan_shifts(
        gen1,
        &[314],
        &[(314, new)],
        &users,
        &pre_displays,
        &[
            WindowSample {
                target: gecko_unrec,
                bounds: gecko_bounced,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(gecko_pre),
            },
            WindowSample {
                target: rec_bounced,
                bounds: rec_bounced_frame,
                recorded_owner: Some(314),
                recover_if_bounced: true,
                pre_move_bounds: None,
            },
            WindowSample {
                target: rec_left,
                bounds: Rect::new(200., 150., 800., 600.),
                recorded_owner: Some(314),
                recover_if_bounced: false,
                pre_move_bounds: Some(Rect::new(200., 150., 800., 600.)),
            },
            WindowSample {
                target: rec_left_was_on_old,
                bounds: Rect::new(250., 180., 800., 600.),
                recorded_owner: Some(314),
                recover_if_bounced: false,
                pre_move_bounds: Some(Rect::new(1600., -3000., 800., 600.)),
            },
            WindowSample {
                target: user_win,
                bounds: user_frame,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(user_frame),
            },
            WindowSample {
                target: chrome_native,
                bounds: chrome_now,
                recorded_owner: Some(314),
                recover_if_bounced: true,
                pre_move_bounds: Some(chrome_pre),
            },
        ],
    );
    assert_eq!(active, vec![(314, old, new)]);
    assert_eq!(
        shifts,
        vec![
            WindowShift {
                target: gecko_unrec,
                next: Rect::new(5520., -2198., 842., 691.),
                old_rect: old,
                display_rect: new,
                allow_bounce: true,
            },
            WindowShift {
                target: rec_bounced,
                next: rec_bounced_frame.kept_inside(&new),
                old_rect: old,
                display_rect: new,
                allow_bounce: true,
            },
        ]
    );
}

#[test]
fn failed_bounced_shift_retries_at_live_frame_and_drops_on_user_move() {
    let users = [
        Rect::new(0., 0., 1512., 982.),
        Rect::new(1512., 0., 2560., 1440.),
    ];
    let old = Rect::new(1512., -3140., 2560., 1440.);
    let new = Rect::new(5512., -2240., 2560., 1440.);
    let pre_displays = [(1, users[0]), (3, users[1]), (314, old)];
    let gecko_unrec = WindowTarget {
        pid: 100,
        window_id: 201,
    };
    let gecko_pre = Rect::new(1520., -3098., 842., 691.);
    let gecko_bounced = Rect::new(3., 37., 663., 251.);
    let expected = Rect::new(5520., -2198., 842., 691.);

    let mut repark = ReparkState::default();
    repark.note_adopted(314, old);
    let (gen1, _) = repark.begin(&[314]).unwrap();
    let (shifts, _) = repark.plan_shifts(
        gen1,
        &[314],
        &[(314, new)],
        &users,
        &pre_displays,
        &[WindowSample {
            target: gecko_unrec,
            bounds: gecko_bounced,
            recorded_owner: None,
            recover_if_bounced: false,
            pre_move_bounds: Some(gecko_pre),
        }],
    );
    assert_eq!(shifts.len(), 1);
    assert!(shifts[0].allow_bounce);

    // Position succeeded on pass 1, but AXSize timed out: `arrived` must check size
    // too so retry still runs and restores the original 842x691 size.
    let partial_size = Rect::new(5520., -2198., 663., 251.);
    repark.finish_with_failures(gen1, &[(gecko_unrec, Some(partial_size))]);
    assert!(repark.is_pending_retry(gecko_unrec.window_id));

    let (gen2, _) = repark.begin(&[314]).unwrap();
    let (retry_shifts, _) = repark.plan_shifts(
        gen2,
        &[314],
        &[(314, new)],
        &users,
        &[],
        &[sample(gecko_unrec, partial_size, None)],
    );
    assert_eq!(
        retry_shifts,
        vec![WindowShift {
            target: gecko_unrec,
            next: expected,
            old_rect: old,
            display_rect: new,
            allow_bounce: false,
        }]
    );
    repark.finish_with_failures(gen2, &[(gecko_unrec, Some(partial_size))]);

    // If the user moves the window to a different spot before the next retry, drop it (#413).
    let (gen3, _) = repark.begin(&[314]).unwrap();
    let (dropped_shifts, _) = repark.plan_shifts(
        gen3,
        &[314],
        &[(314, new)],
        &users,
        &[],
        &[sample(gecko_unrec, Rect::new(500., 300., 663., 251.), None)],
    );
    assert!(dropped_shifts.is_empty());
    assert!(!repark.is_pending_retry(gecko_unrec.window_id));
}

#[test]
fn overlapping_display_shift_skips_natively_moved_window_but_shifts_stationary_one() {
    let user_rect = Rect::new(0., 0., 1512., 982.);
    let old = Rect::new(1512., -800., 1280., 800.);
    let new = Rect::new(1700., -800., 1280., 800.);
    let pre_displays = [(1, user_rect), (10, old)];

    let stuck = WindowTarget {
        pid: 1,
        window_id: 301,
    };
    let native = WindowTarget {
        pid: 2,
        window_id: 302,
    };
    let pre_a = Rect::new(1800., -700., 500., 400.);
    let pre_b = Rect::new(1850., -680., 500., 400.);
    let moved_b = Rect::new(2038., -680., 500., 400.);

    let mut repark = ReparkState::default();
    repark.note_adopted(10, old);
    let (gen1, _) = repark.begin(&[10]).unwrap();
    let (shifts, _) = repark.plan_shifts(
        gen1,
        &[10],
        &[(10, new)],
        &[user_rect],
        &pre_displays,
        &[
            WindowSample {
                target: stuck,
                bounds: pre_a,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(pre_a),
            },
            WindowSample {
                target: native,
                bounds: moved_b,
                recorded_owner: None,
                recover_if_bounced: false,
                pre_move_bounds: Some(pre_b),
            },
        ],
    );
    assert_eq!(
        shifts,
        vec![WindowShift {
            target: stuck,
            next: Rect::new(1988., -700., 500., 400.),
            old_rect: old,
            display_rect: new,
            allow_bounce: true,
        }]
    );
}

#[test]
fn effective_agent_display_centralizes_recorded_and_geometric_ownership() {
    let displays = [
        (1, Rect::new(0., 0., 2560., 1440.), false),
        (7, Rect::new(2560., -800., 1280., 800.), true),
        (8, Rect::new(3840., -800., 1280., 800.), true),
    ];
    // Window recorded on 7, transiently sitting on virtual display 8 -> owned by 7,
    // with owner 7's own base rect so display 8's origin never leaks into 7's coordinates (M2).
    let on_8 = Rect::new(3940., -700., 500., 400.);
    assert_eq!(
        effective_agent_display(&on_8, &displays, Some(7)),
        Some((7, Rect::new(2560., -800., 1280., 800.)))
    );
    // Unrecorded window on virtual display 8 -> owned by 8.
    assert_eq!(
        effective_agent_display(&on_8, &displays, None),
        Some((8, Rect::new(3840., -800., 1280., 800.)))
    );
    // Window back on user display 1 -> owned by no Agent Display even with record.
    let on_user = Rect::new(200., 200., 500., 400.);
    assert_eq!(effective_agent_display(&on_user, &displays, Some(7)), None);
}
