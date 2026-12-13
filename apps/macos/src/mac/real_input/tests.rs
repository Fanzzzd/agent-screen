use super::buttons::{LEFT, OTHER, RIGHT, UserButtonState, event_button_slot};
use super::observer::{
    ObserverState, note_user_input, noted_here, now_us, observe_tap_event, observed_idle,
    observer_token_with, user_input_seq, vouched_check,
};
use super::{TAG, observer_user_idle, user_event};
use agent_screen_model::app_turn::What;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType, CGMouseButton};

#[test]
fn a_user_event_is_counted() {
    // Other tests note events too: the shared count only ever grows.
    let seq = user_input_seq();
    let here = noted_here();
    note_user_input();
    assert!(user_input_seq() > seq);
    assert_eq!(noted_here(), here + 1);
}

#[test]
fn user_event_counts_every_kind() {
    // A move changes no button and ends no grant, and still counts.
    for kind in [CGEventType::MouseMoved, CGEventType::KeyDown] {
        let seq = user_input_seq();
        let here = noted_here();
        user_event(kind);
        assert!(user_input_seq() > seq);
        assert_eq!(noted_here(), here + 1);
    }
}

#[test]
fn the_clock_never_reads_zero_and_never_goes_back() {
    let first = now_us();
    assert!(first >= 1);
    assert!(now_us() >= first);
}

#[test]
fn the_observer_reports_idle_only_while_it_watches() {
    assert_eq!(observed_idle(false, 1_000_000, 1_002_000), None);
    assert_eq!(observed_idle(true, 1_000_000, 1_002_000), Some(0.002));
    assert_eq!(observed_idle(true, 1_000_000, 4_000_000), Some(3.0));
    // Never negative, should the clock be read before the store.
    assert_eq!(observed_idle(true, 2_000_000, 1_000_000), Some(0.0));
    // The unit tests run no observer.
    note_user_input();
    assert_eq!(observer_user_idle(), None);
}

#[test]
fn a_new_observer_vouches_for_nothing_until_it_sees_an_event() {
    assert_eq!(observed_idle(true, 0, 9_000_000), None);
    assert_eq!(observed_idle(true, 8_999_000, 9_000_000), Some(0.001));
}

#[test]
fn observer_lifecycle_preserves_early_events_and_invalidates_tokens_across_outages() {
    let obs = ObserverState::new();
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);

    // First enable: an event delivered between `begin_enable` (before
    // `tap_enable`) and `publish_enabled` is NOT erased.
    let prep1 = obs.begin_enable();
    obs.record_input(1_000_000);
    assert!(obs.publish_enabled(prep1, true, 1_001_000));
    assert!(obs.watching());
    assert_eq!(obs.idle_at(1_005_000), Some(0.005));
    assert_eq!(obs.tapped_idle_at(0.001, 1_005_000), Some(0.005));
    let tok1 = obs.token().expect("watching has token");

    // Disable then recover: token strictly changes, so a borrow spanning
    // the outage cannot mistake the recovered tap for uninterrupted observation.
    obs.disable();
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);
    assert_eq!(obs.tapped_idle_at(5.0, 2_000_000), None);
    let prep2 = obs.begin_enable();
    // No event since recovery -> `idle_at` is None, while `tapped_idle_at`
    // bounds idle from below by time watched uninterrupted (safe even if
    // Agent Screen posts reset raw HID to 0).
    assert!(obs.publish_enabled(prep2, true, 2_000_000));
    assert_eq!(obs.idle_at(2_000_000), None);
    assert_eq!(obs.tapped_idle_at(0.0, 5_000_000), Some(3.0));
    assert_eq!(obs.tapped_idle_at(10.0, 5_000_000), Some(10.0));
    let tok2 = obs.token().expect("recovered has token");
    assert_ne!(tok1, tok2);

    // Concurrent disable between `begin_enable` and `publish_enabled`:
    // `publish_enabled` must fail and never clobber the disable.
    let prep3 = obs.begin_enable();
    obs.disable();
    assert!(!obs.publish_enabled(prep3, true, 5_100_000));
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);

    // `debug_down` cycle also invalidates the token and clears `last_us`.
    let prep4 = obs.begin_enable();
    obs.record_input(3_000_000);
    assert!(obs.publish_enabled(prep4, true, 3_001_000));
    let tok4 = obs.token().expect("live before debug_down");
    obs.set_debug_down(true, 3_050_000);
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);
    obs.set_debug_down(false, 3_100_000);
    assert!(obs.watching());
    assert_eq!(obs.idle_at(3_100_000), None);
    assert_eq!(obs.tapped_idle_at(0.0, 3_600_000), Some(0.5));
    let tok5 = obs.token().expect("live after debug_down clears");
    assert_ne!(tok4, tok5);

    // Live tap health check catches a tap macOS disabled even before a
    // stalled tap thread processes `TapDisabledByTimeout`.
    assert_eq!(observer_token_with(&obs, || true), Some(tok5));
    assert_eq!(observer_token_with(&obs, || false), None);
    // ... and ends the span there, so every cached check of it is void
    // before the tap's thread hears of the disable.
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 3_900_000));

    // Disable + recovery occurring during `tap_enabled()` changes the
    // epoch and must return None rather than a stale token.
    let tok_raced = observer_token_with(&obs, || {
        obs.disable();
        let prep = obs.begin_enable();
        assert!(obs.publish_enabled(prep, true, 4_000_000));
        true
    });
    assert_eq!(tok_raced, None);

    // A check that found the old span's tap off and finishes after a
    // recovery leaves the new span alone.
    let recovered = obs.token().expect("watching after recovery");
    let stale = observer_token_with(&obs, || {
        obs.disable();
        let prep = obs.begin_enable();
        assert!(obs.publish_enabled(prep, true, 4_100_000));
        false
    });
    assert_eq!(stale, None);
    assert!(obs.watching());
    assert_ne!(obs.token(), Some(recovered));
    let live = obs.token().expect("the recovered span stays");
    assert_eq!(observer_token_with(&obs, || true), Some(live));
}

