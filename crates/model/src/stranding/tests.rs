use super::*;
use crate::claims::{Claims, Publication};
use DisplayRole::{Agent, Closet, User};

const GRACE: Duration = Duration::from_secs(3);

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect::new(x, y, w, h)
}

fn screen(id: u32, bounds: Rect, role: DisplayRole) -> Screen {
    Screen {
        id,
        serial: id,
        bounds,
        role,
    }
}

mod home;

/// The 0.1.54 incident: spares 733 to 737, the built-in back at 0,0.
fn incident() -> (Claims, Vec<Screen>) {
    let mut claims = Claims::new();
    for display in [733, 734, 735, 736, 737] {
        claims.add_display(display);
    }
    claims.claim(2028, 735);
    claims.claim(153_103, 736);
    claims.claim(166_832, 736);
    claims.claim(166_935, 736);
    claims.claim(170_000, 737);
    let screens = vec![
        screen(1, rect(0.0, 0.0, 1512.0, 982.0), User),
        screen(735, rect(5000.0, 0.0, 1280.0, 800.0), Agent),
        screen(736, rect(7000.0, 0.0, 1280.0, 800.0), Agent),
    ];
    (claims, screens)
}

/// The pid every window in these tests belongs to, unless one says.
const PID: i32 = 400;

/// `stranded` for windows Agent Screen holds none of.
fn strand(
    claims: &Claims,
    frames: impl Fn(u32) -> Option<Rect>,
    screens: &[Screen],
) -> Vec<Sighting> {
    stranded(
        claims,
        &Held::default(),
        |w| frames(w).map(|r| (PID, r)),
        screens,
    )
}

fn ids(sightings: &[Sighting]) -> Vec<u32> {
    sightings.iter().map(|&(w, _)| w).collect()
}

#[test]
fn windows_claimed_for_a_spare_but_back_on_the_built_in_are_stranded() {
    let (claims, screens) = incident();
    // 2028 is an agent's window on 735; 153103 and 166832 were given back
    // to spare 736 while it was main; 166935 is parked off screen; 737 is
    // offline, and its window's claim waits for it to come back or go.
    let frames = |window| match window {
        2028 => Some(rect(5100.0, 100.0, 800.0, 600.0)),
        153_103 => Some(rect(10.0, 30.0, 1400.0, 900.0)),
        166_832 => Some(rect(200.0, 100.0, 900.0, 700.0)),
        166_935 => Some(rect(-30_000.0, -30_000.0, 800.0, 600.0)),
        170_000 => Some(rect(100.0, 100.0, 800.0, 600.0)),
        _ => None,
    };
    assert_eq!(
        ids(&strand(&claims, frames, &screens)),
        vec![153_103, 166_832]
    );
    // Its frame unreadable, a window keeps its claim.
    assert!(strand(&claims, |_| None, &screens).is_empty());
}

#[test]
fn an_empty_or_broken_frame_is_no_frame() {
    // A list entry whose bounds didn't parse reads as a zero rect at 0,0,
    // the user's main display.
    assert_eq!(usable_frame(rect(0.0, 0.0, 0.0, 0.0)), None);
    assert_eq!(usable_frame(rect(10.0, 10.0, -5.0, 100.0)), None);
    assert_eq!(usable_frame(rect(f64::NAN, 0.0, 100.0, 100.0)), None);
    assert_eq!(usable_frame(rect(0.0, f64::INFINITY, 100.0, 100.0)), None);
    let frame = rect(10.0, 30.0, 1400.0, 900.0);
    assert_eq!(usable_frame(frame), Some(frame));
    let (claims, screens) = incident();
    let zero = |_| Some(rect(0.0, 0.0, 0.0, 0.0));
    assert!(strand(&claims, zero, &screens).is_empty());
}

