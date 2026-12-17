use super::*;
use Action::{Drop, Pass};
use Edge::{Down, Repeat, Up};

const USER: i32 = 50;
const APP: i32 = 100;
const ID: Generation = (APP, ArmGen(1));
const K: Key = Key {
    code: 30,
    modifier: false,
};
const MOD: Key = Key {
    code: 55,
    modifier: true,
};
type State = TopState<u16>;

fn ctx() -> Context {
    Context {
        now: Duration::from_secs(1),
        epoch: Some((3, 0)),
        front: Some(USER),
        previous: APP,
        activations: 10,
        user_acted: 4,
    }
}
fn returned() -> Context {
    Context {
        activations: 12,
        ..ctx()
    }
}
fn watch() -> Watch {
    Watch {
        id: ID,
        existed: Arc::new(vec![5, 10]),
        armed_at: ctx().now,
        user_acted: 4,
        epoch: (3, 0),
        user: USER,
        window: 2,
        activations: 10,
        source: "abc".into(),
        role: None,
    }
}
fn armed() -> State {
    let mut s = State::default();
    assert_eq!(s.phase(), Phase::Idle);
    assert!(s.arm(watch(), ctx()));
    assert_eq!(s.phase(), Phase::Armed);
    s
}
fn holding() -> State {
    let mut s = armed();
    s.register_worker(ID);
    s.activated(ID, USER, ctx());
    assert_eq!(s.phase(), Phase::Holding);
    s
}
fn drain(s: &mut State, ok: bool) {
    s.give_back_ended(ID);
    assert_eq!(s.phase(), Phase::Verifying);
    s.verified(ID.1, ok);
    assert_eq!(s.phase() == Phase::Draining, ok);
}
fn post(s: &mut State) -> Option<(u32, u16)> {
    s.next_post(returned(), |e| Some(*e))
}
fn accept(s: &mut State, edge: Edge, value: u16) {
    let (seq, event) = post(s).unwrap();
    assert_eq!(event, value);
    assert_eq!(s.echo(seq, USER, edge, returned()), Pass);
    s.complete(seq, ctx().now);
}

#[test]
fn mouse_press_is_atomic_across_preemption_with_no_timeout() {
    let mut s = armed();
    assert_eq!(s.mouse(Mouse::Down(2, 13), APP, ctx()), Drop);
    assert_eq!(s.phase(), Phase::Holding);
    assert_eq!(s.mouse(Mouse::Scroll, APP, ctx()), Drop);
    assert_eq!(s.mouse(Mouse::Scroll, USER, ctx()), Pass);
    assert_eq!(s.mouse(Mouse::Drag(0), APP, ctx()), Pass);
    assert_eq!(s.mouse(Mouse::Up(0), APP, ctx()), Pass);
    s.abort("loan");
    s.expire(Duration::from_secs(1000));
    assert_eq!(s.phase(), Phase::Tail);
    assert_eq!(s.mouse(Mouse::Drag(2), USER, ctx()), Drop);
    assert_eq!(s.mouse(Mouse::Up(2), 0, ctx()), Drop);
    assert_eq!(s.phase(), Phase::Idle);
    assert!(s.releases.is_empty());
}

#[test]
fn intentional_unknown_and_changed_targets_pass() {
    for mut s in [armed(), holding()] {
        assert_eq!(s.mouse(Mouse::Down(1, 10), APP, ctx()), Pass);
        assert!(s.user_switched(ID));
        assert_eq!(s.phase(), Phase::Idle);
    }
    for (pid, window) in [(APP, 0), (0, 10), (13, 14)] {
        let mut s = holding();
        assert_eq!(s.mouse(Mouse::Down(1, window), pid, ctx()), Pass);
        assert!(s.user_switched(ID));
    }
    let mut s = armed();
    assert_eq!(
        s.mouse(
            Mouse::Down(0, 13),
            APP,
            Context {
                user_acted: 5,
                ..ctx()
            }
        ),
        Pass
    );
    let mut s = armed();
    assert!(s.arm(
        Watch {
            id: (APP, ArmGen(2)),
            existed: Arc::new(vec![13]),
            ..watch()
        },
        ctx()
    ));
    assert_eq!(s.mouse(Mouse::Down(0, 13), APP, ctx()), Pass);
}

