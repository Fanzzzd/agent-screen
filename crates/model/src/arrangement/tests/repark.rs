#![expect(clippy::float_cmp, reason = "exact float equality in repark tests")]

use super::super::repark::window_shifts_with_owner;
use super::*;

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

    let w1 = (
        WindowTarget {
            pid: 20,
            window_id: 101,
        },
        Rect::new(2660., -700., 800., 600.),
        Some(379),
    );
    let w2 = (
        WindowTarget {
            pid: 30,
            window_id: 102,
        },
        Rect::new(3940., -650., 700., 950.),
        None,
    );
    let user_win = (
        WindowTarget {
            pid: 40,
            window_id: 103,
        },
        Rect::new(1900., 100., 900., 700.),
        None,
    );
    let shifts: Vec<_> = window_shifts_with_owner(
        &[(379, old_d1, new_d1), (381, old_d2, new_d2)],
        &[
            Rect::new(0., 0., 1728., 1117.),
            Rect::new(1728., 0., 2560., 1440.),
        ],
        &[user_win, w1, w2],
    )
    .into_iter()
    .map(|(target, _, next)| (target, next))
    .collect();
    assert_eq!(
        shifts,
        vec![
            (w1.0, Rect::new(4388., -700., 800., 600.)),
            (w2.0, Rect::new(5668., -650., 700., 950.)),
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
        (unrecorded_a, frame_unrec, None),
        (recorded_a, frame_rec, Some(10)),
    ];
    let (shifts1, moved1) = repark.plan_shifts(gen1, &[10, 20], &settled, &[user_rect], &windows1);
    assert_eq!(moved1.len(), 2);
    for (target, next) in shifts1 {
        if target == unrecorded_a {
            frame_unrec = next;
        } else if target == recorded_a {
            frame_rec = next;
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
        (unrecorded_a, frame_unrec, None),
        (recorded_a, frame_rec, Some(10)),
    ];
    let (shifts2, moved2) = repark.plan_shifts(gen2, &[10, 20], &settled, &[user_rect], &windows2);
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
        &[(window, frame, None)],
    );
    assert_eq!(shifts.len(), 1);
    // The move failed: it waits to be tried again.
    repark.finish_with_failures(generation, &[window]);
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
        &[(w, bounds, Some(379))],
    )
    .into_iter()
    .map(|(target, _, next)| (target, next))
    .collect();
    assert_eq!(shifts, vec![(w, Rect::new(5650., -700., 800., 500.))]);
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