#[test]
fn another_instances_agent_display_and_overlaps_are_no_users_screen() {
    let mut claims = Claims::new();
    claims.add_display(736);
    claims.claim(7, 736);
    claims.claim(8, 736);
    claims.claim(9, 736);
    let screens = [
        screen(1, rect(0.0, 0.0, 1512.0, 982.0), User),
        screen(736, rect(7000.0, 0.0, 1280.0, 800.0), Agent),
        // The e2e instance's display: unclaimed here, an Agent Display all
        // the same.
        screen(900, rect(9000.0, 0.0, 1280.0, 800.0), Agent),
        // A user display that overlaps the closet.
        screen(2, rect(12_000.0, 0.0, 1920.0, 1080.0), User),
        screen(3, rect(12_000.0, 0.0, 800.0, 600.0), Closet),
    ];
    let frames = |window| match window {
        7 => Some(rect(9100.0, 100.0, 800.0, 600.0)),
        8 => Some(rect(12_100.0, 100.0, 400.0, 300.0)),
        9 => Some(rect(13_000.0, 500.0, 400.0, 300.0)),
        _ => None,
    };
    // Only 9 is on the user's display alone.
    assert_eq!(ids(&strand(&claims, frames, &screens)), vec![9]);
    // A user display overlapping a claimed one: the claim stays.
    let overlap = [
        screen(1, rect(0.0, 0.0, 1512.0, 982.0), User),
        screen(736, rect(0.0, 0.0, 1280.0, 800.0), Agent),
    ];
    let at_origin = |_| Some(rect(100.0, 100.0, 400.0, 300.0));
    assert!(strand(&claims, at_origin, &overlap).is_empty());
}

#[test]
fn a_stranded_claim_goes_only_after_the_grace() {
    let start = crate::test_instant();
    let mut strandings = Strandings::new();
    assert!(
        strandings
            .due(1, &[(7, 1), (8, 2)], start, GRACE)
            .is_empty()
    );
    // 8 reached its Agent Display in between: it starts again.
    let second = start + Duration::from_secs(1);
    assert!(strandings.due(1, &[(7, 1)], second, GRACE).is_empty());
    let later = start + Duration::from_secs(4);
    assert_eq!(
        strandings.due(1, &[(7, 1), (8, 2)], later, GRACE),
        vec![(7, 1)]
    );
    assert!(strandings.due(1, &[(8, 2)], later, GRACE).is_empty());
    assert_eq!(
        strandings.due(1, &[(8, 2)], later + GRACE, GRACE),
        vec![(8, 2)]
    );
}

#[test]
fn a_claim_made_again_while_stranded_is_not_released() {
    let (mut claims, screens) = incident();
    let start = crate::test_instant();
    let on_built_in = |_| Some(rect(100.0, 100.0, 400.0, 300.0));
    let mut strandings = Strandings::new();
    let seen = strand(&claims, on_built_in, &screens);
    let first = seen
        .iter()
        .find(|s| s.0 == 153_103)
        .copied()
        .unwrap_or_default();
    assert!(strandings.due(1, &seen, start, GRACE).is_empty());
    // An agent claims it again for the same display, then for another one
    // (a transfer), each just before it moves it.
    claims.claim(153_103, 736);
    let same = claims.generation_of(153_103);
    assert_ne!(same, Some(first.1));
    let later = start + GRACE;
    let seen = strand(&claims, on_built_in, &screens);
    assert!(!ids(&strandings.due(1, &seen, later, GRACE)).contains(&153_103));
    claims.claim(153_103, 735);
    // Its frame was read before either claim: the release finds a newer
    // claim and leaves it.
    assert!(!claims.release_if(153_103, first.1));
    assert_eq!(claims.display_of(153_103), Some(735));
    let current = claims.generation_of(153_103).unwrap_or_default();
    assert!(claims.release_if(153_103, current));
    assert_eq!(claims.display_of(153_103), None);
}

#[test]
fn a_new_display_layout_starts_every_wait_again() {
    let start = crate::test_instant();
    let mut strandings = Strandings::new();
    assert!(strandings.due(1, &[(7, 1)], start, GRACE).is_empty());
    // The displays changed meanwhile, as a repark does: what was the
    // user's screen may be an Agent Display now.
    let later = start + GRACE;
    assert!(strandings.due(2, &[(7, 1)], later, GRACE).is_empty());
    assert_eq!(
        strandings.due(2, &[(7, 1)], later + GRACE, GRACE),
        vec![(7, 1)]
    );
    strandings.due(2, &[(8, 1)], later + GRACE, GRACE);
    strandings.reset();
    assert!(
        strandings
            .due(2, &[(8, 1)], later + GRACE + GRACE, GRACE)
            .is_empty()
    );
}