#[test]
fn fresh_buttons_clear_stale_suppression() {
    let mut s = holding();
    assert_eq!(s.mouse(Mouse::Down(0, 15), APP, ctx()), Drop);
    s.abort("loan");
    assert_eq!(s.mouse(Mouse::Down(0, 1), USER, ctx()), Pass);
    assert_eq!(s.mouse(Mouse::Up(0), USER, ctx()), Pass);
}

#[test]
fn user_click_discards_keys_and_repeats_until_physical_up() {
    let mut s = holding();
    assert_eq!(s.key(K, Down, APP, 1, ctx()), Drop);
    assert_eq!(s.mouse(Mouse::Down(0, 2), USER, ctx()), Pass);
    assert_eq!(s.phase(), Phase::Tail);
    assert!(!s.user_switched(ID));
    let fresh = Key {
        code: 22,
        modifier: false,
    };
    assert_eq!(s.key(fresh, Down, USER, 5, ctx()), Pass);
    assert_eq!(s.key(fresh, Up, USER, 6, ctx()), Pass);
    s.give_back_ended(ID);
    assert_eq!(post(&mut s), None);
    s.expire(Duration::from_secs(1000));
    assert_eq!(s.key(K, Repeat, USER, 2, ctx()), Drop);
    assert_eq!(s.key(K, Up, APP, 3, ctx()), Drop);
    assert_eq!(s.phase(), Phase::Idle);
}

#[test]
fn queued_releases_never_overtake_the_press_or_delete_a_new_press() {
    for k in [K, MOD] {
        let mut s = holding();
        s.key(k, Down, APP, 1, ctx());
        s.give_back_ended(ID);
        s.key(k, Up, USER, 2, returned());
        s.verified(ID.1, true);
        let (seq, _) = post(&mut s).unwrap();
        s.key(k, Down, USER, 3, returned());
        assert!(post(&mut s).is_none());
        assert_eq!(s.echo(seq, USER, Down, returned()), Pass);
        s.abort("loan");
        s.complete(seq, ctx().now);
        assert_eq!(post(&mut s), None);
        assert!(matches!(
            s.releases.as_slice(),
            [Release::Route(Some(USER), 2)]
        ));
        assert_eq!(s.suppressed.len(), 1);
        assert_eq!(s.key(k, Up, USER, 4, ctx()), Drop);
        assert_eq!(s.phase(), Phase::Idle);
    }
}

#[test]
fn successful_drain_is_fifo_and_a_changed_destination_gets_no_up() {
    let mut s = holding();
    for (edge, n) in [(Down, 1), (Repeat, 2), (Up, 3), (Down, 4)] {
        s.key(K, edge, APP, n, ctx());
    }
    drain(&mut s, true);
    s.key(K, Up, USER, 5, returned());
    for (edge, n) in [(Down, 1), (Repeat, 2), (Up, 3), (Down, 4)] {
        accept(&mut s, edge, n);
    }
    let (seq, _) = post(&mut s).unwrap();
    assert_eq!(s.echo(seq, APP, Up, returned()), Drop);
    s.complete(seq, ctx().now);
    assert_eq!(post(&mut s), None);
    assert!(matches!(
        s.releases.as_slice(),
        [Release::Route(Some(USER), 5)]
    ));
    assert_eq!(s.phase(), Phase::Idle);
}

#[test]
fn rejected_press_and_its_release_are_never_delivered() {
    for target in [0, APP, 449] {
        let mut s = holding();
        s.key(K, Down, APP, 1, ctx());
        s.key(K, Up, APP, 2, ctx());
        drain(&mut s, true);
        let (seq, _) = post(&mut s).unwrap();
        assert_eq!(s.echo(seq, target, Down, returned()), Drop);
        s.complete(seq, ctx().now);
        assert_eq!(post(&mut s), None);
        assert!(s.releases.is_empty());
        assert_eq!(s.phase(), Phase::Idle);
    }
}

