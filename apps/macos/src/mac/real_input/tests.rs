use super::abort::{alone, send_due};
use super::buttons::{LEFT, OTHER, RIGHT, UserButtonState, event_button_slot};
use super::observer::{
    ObserverState, activity_here, note_user_activity, note_user_input, noted_here, now_us,
    observe_tap_event, observed_idle, observer_token_with, user_activity_seq, user_input_seq,
    vouched_check,
};
use super::{ObserverToken, TAG, UserStill, observer_user_idle, user_event};
use agent_screen_model::app_turn::What;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType, CGMouseButton};
use std::cell::Cell;

#[test]
fn a_release_leaves_a_button_the_user_holds() {
    for (slot, button) in [(0, LEFT), (1, RIGHT), (2, OTHER)] {
        let state = UserButtonState::new();
        let due = || state.snapshot().should_release_synthetic(button);
        let to_app = || Some((42, (1.0, 2.0)));
        let presses = || state.on_delivered_at(slot, true, None);
        let sent = Cell::new(0);
        let send = || sent.set(sent.get() + 1);

        // The user presses it while the release waits for its last checks.
        let waits = |send: &dyn Fn()| {
            presses();
            send();
            true
        };
        assert!(!send_due(due, send, waits));
        assert_eq!(sent.get(), 0);
        state.on_delivered_at(slot, false, None);
        let blocks = || {
            presses();
            to_app()
        };
        assert_eq!(alone(blocks, || false, due), None);
        state.on_delivered_at(slot, false, None);
        let blocks = || {
            presses();
            false
        };
        assert_eq!(alone(to_app, blocks, due), None);

        state.on_delivered_at(slot, false, None);
        assert_eq!(alone(to_app, || false, due), to_app());
        let goes = |send: &dyn Fn()| {
            send();
            true
        };
        assert!(send_due(due, send, goes));
        assert!(!send_due(due, send, |_| false));
        assert_eq!(sent.get(), 1);
    }
}

#[test]
fn only_an_allowed_app_gets_a_release_of_its_own() {
    let at = (1.0, 2.0);
    let to = |app, secure| alone(|| app, || secure, || true);
    assert_eq!(to(Some((42, at)), false), Some((42, at)));
    assert_eq!(to(Some((42, at)), true), None);
    assert_eq!(to(None, false), None);
    assert_eq!(to(Some((0, at)), false), None);
}