#[test]
fn overlapping_checks_in_either_order_never_trust_a_tap_found_off() {
    use agent_screen_model::tap_health::{Check, Health};
    let obs = ObserverState::new();
    let health = std::sync::Mutex::new(Health::new());
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 1_000_000));
    let tok = obs.token().expect("watching");

    // Check 1 begins first but finds the tap off last; check 2 said
    // enabled in between. Check 1's answer is dropped as older, yet the
    // span it ended voids check 2's.
    health.lock().unwrap().record(
        2,
        Some(Check {
            token: tok,
            at_us: 1_100_000,
        }),
    );
    assert_eq!(observer_token_with(&obs, || false), None);
    health.lock().unwrap().record(1, None);
    assert_eq!(vouched_check(&obs, &health, 1_200_000), None);

    // The other order: the "off" answer lands first and stays.
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 2_000_000));
    let tok = obs.token().expect("watching again");
    assert_eq!(observer_token_with(&obs, || false), None);
    health.lock().unwrap().record(4, None);
    health.lock().unwrap().record(
        3,
        Some(Check {
            token: tok,
            at_us: 2_000_000,
        }),
    );
    assert_eq!(vouched_check(&obs, &health, 2_100_000), None);
}

#[test]
fn main_thread_trusts_a_recent_live_check_of_the_same_span() {
    use agent_screen_model::tap_health::{Check, Health, MAX_AGE_US};
    let obs = ObserverState::new();
    let health = std::sync::Mutex::new(Health::new());
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 1_000_000));
    let tok = obs.token().expect("watching");
    let vouched = |now| vouched_check(&obs, &health, now).map(|c| c.token);

    // No live check yet: not trusted.
    assert_eq!(vouched(1_000_000), None);

    // A live check that saw the tap enabled vouches until it ages out.
    let check = |token, at_us| Some(Check { token, at_us });
    health.lock().unwrap().record(1, check(tok, 1_000_000));
    assert_eq!(vouched(1_200_000), Some(tok));
    assert_eq!(vouched(1_000_001 + MAX_AGE_US), None);

    // A later check found the tap off; an earlier one finishing after it
    // doesn't bring the trust back.
    health.lock().unwrap().record(3, None);
    health.lock().unwrap().record(2, check(tok, 1_100_000));
    assert_eq!(vouched(1_200_000), None);

    // An outage after the check moves the token: the old check is void,
    // even once the tap is back and the check is still young.
    health.lock().unwrap().record(4, check(tok, 1_250_000));
    obs.disable();
    assert_eq!(vouched(1_300_000), None);
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 1_400_000));
    assert_eq!(vouched(1_400_000), None);

    // So is a debug outage.
    let tok2 = obs.token().expect("watching again");
    health.lock().unwrap().record(5, check(tok2, 1_500_000));
    assert_eq!(vouched(1_500_000), Some(tok2));
    obs.set_debug_down(true, 1_600_000);
    assert_eq!(vouched(1_600_000), None);
    obs.set_debug_down(false, 1_700_000);
    assert_eq!(vouched(1_700_000), None);
}