#[test]
fn pending_press_is_quarantined_on_timeout_click_observer_change_deadline_or_preemption() {
    for reason in 0..5 {
        let mut s = holding();
        s.key(K, Down, APP, 1, ctx());
        drain(&mut s, true);
        let (seq, _) = post(&mut s).unwrap();
        s.key(K, Up, USER, 2, returned());
        s.key(K, Down, USER, 3, returned());
        match reason {
            0 => {}
            1 => {
                s.mouse(Mouse::Down(0, 2), USER, returned());
            }
            2 => s.abort("observer lost"),
            3 => {
                assert!(s.expire(ctx().now + MAX_HOLD));
            }
            _ => s.abort("preempted"),
        }
        s.complete(seq, ctx().now);
        assert_eq!(post(&mut s), None);
        assert_eq!(s.quarantined[0].buffered_up, Some(2));
        assert_eq!(s.suppressed.len(), 1);
        assert_eq!(s.echo(seq, USER, Down, returned()), Drop);
        assert!(s.releases.is_empty());
        assert_eq!(s.key(K, Up, USER, 4, ctx()), Drop);
        assert_eq!(s.phase(), Phase::Idle);
    }
}

#[test]
fn tap_death_flushes_only_releases_while_pending_or_quarantined() {
    for pending in [true, false] {
        let mut s = holding();
        s.key(K, Down, APP, 1, ctx());
        s.key(MOD, Down, APP, 2, ctx());
        drain(&mut s, true);
        accept(&mut s, Down, 1);
        let (seq, _) = post(&mut s).unwrap();
        s.key(MOD, Up, USER, 3, returned());
        if !pending {
            s.complete(seq, ctx().now);
            post(&mut s);
        }
        s.tap_died(ctx().now);
        assert_eq!(s.phase(), Phase::Idle);
        assert_eq!(s.tail_counts(), [0; 6]);
        assert!(matches!(
            s.releases.as_slice(),
            [Release::Synthesize(USER, K), Release::Route(None, 3)]
        ));
        assert_eq!(s.echo(seq, USER, Down, returned()), Drop);
    }
}

#[test]
fn expired_quarantine_never_expires_suppression() {
    let mut s = holding();
    s.key(K, Down, APP, 1, ctx());
    drain(&mut s, true);
    let (seq, _) = post(&mut s).unwrap();
    s.complete(seq, ctx().now);
    post(&mut s);
    s.expire(ctx().now + QUARANTINE);
    assert!(s.quarantined.is_empty());
    assert_eq!(s.phase(), Phase::Tail);
    assert_eq!(s.key(K, Repeat, USER, 2, ctx()), Drop);
    assert_eq!(s.key(K, Down, USER, 3, ctx()), Pass);
    assert_eq!(s.phase(), Phase::Idle);
}

#[test]
fn cancel_intent_survives_hid_and_carbon_ordering() {
    for registered in [true, false] {
        for mut s in [armed(), holding()] {
            let consume = registered || s.phase() == Phase::Holding;
            s.shortcut(Shortcut::Stop, true, registered, ctx().now);
            assert!(s.user_switched(ID));
            assert_eq!(
                s.shortcut(Shortcut::Stop, false, registered, ctx().now),
                if consume { Action::Stop } else { Pass }
            );
            assert_eq!(s.phase(), Phase::Idle);
        }
    }
    let mut s = holding();
    s.shortcut(Shortcut::Stop, true, true, ctx().now);
    s.expire(ctx().now + Duration::from_millis(100));
    assert_eq!(s.phase(), Phase::Idle);
    for code in [48, 49] {
        assert_eq!(shortcut(code, FLAG_COMMAND), Some(Shortcut::Switch));
    }
    assert!(shortcut(49, FLAG_COMMAND | FLAG_CONTROL).is_none());
}

