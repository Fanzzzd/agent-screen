use super::*;
use Sight::{Away, DisplaysChanging, Gone, Home, Takeover};

/// Runs a watch as the app does: wait, look, step, until it ends. Returns
/// each step and the time of its look.
fn run(policy: Policy, mut sight: impl FnMut(usize) -> (Sight, bool)) -> Vec<(u128, Step)> {
    let mut watch = Watch::new(policy);
    let mut at = Duration::ZERO;
    let mut steps = Vec::new();
    while let Some(wait) = watch.next_look() {
        at += wait;
        let (seen, still) = sight(steps.len());
        let step = watch.step(seen, still);
        steps.push((at.as_millis(), step));
        assert!(steps.len() < 200, "the watch never ends");
        if matches!(step, Step::End(_)) {
            break;
        }
    }
    steps
}

fn put_backs(steps: &[(u128, Step)]) -> Vec<u128> {
    steps
        .iter()
        .filter(|(_, step)| *step == Step::PutBack)
        .map(|&(at, _)| at)
        .collect()
}

fn end(steps: &[(u128, Step)]) -> Option<(u128, Step)> {
    steps.last().copied()
}

#[test]
fn a_placement_looks_twelve_times_from_a_quarter_second_on() {
    let steps = run(Policy::Placement, |_| (Home, true));
    let looks: Vec<_> = steps.iter().map(|&(at, _)| at).collect();
    assert_eq!(looks, (1..=12).map(|n| n * 250).collect::<Vec<_>>());
    assert!(put_backs(&steps).is_empty());
}

#[test]
fn a_placement_puts_the_window_back_every_time_it_leaves() {
    let steps = run(Policy::Placement, |_| (Away, true));
    assert_eq!(put_backs(&steps).len(), 12);
}

#[test]
fn a_placement_ignores_the_users_input() {
    let steps = run(Policy::Placement, |_| (Away, false));
    assert_eq!(put_backs(&steps).len(), 12);
}

#[test]
fn a_placement_waits_a_takeover_out_and_resumes() {
    let steps = run(Policy::Placement, |n| {
        (if n < 3 { Takeover } else { Away }, true)
    });
    assert_eq!(put_backs(&steps).first(), Some(&1000));
    assert_eq!(steps.len(), 12);
}

#[test]
fn a_placement_ends_when_the_window_is_not_ours() {
    let steps = run(Policy::Placement, |n| {
        (if n < 2 { Home } else { Gone }, true)
    });
    assert_eq!(end(&steps), Some((750, Step::End(End::NotOurs))));
}

#[test]
fn a_placement_spends_no_look_while_displays_change() {
    let steps = run(Policy::Placement, |n| {
        (if n < 10 { DisplaysChanging } else { Home }, true)
    });
    assert_eq!(steps.len(), 22);
    assert!(put_backs(&steps).is_empty());
}

#[test]
fn a_placement_gives_up_after_ten_seconds_of_changing_displays() {
    let steps = run(Policy::Placement, |_| (DisplaysChanging, true));
    assert_eq!(end(&steps).map(|(at, _)| at), Some(10_000));
    assert!(put_backs(&steps).is_empty());
}

#[test]
fn real_input_looks_at_once_and_for_three_seconds() {
    let steps = run(Policy::RealInput, |_| (Home, true));
    let looks: Vec<_> = steps.iter().map(|&(at, _)| at).collect();
    assert_eq!(looks, (0..=12).map(|n| n * 250).collect::<Vec<_>>());
    assert_eq!(end(&steps), Some((3000, Step::End(End::Settled))));
    assert_eq!(REAL_INPUT_WATCH.as_millis(), 3000);
}

#[test]
fn a_window_that_snaps_off_after_a_click_goes_back_at_once() {
    let steps = run(Policy::RealInput, |n| {
        (if n == 0 { Away } else { Home }, true)
    });
    assert_eq!(steps[0], (0, Step::PutBack));
    assert_eq!(end(&steps), Some((3000, Step::End(End::Settled))));
}

#[test]
fn a_third_escape_leaves_the_window_where_it_went() {
    let steps = run(Policy::RealInput, |_| (Away, true));
    assert_eq!(
        steps,
        [
            (0, Step::PutBack),
            (250, Step::PutBack),
            (500, Step::End(End::KeepsLeaving)),
        ]
    );
}

#[test]
fn the_users_touch_ends_a_real_input_watch_wherever_the_window_is() {
    for sight in [Home, Away, DisplaysChanging] {
        let steps = run(Policy::RealInput, |n| {
            if n < 2 { (Home, true) } else { (sight, false) }
        });
        assert_eq!(
            end(&steps),
            Some((500, Step::End(End::UserActed))),
            "{sight:?}"
        );
        assert!(put_backs(&steps).is_empty());
    }
}

#[test]
fn a_takeover_ends_a_real_input_watch() {
    let steps = run(Policy::RealInput, |n| {
        (if n == 0 { Takeover } else { Away }, true)
    });
    assert_eq!(steps, [(0, Step::End(End::Takeover))]);
}

#[test]
fn a_window_taken_back_is_not_ours_even_when_the_user_acted() {
    let steps = run(Policy::RealInput, |_| (Gone, false));
    assert_eq!(steps, [(0, Step::End(End::NotOurs))]);
}

#[test]
fn changing_displays_never_extend_a_real_input_watch() {
    let steps = run(Policy::RealInput, |n| {
        (if n < 8 { DisplaysChanging } else { Away }, true)
    });
    assert_eq!(put_backs(&steps), [2000, 2250]);
    for changing in [4, 8, 200] {
        let steps = run(Policy::RealInput, |n| {
            (if n < changing { DisplaysChanging } else { Home }, true)
        });
        assert_eq!(end(&steps), Some((3000, Step::End(End::Settled))));
        assert!(put_backs(&steps).is_empty());
    }
}

#[test]
fn a_window_that_leaves_after_changing_displays_used_up_the_watch_stays() {
    let steps = run(Policy::RealInput, |n| {
        (if n < 13 { DisplaysChanging } else { Away }, true)
    });
    assert!(put_backs(&steps).is_empty());
}

#[test]
fn a_watch_stays_over_after_its_end() {
    let mut watch = Watch::new(Policy::RealInput);
    assert_eq!(watch.step(Away, false), Step::End(End::UserActed));
    assert_eq!(watch.next_look(), None);
    assert_eq!(watch.step(Away, true), Step::End(End::UserActed));
}

#[test]
fn a_manager_that_files_the_window_where_it_landed_moved_it() {
    let built_in = Some("Built-in Retina Display");
    assert_eq!(
        mover(ManagedOn::Monitor("Built-in Retina Display"), built_in),
        Mover::WindowManager
    );
    assert_eq!(
        mover(ManagedOn::Monitor("Agent Screen 1"), built_in),
        Mover::AppLikely
    );
    assert_eq!(mover(ManagedOn::Nowhere, built_in), Mover::AppLikely);
}

#[test]
fn an_unreadable_manager_or_landing_names_no_mover() {
    assert_eq!(
        mover(ManagedOn::Unreadable, Some("Built-in Retina Display")),
        Mover::Unknown
    );
    assert_eq!(mover(ManagedOn::Monitor("Studio"), None), Mover::Unknown);
    assert_eq!(mover(ManagedOn::Nowhere, None), Mover::Unknown);
}