#[test]
fn a_failed_release_write_is_retried_with_no_change_after_it() {
    let (claims, _) = incident();
    let mut state = Publication::new();
    state
        .publish(
            false,
            |c| {
                *c = claims.clone();
                true
            },
            |_| Ok::<_, &str>(()),
        )
        .ok();
    assert!(!state.is_dirty());
    let generation = state.desired().generation_of(153_103).unwrap_or_default();
    assert!(
        state
            .publish(
                false,
                |c| c.release_if(153_103, generation),
                |_| Err("disk full")
            )
            .is_err()
    );
    // The desired claims lost it; the file still names it.
    assert_eq!(state.desired().display_of(153_103), None);
    assert_eq!(state.published().display_of(153_103), Some(736));
    assert!(state.is_dirty());
    // The next round changes nothing and still writes it.
    let mut file = String::new();
    state
        .retry(|c| {
            file = c.to_json();
            Ok::<_, &str>(())
        })
        .ok();
    assert!(!state.is_dirty());
    assert!(!file.contains("153103"));
    assert!(file.contains("166832"));
}

#[test]
fn a_move_that_ends_after_the_second_read_keeps_its_claim() {
    let (mut claims, screens) = incident();
    let start = crate::test_instant();
    let on_built_in = |_| Some(rect(100.0, 100.0, 400.0, 300.0));
    let mut strandings = Strandings::new();
    // First round: seen stranded.
    let seen = strand(&claims, on_built_in, &screens);
    assert!(strandings.due(1, &seen, start, GRACE).is_empty());
    // Second round, after the grace: the claims are read, then the frames,
    // while the window still sits on the built-in.
    let before = claims.clone();
    let seen = strand(&before, on_built_in, &screens);
    let due = strandings.due(1, &seen, start + GRACE, GRACE);
    let sighting = due.iter().find(|s| s.0 == 153_103).copied();
    assert!(sighting.is_some());
    let (window, generation) = sighting.unwrap_or_default();
    // An agent's move, waiting on an App Turn, begins and ends before the
    // release: the window is on its Agent Display now.
    claims.begin_move(window);
    claims.claim(window, 736);
    claims.end_move(window);
    assert!(!claims.release_if(window, generation));
    assert_eq!(claims.display_of(window), Some(736));
}

#[test]
fn a_window_moving_when_the_claims_are_read_is_not_stranded() {
    let (mut claims, screens) = incident();
    let on_built_in = |_| Some(rect(100.0, 100.0, 400.0, 300.0));
    claims.begin_move(153_103);
    let generation = claims.generation_of(153_103);
    let before = claims.clone();
    // Its frame still shows the built-in: the move hasn't landed.
    assert!(!ids(&strand(&before, on_built_in, &screens)).contains(&153_103));
    assert!(ids(&strand(&before, on_built_in, &screens)).contains(&166_832));
    // Its move ends: the claim is new, and a frame read meanwhile is stale.
    claims.end_move(153_103);
    assert!(!claims.is_moving(153_103));
    assert_ne!(claims.generation_of(153_103), generation);
    // Two moves at once: still moving until both end.
    claims.begin_move(7);
    claims.begin_move(7);
    claims.end_move(7);
    assert!(claims.is_moving(7));
    claims.end_move(7);
    assert!(!claims.is_moving(7));
}

#[test]
fn a_window_waiting_for_a_repark_keeps_its_claim_past_the_grace() {
    let (claims, screens) = incident();
    let start = crate::test_instant();
    // 2028 is recorded on 735; a layout change left it on the built-in,
    // and its repark retries at 1, 2, 4 and 8 s.
    let on_built_in = |_| Some((PID, rect(100.0, 100.0, 400.0, 300.0)));
    let held = Held {
        windows: [2028].into(),
        ..Held::default()
    };
    let mut strandings = Strandings::new();
    for secs in [0, 3, 7, 15] {
        let seen = stranded(&claims, &held, on_built_in, &screens);
        assert!(!ids(&seen).contains(&2028));
        let now = start + Duration::from_secs(secs);
        assert!(!ids(&strandings.due(1, &seen, now, GRACE)).contains(&2028));
    }
    // The user's windows next to it still heal.
    let seen = stranded(&claims, &held, on_built_in, &screens);
    assert!(ids(&seen).contains(&153_103));
}