#[test]
fn workers_keep_cancelled_generations_until_their_last_owner_ends() {
    let mut s = armed();
    for g in 1..=200 {
        s.register_worker((APP, ArmGen(g)));
    }
    s.shortcut(Shortcut::Switch, true, false, ctx().now);
    s.expire(Duration::from_secs(1000));
    assert!(s.user_switched(ID));
    s.give_back_ended(ID);
    assert!(!s.user_switched(ID));
    assert!(s.user_switched((APP, ArmGen(2))));
    let mut s = armed();
    let next = (APP, ArmGen(2));
    s.arm(
        Watch {
            id: next,
            existed: Arc::new(vec![5, 10, 20]),
            ..watch()
        },
        ctx(),
    );
    s.give_back_ended(ID);
    s.activated(next, USER, ctx());
    assert_eq!(s.phase(), Phase::Holding);
}

#[test]
fn fail_closed_on_mismatches_and_expiry() {
    for context in [
        Context {
            epoch: None,
            ..ctx()
        },
        Context {
            front: Some(22),
            ..ctx()
        },
        Context {
            activations: 14,
            ..ctx()
        },
    ] {
        let mut s = armed();
        assert_eq!(s.key(K, Down, APP, 1, context), Pass);
        assert_eq!(s.phase(), Phase::Armed);
    }
    let mut s = armed();
    s.key(K, Down, 21, 1, ctx());
    s.activated(ID, USER, ctx());
    assert_eq!(s.phase(), Phase::Idle);
    let mut s = armed();
    s.expire(ctx().now + ARMED_FOR);
    assert_eq!(s.phase(), Phase::Idle);
    let mut s = holding();
    s.key(K, Down, APP, 1, ctx());
    s.expire(ctx().now + MAX_HOLD);
    assert_eq!(s.phase(), Phase::Tail);
}

#[test]
fn pre_hold_and_confirmed_releases_follow_the_original_process() {
    for key in [K, MOD] {
        let mut s = armed();
        assert_eq!(s.key(key, Down, USER, 1, ctx()), Pass);
        s.activated(ID, USER, ctx());
        assert_eq!(s.key(key, Up, APP, 2, ctx()), Drop);
        s.key(key, Down, APP, 3, ctx());
        drain(&mut s, true);
        accept(&mut s, Down, 3);
        post(&mut s);
        assert_eq!(s.key(key, Up, APP, 4, ctx()), Drop);
        assert!(matches!(
            s.releases.as_slice(),
            [Release::Route(Some(USER), 2), Release::Route(Some(USER), 4)]
        ));
    }
}

#[test]
fn failed_verification_and_overflow_preserve_single_press_per_code() {
    let mut s = holding();
    for n in 0..10 {
        s.key(K, Down, APP, n, ctx());
    }
    drain(&mut s, false);
    assert!(post(&mut s).is_none());
    assert_eq!(s.suppressed.len(), 1);
    let mut s = holding();
    for n in 0..=MAX_EVENTS {
        assert_eq!(s.key(K, Down, APP, u16::try_from(n).unwrap(), ctx()), Drop);
    }
    assert_eq!(s.phase(), Phase::Tail);
    assert_eq!(s.suppressed.len(), 1);
}