#[test]
fn user_event_counts_every_kind() {
    let _g = crate::mac::armed_hold::TEST_LOCK.lock();
    // Other tests note events too: the shared count only ever grows.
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
fn observer_loss_during_activation_is_not_reported_as_user_input() {
    use super::turn::interruption_for;
    use agent_screen_model::pointer_turn::PointerTurn;

    let observer = ObserverState::new();
    assert!(observer.publish_enabled(observer.begin_enable(), true, 1_000_000));
    let mut turn = PointerTurn::default();
    let grant = turn.save((0.0, 0.0)).expect("available pointer");
    turn.arm(grant);
    assert_eq!(interruption_for(&turn, observer.watching()), None);

    // Between the focus writes, observer_disabled first disables the tap
    // and then marks the turn touched. Neither step proves a user event.
    observer.disable();
    let lost = Some("the input observer stopped watching");
    assert_eq!(interruption_for(&turn, observer.watching()), lost);
    assert!(turn.touch());
    assert_eq!(interruption_for(&turn, observer.watching()), lost);
    assert_eq!(
        interruption_for(&turn, true),
        Some("the user moved the mouse or pressed a key")
    );

    // The unit test process has no live observer. Exercise the same guard
    // come_forward runs even when grant cancellation has already arrived.
    assert_eq!(
        super::gestures::check_input(Err("the loan was cancelled")).err(),
        lost
    );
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
}

#[test]
fn a_disable_between_begin_enable_and_publish_is_never_clobbered() {
    let obs = ObserverState::new();
    // Concurrent disable between `begin_enable` and `publish_enabled`:
    // `publish_enabled` must fail and never clobber the disable.
    let prep3 = obs.begin_enable();
    obs.disable();
    assert!(!obs.publish_enabled(prep3, true, 5_100_000));
    assert!(!obs.watching());
    assert_eq!(obs.token(), None);
}

#[test]
fn debug_down_and_live_tap_health_invalidate_the_token() {
    let obs = ObserverState::new();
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

    // Disable + recovery occurring during `tap_enabled()` changes the
    // epoch and must return None rather than a stale token.
    // The last event seen outlives every outage and enable (#505).
    assert_eq!(obs.seen_idle_at(3_500_000), Some(0.5));
    obs.disable();
    assert_eq!(obs.seen_idle_at(4_000_000), Some(1.0));
    let prep5 = obs.begin_enable();
    assert!(obs.publish_enabled(prep5, true, 4_000_000));
    assert_eq!(obs.seen_idle_at(4_000_000), Some(1.0));

    let tok_raced = observer_token_with(&obs, || {
        obs.disable();
        let prep = obs.begin_enable();
        assert!(obs.publish_enabled(prep, true, 4_000_000));
        true
    });
    assert_eq!(tok_raced, None);
}

#[test]
fn the_tidy_trusts_a_recent_live_check_of_the_same_span() {
    use agent_screen_model::tap_health::{Check, Health, MAX_AGE_US};
    let obs = ObserverState::new();
    let health = parking_lot::Mutex::new(Health::new());
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 1_000_000));
    let tok = obs.token().expect("watching");
    let vouched = |now| vouched_check(&obs, &health, now).map(|c| c.token);
    let check = |token, at_us| Some(Check { token, at_us });

    // No live check yet: not trusted.
    assert_eq!(vouched(1_000_000), None);

    // A live check that saw the tap enabled vouches until it ages out.
    health.lock().record(1, check(tok, 1_000_000));
    assert_eq!(vouched(1_200_000), Some(tok));
    assert_eq!(vouched(1_000_001 + MAX_AGE_US), None);

    // A later check found the tap off; an earlier one finishing after it
    // doesn't bring the trust back.
    health.lock().record(3, None);
    health.lock().record(2, check(tok, 1_100_000));
    assert_eq!(vouched(1_200_000), None);

    // An outage after the check moves the token: the old check is void,
    // even once the tap is back and the check is still young.
    health.lock().record(4, check(tok, 1_250_000));
    obs.disable();
    assert_eq!(vouched(1_300_000), None);
    let prep = obs.begin_enable();
    assert!(obs.publish_enabled(prep, true, 1_400_000));
    assert_eq!(vouched(1_400_000), None);

    // So is a debug outage.
    let tok2 = obs.token().expect("watching again");
    health.lock().record(5, check(tok2, 1_500_000));
    assert_eq!(vouched(1_500_000), Some(tok2));
    obs.set_debug_down(true, 1_600_000);
    assert_eq!(vouched(1_600_000), None);
    obs.set_debug_down(false, 1_700_000);
    assert_eq!(vouched(1_700_000), None);
}

