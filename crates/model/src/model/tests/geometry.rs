use super::*;

#[test]
fn a_recording_hears_only_apps_wholly_on_its_display() {
    let display = Rect::new(5000.0, 0.0, 1280.0, 800.0);
    let windows = [
        (10, Rect::new(5100.0, 100.0, 300.0, 400.0), true), // agent's Calculator
        (20, Rect::new(5200.0, 100.0, 600.0, 400.0), true), // a browser window here
        (20, Rect::new(100.0, 100.0, 800.0, 600.0), false), // and the user's, minimized
        (30, Rect::new(100.0, 100.0, 800.0, 600.0), true),  // the user's music app
        // A hidden window left over where the display now is.
        (40, Rect::new(5300.0, 200.0, 300.0, 300.0), false),
        (40, Rect::new(200.0, 200.0, 300.0, 300.0), true),
    ];
    let (heard, left_out) = heard_apps(&windows, &display);
    assert_eq!(heard.into_iter().collect::<Vec<_>>(), vec![10]);
    assert_eq!(left_out.into_iter().collect::<Vec<_>>(), vec![20]);
}

#[test]
fn kept_inside_moves_back_and_shrinks_only_when_needed() {
    let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
    let inside = Rect::new(100.0, 100.0, 300.0, 200.0);
    assert_eq!(inside.kept_inside(&area), inside);
    // Calculator widening to Scientific past the right edge.
    let wide = Rect::new(797.0, 392.0, 674.0, 408.0);
    assert_eq!(
        wide.kept_inside(&area),
        Rect::new(606.0, 392.0, 674.0, 408.0)
    );
    let huge = Rect::new(-50.0, 10.0, 2000.0, 900.0);
    assert_eq!(huge.kept_inside(&area), area);
}

#[test]
fn a_zoomed_window_is_kept_below_the_reserved_strip() {
    // Zoom fills the whole display, toolbar under the menu bar (#103).
    let area = usable_area(Rect::new(0.0, 0.0, 1280.0, 800.0), 24.0);
    let zoomed = Rect::new(0.0, 0.0, 1280.0, 800.0);
    assert_eq!(
        zoomed.kept_inside(&area),
        Rect::new(0.0, 24.0, 1280.0, 776.0)
    );
    let below = Rect::new(100.0, 200.0, 400.0, 300.0);
    assert_eq!(below.kept_inside(&area), below);
}

#[test]
fn each_size_keeps_its_serial_so_its_arrangement_stays_stored() {
    let taken = |s: &[u32]| s.iter().copied().collect();
    let mut sizes = SerialSizes::default();
    let lease = |sizes: &mut SerialSizes, size, at, held: &[u32]| {
        let serial = sizes.serial_for(10_001, &taken(held), size);
        sizes.leased(serial, size, at);
        serial
    };
    // 1280, 1600, 1280, 1600, one at a time, as agents asked on
    // 2026-11-18: each size gets its serial and keeps it.
    let a = lease(&mut sizes, (1280, 800), 1, &[]);
    let b = lease(&mut sizes, (1600, 1000), 2, &[]);
    assert_eq!((a, b), (10_001, 10_002));
    assert_eq!(lease(&mut sizes, (1280, 800), 3, &[]), a);
    assert_eq!(lease(&mut sizes, (1600, 1000), 4, &[]), b);
    // Two of one size at once: the second takes a fresh serial.
    assert_eq!(lease(&mut sizes, (1280, 800), 5, &[a]), 10_003);
    // Once every slot has a size, a new size takes the one leased
    // longest ago.
    for (i, w) in (0..SIZE_SLOTS - 3).zip(2000u32..) {
        lease(&mut sizes, (w, 800), 10 + u64::from(i), &[]);
    }
    assert_eq!(lease(&mut sizes, (999, 999), 100, &[]), a);
    // A second display of a size held already takes no other size's
    // serial: one past the slots.
    let held = sizes.serial_for(10_001, &taken(&[a]), (999, 999));
    assert_eq!(held, 10_001 + SIZE_SLOTS);
    // Past the slots held at once: the lowest free, as before.
    let all: Vec<u32> = (10_001..10_001 + SIZE_SLOTS).collect();
    assert_eq!(
        lease(&mut sizes, (1280, 800), 101, &all),
        10_001 + SIZE_SLOTS
    );
    let back = SerialSizes::from_json(&sizes.to_json()).unwrap();
    assert_eq!(back, sizes);
    assert_eq!(
        SerialSizes::from_json(&serde_json::json!({"serials": [[1, 2]]})),
        None
    );
}