#[test]
fn verification_checks_the_entire_focus_path() {
    let role = ("AXTextArea".into(), Some("editor".into()));
    let w = Watch {
        role: Some(role.clone()),
        ..watch()
    };
    let matches = |ctx, focused, window, role, source| {
        w.verify_keys(ctx, Some(USER), focused, window, role, source)
            .is_ok()
    };
    assert!(matches(
        returned(),
        Some(USER),
        Some(2),
        Some(&role),
        Some("abc")
    ));
    assert!(!matches(
        returned(),
        Some(449),
        Some(2),
        Some(&role),
        Some("abc")
    ));
    assert!(!matches(
        returned(),
        Some(USER),
        Some(3),
        Some(&role),
        Some("abc")
    ));
    assert!(!matches(returned(), Some(USER), Some(2), None, Some("abc")));
    assert!(!matches(
        returned(),
        Some(USER),
        Some(2),
        Some(&role),
        Some("def")
    ));
    for context in [
        Context {
            previous: 449,
            ..returned()
        },
        Context {
            activations: 14,
            ..returned()
        },
        Context {
            epoch: Some((5, 0)),
            ..returned()
        },
    ] {
        assert!(!matches(
            context,
            Some(USER),
            Some(2),
            Some(&role),
            Some("abc")
        ));
    }
}

#[test]
fn failed_verification_cannot_retire_the_next_generation() {
    let mut s = holding();
    let next = (APP, ArmGen(2));
    assert!(s.arm(
        Watch {
            id: next,
            ..watch()
        },
        ctx()
    ));
    drain(&mut s, false);
    assert!(post(&mut s).is_none());
    assert_eq!(s.phase(), Phase::Armed);
    s.activated(next, USER, ctx());
    assert_eq!(s.phase(), Phase::Holding);
}

#[test]
fn post_close_pre_hold_release_and_late_stale_echo() {
    let mut s = armed();
    s.key(K, Down, USER, 1, ctx());
    s.activated(ID, USER, ctx());
    s.give_back_ended(ID);
    assert_eq!(s.key(K, Up, USER, 2, returned()), Drop);
    s.verified(ID.1, false);
    assert_eq!(post(&mut s), None);
    assert!(matches!(
        s.releases.as_slice(),
        [Release::Route(Some(USER), 2)]
    ));
    assert_eq!(s.echo(7, USER, Down, returned()), Drop);
    assert_eq!(s.echo(7, USER, Up, returned()), Pass);
}

#[test]
fn event_trigger_and_epoch_loss_between_post_and_echo() {
    for key in [K, MOD] {
        let mut s = armed();
        assert_eq!(s.key(key, Down, APP, 1, ctx()), Drop);
        assert_eq!(s.phase(), Phase::Holding);
        drain(&mut s, true);
        let (seq, _) = post(&mut s).unwrap();
        let changed = Context {
            epoch: Some((9, 0)),
            ..returned()
        };
        assert_eq!(s.echo(seq, USER, Down, changed), Drop);
        s.complete(seq, changed.now);
        assert!(post(&mut s).is_none());
        assert_eq!(s.key(key, Up, USER, 2, changed), Drop);
    }
}

#[test]
fn delayed_return_can_wait_only_through_the_expected_activation() {
    let mut s = holding();
    s.give_back_ended(ID);
    let app = Context {
        activations: 11,
        front: Some(APP),
        previous: USER,
        ..ctx()
    };
    assert!(s.can_wait_for_return(app));
    assert!(!s.can_send(app));
    assert!(s.can_send(returned()));
    assert!(!s.can_wait_for_return(Context {
        activations: 13,
        ..returned()
    }));
    assert!(!s.can_wait_for_return(Context {
        epoch: Some((3, 1)),
        ..app
    }));
    assert!(!s.can_wait_for_return(Context {
        now: ctx().now + MAX_HOLD,
        ..app
    }));
}