#[test]
fn a_launch_inside_its_watch_holds_its_unrecorded_windows() {
    let (claims, screens) = incident();
    // App 77's launch is still inside its watch: its window 153103 is not
    // recorded yet, and keeps its claim.
    let held = Held {
        launching: [77].into(),
        ..Held::default()
    };
    let listed = |w| match w {
        153_103 => Some((77, rect(100.0, 100.0, 400.0, 300.0))),
        166_832 => Some((78, rect(100.0, 100.0, 400.0, 300.0))),
        _ => None,
    };
    assert_eq!(
        ids(&stranded(&claims, &held, listed, &screens)),
        vec![166_832]
    );
    assert!(held.holds(153_103, 77));
    assert!(!held.holds(153_103, 78));
}

#[test]
fn an_undecided_window_heals_once_its_display_is_in_review() {
    use crate::model::{EndReason, Origin, WindowTarget};
    let (claims, screens) = incident();
    let mut displays: Displays<()> = Displays::default();
    displays.add(736, "d736".into(), (1280.0, 800.0), None, ());
    if let Some(display) = displays.get_mut(736) {
        // The display started app 77. Its window 166935 is recorded there;
        // 153103 opened while neither side acted, so the catch claimed it
        // and left it undecided, recorded nowhere.
        display.started.insert(77);
        let recorded = WindowTarget {
            pid: 77,
            window_id: 166_935,
        };
        display.claim(recorded, Origin::Launched, None);
    }
    // The agent ended the display; the recorded window keeps it in Review.
    displays.end(736, EndReason::Finished);
    assert!(displays.get(736).is_some_and(|d| d.started.contains(&77)));
    // The launch's watch is over, and macOS moved both windows back to the
    // built-in display.
    let held = Held::of(&displays);
    let listed = |w| match w {
        153_103 | 166_935 => Some((77, rect(100.0, 100.0, 400.0, 300.0))),
        _ => None,
    };
    let seen = stranded(&claims, &held, listed, &screens);
    assert_eq!(ids(&seen), vec![153_103]);
    let start = crate::test_instant();
    let mut strandings = Strandings::new();
    strandings.due(1, &seen, start, GRACE);
    assert_eq!(
        ids(&strandings.due(1, &seen, start + GRACE, GRACE)),
        vec![153_103]
    );
}

#[test]
fn a_claim_published_before_a_delayed_write_keeps_it_past_the_grace() {
    let (mut claims, screens) = incident();
    let start = crate::test_instant();
    // A Handover's launcher path: the move registers, then the claim is
    // published, then the write waits on an App Turn for 15 s while the
    // window still shows on the built-in.
    claims.begin_move(2028);
    claims.claim(2028, 736);
    let on_built_in = |_| Some(rect(100.0, 100.0, 400.0, 300.0));
    let mut strandings = Strandings::new();
    for secs in [0, 3, 7, 15] {
        let seen = strand(&claims, on_built_in, &screens);
        assert!(!ids(&seen).contains(&2028));
        let now = start + Duration::from_secs(secs);
        assert!(!ids(&strandings.due(1, &seen, now, GRACE)).contains(&2028));
    }
    // The write lands it on 736: still claimed, no longer stranded.
    claims.end_move(2028);
    let on_736 = |_| Some(rect(7100.0, 100.0, 400.0, 300.0));
    assert!(!ids(&strand(&claims, on_736, &screens)).contains(&2028));
    assert_eq!(claims.display_of(2028), Some(736));
}

#[test]
fn held_reads_records_and_the_transit_display_from_real_displays() {
    use crate::model::{Origin, WindowTarget};
    use crate::transit::InTransit;
    let (claims, screens) = incident();
    let mut displays: Displays<()> = Displays::default();
    displays.add(736, "d736".into(), (1280.0, 800.0), None, ());
    if let Some(display) = displays.get_mut(736) {
        display.claim(
            WindowTarget {
                pid: PID,
                window_id: 2028,
            },
            Origin::Launched,
            None,
        );
    }
    displays.transit.arrive(
        736,
        InTransit {
            target: WindowTarget {
                pid: PID,
                window_id: 153_103,
            },
            home: None,
            from_label: "d735".into(),
            since_ms: 0,
        },
    );
    let on_built_in = |_| Some((PID, rect(100.0, 100.0, 400.0, 300.0)));
    let start = crate::test_instant();
    let mut strandings = Strandings::new();
    // Recorded and in transit: both keep their claims past the grace.
    let held = Held::of(&displays);
    for secs in [0, 3, 7] {
        let seen = stranded(&claims, &held, on_built_in, &screens);
        let now = start + Duration::from_secs(secs);
        let due = ids(&strandings.due(1, &seen, now, GRACE));
        assert!(!due.contains(&2028));
        assert!(!due.contains(&153_103));
    }
    // It leaves the Transit Display, and no record holds it: it heals.
    displays.transit.leave(153_103);
    let held = Held::of(&displays);
    let seen = stranded(&claims, &held, on_built_in, &screens);
    assert!(ids(&seen).contains(&153_103));
    assert!(!ids(&seen).contains(&2028));
    let later = start + Duration::from_secs(10);
    strandings.due(1, &seen, later, GRACE);
    let due = ids(&strandings.due(1, &seen, later + GRACE, GRACE));
    assert!(due.contains(&153_103));
}

