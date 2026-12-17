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
        epoch: Some(3),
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
        epoch: 3,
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
    assert_eq!(s.phase(), Phase::Draining);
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
    drain(&mut s, true);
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
            3 => s.expire(ctx().now + MAX_HOLD),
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
            epoch: Some(5),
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
            epoch: Some(9),
            ..returned()
        };
        assert_eq!(s.echo(seq, USER, Down, changed), Drop);
        s.complete(seq, changed.now);
        assert!(post(&mut s).is_none());
        assert_eq!(s.key(key, Up, USER, 2, changed), Drop);
    }
}