#[test]
fn rapid_presses_reuse_only_an_unchanged_recent_watch() {
    let mut s = armed();
    let recent = Context {
        now: ctx().now + Duration::from_millis(99),
        ..ctx()
    };
    assert!(s.reusable(APP, &[5, 10], recent));
    assert!(!s.arm(
        Watch {
            id: (APP, ArmGen(2)),
            ..watch()
        },
        recent
    ));
    assert_eq!(s.stats.armed, 1);
    assert!(!s.reusable(APP, &[5, 10, 11], recent));
    for changed in [
        Context {
            epoch: Some((5, 0)),
            ..recent
        },
        Context {
            user_acted: 5,
            ..recent
        },
        Context {
            front: Some(8),
            ..recent
        },
        Context {
            activations: 11,
            ..recent
        },
        Context {
            now: ctx().now + Duration::from_millis(100),
            ..recent
        },
    ] {
        assert!(!s.reusable(APP, &[5, 10], changed));
    }
    for n in 2..=30 {
        assert!(s.arm(
            Watch {
                id: (APP, ArmGen(n)),
                existed: Arc::new(vec![u32::try_from(n).unwrap()]),
                ..watch()
            },
            recent
        ));
    }
    assert_eq!(s.watches.len(), 16);
    assert_eq!(s.watches[0].id, (APP, ArmGen(15)));
    s.activated((APP, ArmGen(30)), USER, recent);
    assert!(!s.reusable(APP, &[30], recent));
}

#[test]
fn preemption_during_verification_stops_capture_immediately() {
    let mut s = holding();
    s.key(K, Down, APP, 1, ctx());
    s.give_back_ended(ID);
    assert!(s.verifying(ID.1));
    s.abort("preempted");
    assert_eq!(s.phase(), Phase::Tail);
    s.verified(ID.1, true);
    assert_eq!(s.key(MOD, Down, USER, 2, ctx()), Pass);
    assert_eq!(s.key(K, Up, USER, 3, ctx()), Drop);
    assert_eq!(s.phase(), Phase::Idle);
}

#[test]
fn new_user_press_passes_while_aborted_echo_is_pending() {
    let mut s = holding();
    s.key(K, Down, APP, 1, ctx());
    drain(&mut s, true);
    let (seq, _) = post(&mut s).unwrap();
    s.mouse(Mouse::Down(0, 2), USER, returned());
    assert_eq!(s.key(MOD, Down, USER, 2, returned()), Pass);
    assert_eq!(s.key(MOD, Up, USER, 3, returned()), Pass);
    assert_eq!(s.key(K, Repeat, USER, 4, returned()), Drop);
    assert_eq!(s.key(K, Up, USER, 5, returned()), Drop);
    s.complete(seq, ctx().now);
    assert_eq!(s.quarantined[0].buffered_up, Some(5));
    assert!(s.releases.is_empty());
}

#[test]
fn late_echo_cannot_end_physical_suppression() {
    let mut s = holding();
    s.key(K, Down, APP, 1, ctx());
    drain(&mut s, true);
    let (seq, _) = post(&mut s).unwrap();
    s.complete(seq, ctx().now);
    assert_eq!(s.echo(seq, USER, Down, returned()), Drop);
    assert_eq!(s.phase(), Phase::Tail);
    assert_eq!(s.key(K, Repeat, USER, 2, returned()), Drop);
    assert_eq!(s.key(K, Up, USER, 3, returned()), Drop);
    assert_eq!(s.phase(), Phase::Idle);
}

#[test]
fn repeats_follow_the_original_press() {
    let mut s = holding();
    assert_eq!(s.key(K, Repeat, APP, 1, ctx()), Drop);
    assert_eq!(s.key(K, Repeat, USER, 2, ctx()), Pass);
    assert_eq!(s.stats.held, 0);
    s.key(K, Down, APP, 3, ctx());
    drain(&mut s, true);
    accept(&mut s, Down, 3);
    assert_eq!(post(&mut s), None);
    assert_eq!(s.key(K, Repeat, APP, 4, ctx()), Drop);
    assert_eq!(s.key(K, Repeat, USER, 5, ctx()), Pass);
    assert_eq!(s.key(K, Up, USER, 6, ctx()), Pass);
}

#[test]
fn expiry_signals_queued_releases_without_another_event() {
    let mut s = armed();
    s.key(K, Down, USER, 1, ctx());
    s.activated(ID, USER, ctx());
    s.give_back_ended(ID);
    s.key(K, Up, APP, 2, ctx());
    assert!(!s.expire(ctx().now));
    assert!(s.expire(ctx().now + MAX_HOLD));
    assert!(matches!(
        s.releases.as_slice(),
        [Release::Route(Some(USER), 2)]
    ));
    assert!(!s.expire(ctx().now + MAX_HOLD));
}