#[test]
fn serials_fill_the_lowest_gap() {
    let taken = |s: &[u32]| s.iter().copied().collect();
    assert_eq!(lowest_free_serial(1, &taken(&[])), 1);
    assert_eq!(lowest_free_serial(1, &taken(&[1, 2, 4])), 3);
    // A test instance's range starts higher and ignores the user's.
    assert_eq!(lowest_free_serial(10_001, &taken(&[1, 10_001])), 10_002);
}

#[test]
fn screenshots_fit_the_image_budget() {
    assert_eq!(shot_scale(DEFAULT_SIZE), 1.0);
    let s = shot_scale((2560.0, 1600.0));
    assert!(s < 1.0 && 2560.0 * s <= 1568.0 && 2560.0 * 1600.0 * s * s <= 1_150_000.0);
}

#[test]
fn help_steps_are_short_and_few() {
    let steps = |s: &[&str]| help_steps(s.iter().map(ToString::to_string).collect());
    assert_eq!(
        steps(&[" Click the terminal ", "Type it"]).unwrap(),
        ["Click the terminal", "Type it"]
    );
    assert!(steps(&["a"; HELP_STEPS + 1]).is_err());
    assert!(steps(&["a", "  "]).is_err());
    assert!(steps(&[&"x".repeat(HELP_STEP_CHARS + 1)]).is_err());
}

#[test]
fn a_frame_request_in_screenshot_pixels_lands_on_the_display() {
    use super::{FrameRequest, frame_in_shot};
    let area = Rect::new(4448.0, -870.0, 2560.0, 1600.0);
    let scale = shot_scale((2560.0, 1600.0));
    let current = Rect::new(4548.0, -770.0, 800.0, 600.0);
    // x, y, width and height scale up to points from the display corner.
    let all = FrameRequest {
        x: Some(40.0),
        y: Some(30.0),
        width: Some(600.0),
        height: Some(400.0),
    };
    let frame = all.resolve(current, area, scale);
    assert_eq!(frame.x, 4448.0 + 40.0 / scale);
    assert_eq!(frame.width, 600.0 / scale);
    let back = frame_in_shot(frame, area, scale);
    assert_eq!(back, Rect::new(40.0, 30.0, 600.0, 400.0));
    // A size alone keeps the window where it is.
    let size = FrameRequest {
        width: Some(250.0),
        ..Default::default()
    };
    assert_eq!(
        size.resolve(current, area, 0.5),
        Rect::new(4548.0, -770.0, 500.0, 600.0)
    );
    assert!(FrameRequest::default().is_empty());
    assert!(!size.is_empty());
}

#[test]
fn an_explicit_frame_stays_below_the_same_reserved_strip_that_rejects_input() {
    use super::{FrameRequest, frame_in_shot, shot_scale};
    let area = Rect::new(4448.0, -1931.0, 1440.0, 900.0);
    let scale = shot_scale((1440.0, 900.0));
    let asked = FrameRequest {
        x: Some(0.0),
        y: Some(0.0),
        width: Some(1356.0),
        height: Some(848.0),
    };
    let resolved = asked.resolve_with_top_inset(area, area, scale, 33.0);
    assert_eq!(
        resolved.y, -1898.0,
        "a requested full-display frame must not keep its toolbar in the reserved strip"
    );
    assert_eq!(resolved.max_y(), area.max_y());
    assert!(resolved.width <= area.width);
    let response = frame_in_shot(resolved, area, scale);
    assert!(response.y >= 31.0);
    assert!(response.height < 848.0);
    let oversized = FrameRequest {
        width: Some(3000.0),
        height: Some(2000.0),
        ..Default::default()
    };
    assert_eq!(
        oversized.resolve_with_top_inset(area, area, scale, 33.0),
        Rect::new(4448.0, -1898.0, 1440.0, 867.0)
    );
    let ordinary = Rect::new(4500.0, -1800.0, 800.0, 600.0);
    let partial = FrameRequest {
        y: Some(60.0),
        ..Default::default()
    };
    let moved = partial.resolve_with_top_inset(ordinary, area, scale, 33.0);
    assert_eq!(
        moved.y,
        area.y + 60.0 / scale,
        "the inset is a constraint, not an extra coordinate offset"
    );
    assert_eq!(moved.height, ordinary.height);
    assert_eq!(moved.x, ordinary.x);
}

