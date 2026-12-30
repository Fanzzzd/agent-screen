use super::*;
use std::sync::Barrier;

#[test]
#[ignore = "captures a small in-memory thumbnail of each user screen with Screen Recording granted"]
fn desktop_previews_match_active_user_screens() {
    let inventory = crate::mac::uc::read_inventory(&std::collections::HashMap::new());
    let expected: Vec<_> = inventory
        .ui_tiles()
        .iter()
        .filter(|tile| tile.active)
        .map(|tile| tile.display.id())
        .filter(|&id| crate::mac::cg::unit_twin(id).is_none())
        .collect();
    assert!(!expected.is_empty());
    let previews = desktop_previews(&inventory);
    assert!(!previews.change.reconfiguring);
    let ids: Vec<_> = previews.pictures.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, expected);
    assert!(
        previews
            .pictures
            .iter()
            .all(|(_, data)| data.starts_with(&[0xff, 0xd8]) && data.ends_with(&[0xff, 0xd9]))
    );
}

fn set(ids: &[u32]) -> HashSet<u32> {
    ids.iter().copied().collect()
}

#[test]
fn pictures_leave_out_the_bar_and_every_instances_glow_but_no_other_overlay() {
    const OTHER: i32 = 40;
    const OURS: i32 = 500;
    let area = Rect::new(-800., 100., 800., 600.);
    let mut frames = [
        (1, 24, Rect::new(-800., 100., 800., 25.), OTHER),
        (2, 25, Rect::new(-30., 102., 25., 22.), OTHER),
        (3, 25, area, OTHER),
        (4, 25, Rect::new(0., 100., 25., 22.), OTHER),
        (5, 0, Rect::new(-100., 100., 60., 30.), OTHER),
        (6, 1000, area, OURS),
        // Another instance's glow, another app's overlay, our Input Bar and
        // a glow on the next display.
        (7, 1000, area, OURS + 1),
        (8, 1000, area, OTHER),
        (9, 1001, Rect::new(-500., 600., 200., 44.), OURS),
        (10, 1000, Rect::new(0., 100., 800., 600.), OURS),
    ];
    let bar = |frames: &[WindowFrame]| bar_on(area, frames).collect::<HashSet<u32>>();
    assert_eq!(bar(&frames), set(&[1, 2]));
    assert_eq!(glow_on(area, &frames, |pid| pid >= OURS), set(&[6, 7]));
    frames[1].2.y += 40.;
    assert_eq!(bar(&frames), set(&[1]));
}

#[test]
fn content_cache_reuses_entry_when_ids_and_stamp_match() {
    let cache = ContentCache::new();
    let mut fetches = 0usize;
    let a = cache
        .get_or_fetch(
            Some(set(&[1, 2])),
            10,
            || unreachable!(),
            || -> Result<usize, ()> {
                fetches += 1;
                Ok(fetches)
            },
        )
        .unwrap();
    let b = cache
        .get_or_fetch(
            Some(set(&[1, 2])),
            10,
            || unreachable!(),
            || -> Result<usize, ()> {
                fetches += 1;
                Ok(fetches)
            },
        )
        .unwrap();
    assert_eq!(*a, 1);
    assert_eq!(*b, 1);
    assert_eq!(fetches, 1);

    // Changed window id set triggers refresh.
    let c = cache
        .get_or_fetch(
            Some(set(&[1, 2, 3])),
            10,
            || unreachable!(),
            || -> Result<usize, ()> {
                fetches += 1;
                Ok(fetches)
            },
        )
        .unwrap();
    assert_eq!(*c, 2);

    // Changed display stamp triggers refresh even when ids match.
    let d = cache
        .get_or_fetch(
            Some(set(&[1, 2, 3])),
            11,
            || unreachable!(),
            || -> Result<usize, ()> {
                fetches += 1;
                Ok(fetches)
            },
        )
        .unwrap();
    assert_eq!(*d, 3);
}

#[test]
fn content_cache_does_not_hold_lock_during_fetch_and_discards_stale_after_forget() {
    let cache = Arc::new(ContentCache::new());
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));

    let c1 = Arc::clone(&cache);
    let e1 = Arc::clone(&entered);
    let r1 = Arc::clone(&release);
    let slow = std::thread::spawn(move || {
        c1.get_or_fetch(
            Some(set(&[1])),
            1,
            || unreachable!(),
            || -> Result<&'static str, ()> {
                e1.wait();
                r1.wait();
                Ok("stale")
            },
        )
        .unwrap()
    });

    // Wait until `slow` is inside `fetch()`.
    entered.wait();
    // `forget()` and a newer fetch must complete immediately without blocking on `slow`.
    let start = Instant::now();
    cache.forget();
    let fresh = cache
        .get_or_fetch(
            Some(set(&[1])),
            1,
            || unreachable!(),
            || -> Result<&'static str, ()> { Ok("fresh") },
        )
        .unwrap();
    assert_eq!(*fresh, "fresh");
    assert!(start.elapsed() < Duration::from_millis(50));

    // Let `slow` finish; its stale result must not overwrite `"fresh"`.
    release.wait();
    assert_eq!(*slow.join().unwrap(), "stale");
    let after = cache
        .get_or_fetch(
            Some(set(&[1])),
            1,
            || unreachable!(),
            || -> Result<&'static str, ()> { Ok("unexpected") },
        )
        .unwrap();
    assert_eq!(*after, "fresh");
}

#[test]
fn frames_with_desktop_matches_on_screen_ids_set() {
    // Both query `OptionOnScreenOnly`, so their sets only differ if a
    // window opened or closed between the two calls.
    let from_frames: HashSet<u32> = super::super::cg::on_screen_frames_with_desktop()
        .into_iter()
        .map(|(id, ..)| id)
        .collect();
    let from_ids = super::super::cg::on_screen_ids();
    assert!(!from_frames.is_empty());
    assert!(!from_ids.is_empty());
    // Overlap should be nearly 100% (allowing at most transient window churn).
    let overlap = from_frames.intersection(&from_ids).count();
    assert!(
        overlap * 10 >= from_ids.len() * 8,
        "expected high overlap between on_screen_frames_with_desktop ({}) and on_screen_ids ({}), got {overlap}",
        from_frames.len(),
        from_ids.len()
    );
}

#[test]
fn png_encode_produces_png_magic_bytes_and_retina_scaling_clamps_cleanly() {
    let png = plain((8.0, 8.0), Format::Png).expect("encode PNG");
    assert_eq!(png.mime_type, "image/png");
    assert!(
        png.data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "expected PNG magic header, got {:?}",
        &png.data[..png.data.len().min(8)]
    );
    let jpg = plain((8.0, 8.0), Format::Jpeg).expect("encode JPEG");
    assert_eq!(jpg.mime_type, "image/jpeg");
    assert!(jpg.data.starts_with(&[0xFF, 0xD8]));

    assert_eq!(scaled_capture_dimensions((428.0, 930.0), 1.0), (428, 930));
    assert_eq!(scaled_capture_dimensions((428.0, 930.0), 2.0), (856, 1860));
    assert_eq!(scaled_capture_dimensions((428.0, 930.0), 0.0), (428, 930));
    assert_eq!(
        scaled_capture_dimensions((428.0, 930.0), f64::NAN),
        (428, 930)
    );
}