#[test]
fn cancellation_survives_watch_expiry_before_worker_registration() {
    let mut s = armed();
    let late = Context {
        now: (ctx().now + ARMED_FOR)
            .checked_sub(Duration::from_millis(1))
            .unwrap(),
        ..ctx()
    };
    s.key(K, Down, APP, 1, late);
    assert!(s.expire(late.now + Duration::from_millis(1)));
    assert_eq!(s.phase(), Phase::Holding);
    s.cancel("user switched");
    s.expire(late.now + Duration::from_millis(2));
    assert!(s.user_switched(ID));
    s.register_worker(ID);
    s.expire(late.now + MAX_HOLD);
    assert!(s.user_switched(ID));
    s.give_back_ended(ID);
    assert!(!s.user_switched(ID));
}

#[test]
fn ending_a_hold_clears_older_watches_for_the_same_app_and_keeps_newer() {
    let at = |ms| Context {
        now: ctx().now + Duration::from_millis(ms),
        ..ctx()
    };
    let w = |g, ms| Watch {
        id: (APP, ArmGen(g)),
        armed_at: at(ms).now,
        ..watch()
    };
    for (by_click, with_newer) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut s = State::default();
        assert!(s.arm(w(1, 0), at(0)) && s.arm(w(2, 150), at(150)));
        assert_eq!(s.key(K, Down, APP, 1, at(150)), Drop);
        if with_newer {
            assert!(s.arm(w(3, 300), at(300)));
        }
        if by_click {
            assert_eq!(s.mouse(Mouse::Down(0, 77), USER, at(310)), Pass);
        } else {
            assert!(s.expire(at(150).now + MAX_HOLD));
        }
        assert_eq!(s.key(K, Up, APP, 2, at(350)), Drop);
        if with_newer {
            assert_eq!(s.phase(), Phase::Armed);
            assert_eq!(s.key(K, Down, APP, 3, at(360)), Drop);
            s.give_back_ended((APP, ArmGen(3)));
            assert_eq!(s.verification().map(|(w, _)| w.id.1), Some(ArmGen(3)));
        } else {
            assert_eq!(s.phase(), Phase::Idle);
            assert_eq!(s.key(K, Down, APP, 3, at(360)), Pass);
        }
    }
}

#[test]
fn wait_for_return_stops_immediately_when_another_app_takes_second_activation() {
    let mut s = holding();
    s.give_back_ended(ID);
    let stolen = Context {
        front: Some(200),
        ..returned()
    };
    assert!(!s.can_wait_for_return(stolen));
    assert!(s.can_wait_for_return(ctx()) && s.can_wait_for_return(returned()));
}

#[test]
fn recent_key_target_blocks_same_epoch_panel_but_not_prior_front_app() {
    for (front, act) in [(Some(USER), 10), (Some(APP), 11)] {
        let mut s = armed();
        let at_gap = Context {
            front,
            activations: act,
            ..ctx()
        };
        assert_eq!(s.key(K, Down, 449, 1, at_gap), Pass);
        assert_eq!(s.key(K, Down, APP, 2, at_gap), Pass);
        s.activated(ID, USER, at_gap);
        assert_eq!(s.phase(), Phase::Idle);
    }

    let mut s = armed();
    assert_eq!(s.key(K, Down, USER, 1, ctx()), Pass);
    s.give_back_ended(ID);
    let switched = Context {
        now: ctx().now + Duration::from_secs(1),
        front: Some(60),
        activations: 12,
        ..ctx()
    };
    let next = Watch {
        id: (APP, ArmGen(2)),
        armed_at: switched.now,
        user: 60,
        activations: 12,
        ..watch()
    };
    assert!(s.arm(next, switched));
    assert_eq!(s.key(K, Down, APP, 2, switched), Drop);
    assert_eq!(s.phase(), Phase::Holding);
}