#[test]
fn a_recorded_window_that_left_after_real_input_keeps_its_claim_past_the_grace() {
    use crate::model::{Origin, WindowTarget};
    let (claims, screens) = incident();
    let mut displays: Displays<()> = Displays::default();
    displays.add(735, "d735".into(), (1280.0, 800.0), None, ());
    let target = WindowTarget {
        pid: PID,
        window_id: 2028,
    };
    displays.claim_on(735, target, Origin::Launched, None);
    let on_built_in = |_| Some((PID, rect(100.0, 100.0, 400.0, 300.0)));
    let start = crate::test_instant();
    let mut strandings = Strandings::new();
    for (secs, left) in [(0, false), (4, false), (8, true), (12, true)] {
        displays.mark_left_on(735, 2028, left);
        let seen = stranded(&claims, &Held::of(&displays), on_built_in, &screens);
        let now = start + Duration::from_secs(secs);
        let due = ids(&strandings.due(1, &seen, now, GRACE));
        assert!(!due.contains(&2028), "at {secs} s, left {left}");
    }
}

/// Where `return_to` sends a window, by display.
#[derive(Debug, PartialEq)]
enum To {
    Home(u32),
    Placed(u32),
    Stay,
}

fn returns(placement: Placement, main: u32, screens: &[Screen]) -> To {
    match return_to(placement, main, screens) {
        Return::Home { frame, screen } => {
            assert!(matches!(placement, Placement::Restore { frame: asked, .. } if asked == frame));
            To::Home(screen.id)
        }
        Return::Placed { frame, screen } => {
            assert!(
                screens
                    .iter()
                    .filter(|s| s.bounds.contains(frame.mid()))
                    .all(|s| s.role == User),
                "a placed frame's middle is the user's alone"
            );
            To::Placed(screen.id)
        }
        Return::Stay => To::Stay,
    }
}

/// A centered window, near nothing.
fn centered() -> Placement {
    Placement::Centered {
        size: (800.0, 600.0),
        near: None,
    }
}

/// A window to restore, its middle at `x`, `y`.
fn restore_at(screen: Screen, x: f64, y: f64) -> Placement {
    let frame = rect(x - 200.0, y - 150.0, 400.0, 300.0);
    Placement::Restore {
        frame,
        display: home_display(frame, &[screen], |_| None),
    }
}

#[test]
fn a_give_back_skips_an_agent_display_that_became_main() {
    let built_in = rect(0.0, 0.0, 1512.0, 982.0);
    let external = rect(1512.0, 0.0, 1920.0, 1080.0);
    let spare = rect(5000.0, 0.0, 1280.0, 800.0);
    // The built-in is main.
    let both = [screen(1, built_in, User), screen(736, spare, Agent)];
    assert_eq!(returns(centered(), 1, &both), To::Placed(1));
    // The lid closed: spare 736 is main and no user display is active.
    let spares = [screen(736, rect(0.0, 0.0, 1280.0, 800.0), Agent)];
    assert_eq!(returns(centered(), 736, &spares), To::Stay);
    assert_eq!(returns(centered(), 736, &[]), To::Stay);
    // An external monitor stayed: it takes the window.
    let with_external = [
        screen(736, rect(0.0, 0.0, 1280.0, 800.0), Agent),
        screen(2, external, User),
    ];
    assert_eq!(returns(centered(), 736, &with_external), To::Placed(2));
    // A user display that is main wins over an earlier one in the list.
    let users = [screen(2, external, User), screen(1, built_in, User)];
    assert_eq!(returns(centered(), 1, &users), To::Placed(1));
}