#[test]
fn a_frame_request_never_reaches_past_the_display() {
    use super::FrameRequest;
    let area = Rect::new(5000.0, 0.0, 1280.0, 800.0);
    let current = Rect::new(5100.0, 100.0, 400.0, 300.0);
    // Growing at the right edge shifts the window back in.
    let wide = FrameRequest {
        width: Some(1000.0),
        ..Default::default()
    };
    assert_eq!(
        wide.resolve(Rect::new(5900.0, 100.0, 380.0, 300.0), area, 1.0),
        Rect::new(5280.0, 100.0, 1000.0, 300.0)
    );
    // Larger than the display: as large as the display.
    let huge = FrameRequest {
        x: Some(-50.0),
        width: Some(1320.0),
        height: Some(900.0),
        ..Default::default()
    };
    assert_eq!(
        huge.resolve(current, area, 1.0),
        Rect::new(5000.0, 0.0, 1280.0, 800.0)
    );
}

#[test]
fn a_failed_read_of_the_serials_is_never_kept_as_empty() {
    let none = std::collections::BTreeSet::new();
    let mut stored = SerialSizes::default();
    stored.leased(10_002, (1200, 750), 1);
    let mut book = SerialBook::default();
    // The read fails: this lease picks from nothing and keeps nothing.
    let first = book.lease(|| Err(()), 10_001, &none, (1200, 750), 2);
    assert_eq!(first, 10_001);
    assert!(!book.load(|| Err(())));
    // The next lease reads again and finds the size's serial.
    let again = book.lease(|| Ok::<_, ()>(Some(stored)), 10_001, &none, (1200, 750), 3);
    assert_eq!(again, 10_002);
    // Read once: later leases never load.
    let later = book.lease(
        || -> Result<_, ()> { panic!("read again") },
        10_001,
        &none,
        (1200, 750),
        4,
    );
    assert_eq!(later, 10_002);
    // A record never saved is an empty one, kept.
    let mut fresh = SerialBook::default();
    assert_eq!(
        fresh.lease(|| Ok::<_, ()>(None), 10_001, &none, (800, 600), 5),
        10_001
    );
    assert!(fresh.load(|| -> Result<_, ()> { panic!("read again") }));
}

#[test]
fn two_frames_share_only_what_lies_in_both() {
    let list = Rect::new(100.0, 100.0, 300.0, 200.0);
    let half = Rect::new(100.0, 290.0, 300.0, 20.0);
    assert_eq!(
        half.intersection(&list),
        Some(Rect::new(100.0, 290.0, 300.0, 10.0))
    );
    assert_eq!(half.offset(0.0, 10.0).intersection(&list), None);
}

#[test]
fn an_element_shows_only_where_its_lists_and_display_do() {
    let display = Rect::new(1000.0, 0.0, 800.0, 600.0);
    let row = Placed::new(Rect::new(1100.0, 90.0, 200.0, 40.0)).unwrap();
    let half = row.inside(Rect::new(1100.0, 110.0, 300.0, 200.0));
    let shot = half.in_shot(display, 2.0).unwrap();
    assert_eq!(shot.at, [400.0, 220.0, 400.0, 80.0]);
    assert_eq!(shot.shown, [400.0, 240.0, 400.0, 40.0]);
    let nothing = Rect::default();
    assert_eq!(half.inside(nothing), half, "a frame without an area");
    let below = row.inside(Rect::new(1100.0, 200.0, 300.0, 200.0));
    assert_eq!(below.in_shot(display, 2.0), None);
    let sliver = row.inside(Rect::new(1100.0, 129.0, 300.0, 200.0));
    assert_eq!(sliver.in_shot(display, 0.5), None, "one point shows");
    let line = Placed::new(Rect::new(1100.0, 90.0, 200.0, 1.0)).unwrap();
    assert!(line.in_shot(display, 1.0).is_some(), "it is no higher");
    assert_eq!(row.in_shot(Rect::new(0.0, 0.0, 800.0, 600.0), 2.0), None);
}