#[test]
fn observer_ignores_agent_screen_and_hold_replay_tags() {
    for tag in [
        TAG,
        crate::mac::key_hold::TAG,
        crate::mac::key_hold::replay_tag(7),
        crate::mac::key_hold::replay_tag(u64::MAX),
        crate::mac::armed_hold::TAG,
    ] {
        let here = noted_here();
        observe_tap_event(CGEventType::KeyDown, tag);
        assert_eq!(
            noted_here(),
            here,
            "tag {tag:#x} must not count as fresh user input"
        );
    }
    let here = noted_here();
    observe_tap_event(CGEventType::KeyDown, 0);
    assert_eq!(noted_here(), here + 1, "untagged user event must count");
}

#[test]
fn timestamped_user_buttons_ignore_older_out_of_order_events() {
    let state = UserButtonState::new();
    // Newer swallowed LeftDown (slot 0, ts = 200) runs before an older
    // passed LeftUp (slot 0, ts = 100) delivered asynchronously on the
    // ListenOnly thread: the older Up must NOT clear the held Left bit.
    state.on_delivered_at(0, true, 200);
    assert_eq!(state.snapshot().delivered, LEFT);
    state.on_delivered_at(0, false, 100);
    assert_eq!(state.snapshot().delivered, LEFT);

    // A newer LeftUp (ts = 300) clears it, and an older LeftDown (ts = 250)
    // cannot re-set it.
    state.on_delivered_at(0, false, 300);
    assert_eq!(state.snapshot().delivered, 0);
    state.on_delivered_at(0, true, 250);
    assert_eq!(state.snapshot().delivered, 0);

    // Middle (slot 2) and auxiliary button 4 (slot 3) track independently:
    // releasing button 4 cannot clear a held middle press, and button 4's
    // newer timestamp cannot discard a delayed middle transition.
    state.on_delivered_at(2, true, 400);
    state.on_delivered_at(3, true, 410);
    state.on_delivered_at(3, false, 420);
    assert_eq!(state.snapshot().delivered, OTHER);
    state.on_delivered_at(2, false, 405);
    assert_eq!(state.snapshot().delivered, 0);

    // Held/replayed/clear_held + CGEvent button-number extraction operate
    // on the exact auxiliary slot (button 4 held -> replayed -> delivered up
    // via observer or key_hold replay clears OTHER completely).
    state.on_held(1, true);
    assert_eq!(state.snapshot().held, RIGHT);
    state.clear_held();
    assert_eq!(state.snapshot().held, 0);
    let down_ev = CGEvent::new_mouse_event(
        None,
        CGEventType::OtherMouseDown,
        CGPoint::new(0.0, 0.0),
        CGMouseButton(4),
    )
    .expect("aux down CGEvent");
    CGEvent::set_integer_value_field(Some(&down_ev), CGEventField::MouseEventButtonNumber, 4);
    let up_ev = CGEvent::new_mouse_event(
        None,
        CGEventType::OtherMouseUp,
        CGPoint::new(0.0, 0.0),
        CGMouseButton(4),
    )
    .expect("aux up CGEvent");
    CGEvent::set_integer_value_field(Some(&up_ev), CGEventField::MouseEventButtonNumber, 4);
    let (down4, slot4) = event_button_slot(&down_ev).expect("aux down slot");
    let (up4, slot4_up) = event_button_slot(&up_ev).expect("aux up slot");
    assert_eq!((down4, up4, slot4, slot4_up), (true, false, 4, 4));
    state.on_held(slot4, down4);
    assert_eq!(state.snapshot().held, OTHER);
    state.on_replayed(slot4, down4);
    assert_eq!(state.snapshot().held, 0);
    assert_eq!(state.snapshot().delivered, OTHER);
    state.on_delivered_at(slot4_up, up4, 500);
    assert_eq!(state.snapshot().delivered, 0);
    assert_eq!(state.snapshot().held, 0);
}

#[test]
fn a_loan_fences_only_its_own_process() {
    use crate::mac::app_turn::hold;
    let loan = hold(102_001, 1, What::Loan).unwrap();
    assert!(hold(102_002, 2, What::Keys).is_ok());
    drop(loan);
    assert!(hold(102_001, 2, What::Keys).is_ok());
}