#[test]
fn observer_ignores_agent_screen_and_hold_replay_tags() {
    let _g = crate::mac::armed_hold::TEST_LOCK.lock();
    for tag in [
        TAG,
        crate::mac::key_hold::TAG,
        crate::mac::key_hold::replay_tag(7),
        crate::mac::key_hold::replay_tag(u64::MAX),
        0x4153_4156_0000_0001,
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
fn physical_release_after_a_posted_press_uses_decoded_button_order() {
    use crate::mac::clock::{Stamp, event_uptime_ns};
    let now = Stamp(std::time::Duration::from_secs(101));
    let stamp = |raw| Some(event_uptime_ns(raw, now, (125, 3)).unwrap());
    let buttons = UserButtonState::new();
    let posted = stamp(99_990_000_000);
    let physical = stamp(2_400_000_000);
    buttons.on_delivered_at(0, true, posted);
    assert_eq!(buttons.snapshot().delivered, LEFT);
    buttons.on_delivered_at(0, false, physical);
    assert_eq!(buttons.snapshot().delivered, 0);
    buttons.on_replayed(0, true, posted);
    assert_eq!(buttons.snapshot().delivered, 0);
    buttons.on_delivered_at(0, true, stamp(100_010_000_000));
    buttons.on_replayed(0, false, physical);
    assert_eq!(buttons.snapshot().delivered, LEFT);
    buttons.on_delivered_at(0, false, stamp(2_400_480_000));
    assert_eq!(buttons.snapshot().delivered, 0);
}

#[test]
fn timestamped_user_buttons_ignore_older_out_of_order_events() {
    let t = |ns| {
        Some(crate::mac::clock::Stamp(std::time::Duration::from_nanos(
            ns,
        )))
    };
    let state = UserButtonState::new();
    // Newer swallowed LeftDown (slot 0, ts = 200) runs before an older
    // passed LeftUp (slot 0, ts = 100) delivered asynchronously on the
    // ListenOnly thread: the older Up must NOT clear the held Left bit.
    state.on_delivered_at(0, true, t(200));
    assert_eq!(state.snapshot().delivered, LEFT);
    state.on_delivered_at(0, false, t(100));
    assert_eq!(state.snapshot().delivered, LEFT);

    state.on_replayed(0, false, t(150));
    assert_eq!(state.snapshot().delivered, LEFT);

    // A newer LeftUp (ts = 300) clears it, and an older LeftDown (ts = 250)
    // cannot re-set it.
    state.on_delivered_at(0, false, t(300));
    assert_eq!(state.snapshot().delivered, 0);
    state.on_delivered_at(0, true, t(250));
    assert_eq!(state.snapshot().delivered, 0);

    // Middle (slot 2) and auxiliary button 4 (slot 3) track independently:
    // releasing button 4 cannot clear a held middle press, and button 4's
    // newer timestamp cannot discard a delayed middle transition.
    state.on_delivered_at(2, true, t(400));
    state.on_delivered_at(3, true, t(410));
    state.on_delivered_at(3, false, t(420));
    assert_eq!(state.snapshot().delivered, OTHER);
    state.on_delivered_at(2, false, t(405));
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
    state.on_replayed(slot4, down4, t(450));
    assert_eq!(state.snapshot().held, 0);
    assert_eq!(state.snapshot().delivered, OTHER);
    state.on_delivered_at(slot4_up, up4, t(500));
    assert_eq!(state.snapshot().delivered, 0);
    assert_eq!(state.snapshot().held, 0);
}

#[test]
fn stillness_ends_with_input_an_outage_or_an_emergency_unlock() {
    let token = ObserverToken::for_test(3);
    let still = UserStill {
        token: Some(token),
        input_seq: 10,
        activity_seq: 20,
        emergency_seq: 2,
    };
    let holds = |token, input, activity, emergency| {
        still.holds_with(|| token, || input, || activity, || emergency)
    };
    assert!(holds(Some(token), 10, 20, 2));
    assert!(!holds(Some(token), 11, 20, 2), "the user touched something");
    assert!(
        !holds(Some(token), 10, 21, 2),
        "an input lock swallowed the user's input"
    );
    assert!(
        !holds(Some(ObserverToken::for_test(5)), 10, 20, 2),
        "the tap restarted"
    );
    assert!(!holds(None, 10, 20, 2), "the tap is down");
    assert!(!holds(Some(token), 10, 20, 3), "the user stopped the agent");
}

#[test]
fn input_an_input_lock_swallowed_ends_stillness_and_not_a_loan() {
    let noted = noted_here();
    let token = Some(ObserverToken::for_test(3));
    let still = UserStill {
        token,
        input_seq: 10,
        activity_seq: user_activity_seq(),
        emergency_seq: 2,
    };
    note_user_activity();
    assert!(!still.holds_with(|| token, || 10, user_activity_seq, || 2));
    assert_eq!(noted_here(), noted, "a loan reads only the unlocked input");
}

#[test]
fn unlocked_input_counts_as_activity() {
    let before = activity_here();
    note_user_input();
    assert_eq!(activity_here(), before + 1);
}

#[test]
fn stillness_never_holds_when_no_observer_watched_at_its_start() {
    let still = UserStill {
        token: None,
        input_seq: 10,
        activity_seq: 20,
        emergency_seq: 2,
    };
    assert!(!still.holds_with(|| None, || 10, || 20, || 2));
    assert!(!still.holds_with(|| Some(ObserverToken::for_test(3)), || 10, || 20, || 2));
}

#[test]
fn a_touch_during_the_live_tap_check_ends_stillness() {
    let token = ObserverToken::for_test(3);
    let still = UserStill {
        token: Some(token),
        input_seq: 10,
        activity_seq: 20,
        emergency_seq: 2,
    };
    let input = Cell::new(10);
    let during_check = || {
        input.set(11);
        Some(token)
    };
    assert!(!still.holds_with(during_check, || input.get(), || 20, || 2));
}

#[test]
fn a_loan_fences_only_its_own_process() {
    use crate::mac::app_turn::hold;
    let loan = hold(102_001, 1, What::Loan).unwrap();
    assert!(hold(102_002, 2, What::Keys).is_ok());
    drop(loan);
    assert!(hold(102_001, 2, What::Keys).is_ok());
}