#[test]
fn an_agent_display_main_and_a_closet_on_the_first_user_display() {
    let first = rect(0.0, 0.0, 1512.0, 982.0);
    let second = rect(1512.0, 0.0, 1920.0, 1080.0);
    let main_spare = screen(736, rect(-1280.0, 0.0, 1280.0, 800.0), Agent);
    let closet = screen(3, rect(500.0, 300.0, 800.0, 600.0), Closet);
    let screens = [
        main_spare,
        screen(1, first, User),
        closet,
        screen(2, second, User),
    ];
    // The first user display's middle is on the closet: the second takes it.
    assert_eq!(returns(centered(), 736, &screens), To::Placed(2));
    // None clear: the window stays.
    let none_clear = [main_spare, screen(1, first, User), closet];
    assert_eq!(returns(centered(), 736, &none_clear), To::Stay);
}

#[test]
fn a_return_goes_where_the_window_came_from_while_that_is_clear() {
    let built_in = rect(0.0, 0.0, 1512.0, 982.0);
    let external = rect(1512.0, 0.0, 1920.0, 1080.0);
    let users = [screen(1, built_in, User), screen(2, external, User)];
    let came_from = restore_at(users[1], 2000.0, 500.0);
    assert_eq!(returns(came_from, 1, &users), To::Home(2));
    // A spare sits where the built-in was: its point is no user's place.
    let spare_at_origin = [
        screen(736, rect(0.0, 0.0, 1280.0, 800.0), Agent),
        screen(2, external, User),
    ];
    assert_eq!(
        returns(restore_at(users[0], 100.0, 100.0), 736, &spare_at_origin),
        To::Placed(2)
    );
    // The closet covers the point and the external's middle: the main
    // display takes it.
    let closet = [
        screen(1, built_in, User),
        screen(3, rect(1800.0, 300.0, 800.0, 600.0), Closet),
        screen(2, external, User),
    ];
    assert_eq!(returns(came_from, 1, &closet), To::Placed(1));
    // The built-in is main but the closet covers its middle: the external.
    let covered = [
        screen(1, built_in, User),
        screen(3, rect(0.0, 0.0, 800.0, 600.0), Closet),
        screen(2, external, User),
    ];
    assert_eq!(
        returns(restore_at(users[0], 100.0, 100.0), 1, &covered),
        To::Placed(2)
    );
}

#[test]
fn a_resized_display_is_centered_on_only_while_its_new_middle_is_clear() {
    // A catch noted the built-in's middle; the built-in has since grown,
    // and the closet covers its new middle but not the old one.
    let noted = Placement::Centered {
        size: (800.0, 600.0),
        near: Some((756.0, 491.0)),
    };
    let grown = screen(1, rect(0.0, 0.0, 3024.0, 1964.0), User);
    let closet = screen(3, rect(1300.0, 800.0, 500.0, 400.0), Closet);
    let external = screen(2, rect(3024.0, 0.0, 1920.0, 1080.0), User);
    assert_eq!(returns(noted, 1, &[grown, closet, external]), To::Placed(2));
    assert_eq!(returns(noted, 1, &[grown, closet]), To::Stay);
    // Clear again, the grown display takes it, centered on its middle.
    assert_eq!(
        return_to(noted, 1, &[grown, external]),
        Return::Placed {
            frame: rect(1112.0, 682.0, 800.0, 600.0),
            screen: grown
        }
    );
}

#[test]
fn a_closet_on_the_home_point_but_not_the_displays_middle_centers() {
    let built_in = screen(1, rect(0.0, 0.0, 1512.0, 982.0), User);
    let closet = screen(3, rect(0.0, 0.0, 400.0, 300.0), Closet);
    // The frame's middle is on the closet: never Home, centered instead.
    assert_eq!(
        return_to(restore_at(built_in, 100.0, 100.0), 1, &[built_in, closet]),
        Return::Placed {
            frame: rect(556.0, 341.0, 400.0, 300.0),
            screen: built_in
        }
    );
}

#[test]
fn a_prompt_below_the_top_is_checked_where_it_lands() {
    // A 600-point display whose middle is clear, a 580-point prompt that
    // the 40-point inset pushes down to a middle at y=330, and the closet
    // from y=320: the prompt would land on the closet.
    let built_in = screen(1, rect(0.0, 0.0, 800.0, 600.0), User);
    let closet = screen(3, rect(0.0, 320.0, 800.0, 280.0), Closet);
    let prompt = Placement::BelowTop {
        size: (400.0, 580.0),
        inset: 40.0,
    };
    assert_eq!(returns(prompt, 1, &[built_in, closet]), To::Stay);
    // Another user display is clear where the prompt lands: it goes there.
    let external = screen(2, rect(800.0, 0.0, 1920.0, 1080.0), User);
    assert_eq!(
        return_to(prompt, 1, &[built_in, closet, external]),
        Return::Placed {
            frame: rect(1560.0, 250.0, 400.0, 580.0),
            screen: external
        }
    );
    // With no closet the inset holds on the built-in.
    assert_eq!(
        return_to(prompt, 1, &[built_in]),
        Return::Placed {
            frame: rect(200.0, 40.0, 400.0, 580.0),
            screen: built_in
        }
    );
}

#[test]
fn a_window_list_entry_without_a_frame_takes_the_accessibility_size() {
    let listed = rect(100.0, 100.0, 640.0, 480.0);
    assert_eq!(
        window_size(Some(listed), || Some((1.0, 1.0))),
        (640.0, 480.0)
    );
    // Missing or zero bounds: Accessibility's size, which can move it.
    assert_eq!(window_size(None, || Some((700.0, 500.0))), (700.0, 500.0));
    let zero = rect(0.0, 0.0, 0.0, 0.0);
    assert_eq!(
        window_size(Some(zero), || Some((700.0, 500.0))),
        (700.0, 500.0)
    );
    // Neither gives one: the default.
    assert_eq!(window_size(Some(zero), || None), DEFAULT_SIZE);
    assert_eq!(window_size(None, || Some((0.0, 0.0))), DEFAULT_SIZE);
}

#[test]
fn a_return_cut_short_after_its_first_write_landed() {
    // The return's first write put the window at its frame on the
    // built-in; a reconfiguration then cancelled the size and second
    // position writes. A spare appeared elsewhere meanwhile.
    let built_in = screen(1, rect(0.0, 0.0, 1512.0, 982.0), User);
    let spare = screen(736, rect(1512.0, 0.0, 1280.0, 800.0), Agent);
    let at = Some(rect(356.0, 241.0, 800.0, 500.0));
    assert!(landed(at, &[built_in, spare]));
    // Still on the spare, or under the closet, or unreadable: not back.
    assert!(!landed(
        Some(rect(1700.0, 100.0, 800.0, 500.0)),
        &[built_in, spare]
    ));
    let closet = screen(3, rect(500.0, 300.0, 600.0, 400.0), Closet);
    assert!(!landed(at, &[built_in, closet]));
    assert!(!landed(None, &[built_in]));
    assert!(!landed(Some(rect(0.0, 0.0, 0.0, 0.0)), &[built_in]));
}

#[test]
fn an_interrupted_return_lands_once_an_overlapping_layout_settles() {
    let at = Some(rect(356.0, 241.0, 800.0, 500.0));
    let built_in = screen(1, rect(0.0, 0.0, 1512.0, 982.0), User);
    // For a moment a spare overlaps the built-in where the window is; the
    // retry sees the built-in clear.
    let overlapping = [built_in, screen(736, rect(0.0, 0.0, 1280.0, 800.0), Agent)];
    let settled = [
        built_in,
        screen(736, rect(1512.0, 0.0, 1280.0, 800.0), Agent),
    ];
    let layouts = [&overlapping[..], &settled[..]];
    let read = core::cell::Cell::new(0);
    let landed_now = || landed(at, layouts[read.get().min(1)]);
    let clock = core::cell::Cell::new(0);
    let now = || clock.get();
    let wait = || {
        read.set(read.get() + 1);
        clock.set(clock.get() + 50);
    };
    assert!(!landed(at, &overlapping));
    assert!(landed_within(landed_now, now, 500, wait));
    assert_eq!(read.get(), 1, "released on the first retry");
    // With no budget, as on the main thread, it asks once and never waits.
    let waited = core::cell::Cell::new(false);
    assert!(!landed_within(
        || landed(at, &overlapping),
        || 0,
        0,
        || waited.set(true)
    ));
    assert!(!waited.get());
    // Still overlapped at the deadline: not landed, and the claim stays.
    let clock = core::cell::Cell::new(0);
    let always = || landed(at, &overlapping);
    assert!(!landed_within(
        always,
        || clock.get(),
        500,
        || clock.set(clock.get() + 50)
    ));
}
