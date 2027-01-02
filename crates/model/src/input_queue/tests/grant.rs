use super::*;

#[test]
fn sessions_share_one_fifo_and_new_arrivals_share_the_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    assert!(!q.may_send(a, &owner("a", 1)));
    assert_eq!(q.start(0), None);
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(2), Some(a));
    let c = add(&mut q, "c", 3, "drag", 3);
    assert_eq!(q.start(3), None);
    assert!(!q.may_send(a, &owner("b", 2)));
    assert!(q.finish(a, 4));
    assert_eq!(q.start(4), Some(b));
    assert!(!q.finish(a, 5));
    assert!(q.may_send(b, &owner("b", 2)));
    assert!(q.finish(b, 6));
    assert_eq!(q.start(6), Some(c));
}

#[test]
fn each_request_keeps_when_it_was_asked_allowed_started_and_ended() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 100);
    q.takeover(2, true, 150);
    let b = add(&mut q, "b", 2, "drag", 200);
    assert!(q.allow(q.approval(), 1_500));
    // Arriving during the grant, it is covered at once.
    let c = add(&mut q, "c", 3, "drag", 1_600);
    assert_eq!(q.start(1_700), Some(a));
    assert!(q.finish(a, 2_100));
    let times = |id| q.request(id).unwrap().times;
    assert_eq!(
        times(a),
        Times {
            asked: 100,
            allowed: Some(1_500),
            started: Some(1_700),
            ended: Some(2_100),
        }
    );
    assert_eq!(times(a).approval_ms(), Some(1_400));
    assert_eq!(times(a).turn_ms(), Some(200));
    assert_eq!(times(a).run_ms(), Some(400));
    assert_eq!(times(a).elapsed_ms(9_000), 2_000);
    // In a Takeover at approval, the request wasn't allowed then.
    assert_eq!(times(b).allowed, None);
    assert_eq!(times(b).approval_ms(), None);
    assert_eq!(times(b).elapsed_ms(2_200), 2_000);
    assert_eq!(times(c).allowed, Some(1_600));
    assert_eq!((times(c).started, times(c).ended), (None, None));
    assert!(q.withdraw(b, &owner("b", 2), 2_300));
    let b_times = q.request(b).unwrap().times;
    assert_eq!(b_times.ended, Some(2_300));
    assert_eq!(b_times.elapsed_ms(9_000), 2_100);
}

#[test]
fn every_way_a_request_ends_stops_its_clock() {
    let mut q = queue();
    let declined = add(&mut q, "a", 1, "A", 0);
    q.decline(q.approval(), 10);
    let replaced = add(&mut q, "b", 2, "B", 20);
    add(&mut q, "b", 2, "B2", 30);
    let gone = add(&mut q, "c", 3, "C", 40);
    q.disconnect(owner("c", 3).connection, 50);
    let ended = |id| q.request(id).unwrap().times.ended;
    assert_eq!(q.request(declined).unwrap().status, Status::Declined);
    assert_eq!(ended(declined), Some(10));
    assert_eq!(ended(replaced), Some(30));
    assert_eq!(q.request(gone).map(|r| r.times.ended), Some(Some(50)));
    for r in q.requests() {
        assert_eq!(r.status.terminal(), r.times.ended.is_some(), "{r:?}");
        let unsent = r.status.terminal().then_some(false);
        assert_eq!(r.sent, unsent, "none of them ran: {r:?}");
    }
}

/// The three ways an owner's requests all end at once.
const LEAVE: [fn(&mut Queue); 3] = [
    |q| q.end_display(1, 5),
    |q| q.revoke_display(1, 5),
    |q| q.disconnect(owner("a", 1).connection, 5),
];

#[test]
fn a_queued_request_whose_owner_leaves_sent_nothing() {
    for leave in LEAVE {
        let mut q = queue();
        let id = add(&mut q, "a", 1, "drag", 0);
        leave(&mut q);
        let r = q.request(id).unwrap();
        assert!(matches!(r.status, Status::Stopped(_)), "{r:?}");
        assert_eq!(r.sent, Some(false));
    }
}

#[test]
fn a_running_loan_whose_owner_leaves_says_what_it_sent_once_it_is_over() {
    for leave in LEAVE {
        let mut q = queue();
        let id = add(&mut q, "a", 1, "drag", 0);
        q.allow(q.approval(), 0);
        assert_eq!(q.start(1), Some(id));
        leave(&mut q);
        let r = q.request(id).unwrap();
        assert!(matches!(r.status, Status::Stopping(_)), "{r:?}");
        assert_eq!(r.sent, None);
        assert!(q.finish(id, 6));
        assert_eq!(q.request(id).unwrap().sent, Some(true));
    }
}

#[test]
fn a_front_request_whose_owner_leaves_sent_nothing_only_if_it_never_ran() {
    for leave in LEAVE {
        for started in [false, true] {
            let mut q = queue();
            let id = q
                .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
                .unwrap();
            if started {
                assert!(q.start_front(id, 1));
            }
            leave(&mut q);
            let r = q.request(id).unwrap();
            assert!(matches!(r.status, Status::Stopped(_)), "{r:?}");
            assert_eq!(r.sent, (!started).then_some(false));
        }
    }
}

#[test]
fn a_front_run_that_outlives_its_owner_still_says_what_it_sent() {
    for leave in LEAVE {
        for (completed, sent) in [(true, true), (false, true), (false, false)] {
            let mut q = queue();
            let id = q
                .enqueue_front(owner("a", 1), "key".into(), "Return in Dia".into(), 0)
                .unwrap();
            assert!(q.start_front(id, 1));
            leave(&mut q);
            let (status, ended) = {
                let r = q.request(id).unwrap();
                assert!(matches!(r.status, Status::Stopped(_)), "{r:?}");
                assert_ne!(r.status, Status::Stopped(Stop::Failed));
                (r.status, r.times.ended)
            };
            assert!(!q.finish_front(id, completed, None, 6));
            assert_eq!(q.request(id).unwrap().sent, None);
            assert!(q.finish_front(id, completed, Some(sent), 7));
            // The first receipt counts.
            assert!(!q.finish_front(id, completed, Some(!sent), 8));
            let r = q.request(id).unwrap();
            assert_eq!(r.sent, Some(sent));
            assert_eq!((r.status, r.times.ended), (status, ended));
        }
    }
}

#[test]
fn idle_grant_waits_thirty_seconds_and_late_arrivals_need_approval() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 10);
    assert!(!q.tick(30_009));
    assert!(q.grant().is_some());
    let b = add(&mut q, "b", 2, "drag", 30_010);
    assert!(q.grant().is_none());
    assert_eq!(q.start(30_010), None);
    restored(&mut q);
    assert!(q.allow(q.approval(), 30_011));
    assert_eq!(q.start(30_011), Some(b));
}

#[test]
fn arrival_before_deadline_keeps_the_same_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 1);
    let b = add(&mut q, "b", 2, "drag", 20_000);
    assert_eq!(q.grant().unwrap().since_ms, 0);
    assert_eq!(q.start(40_000), Some(b));
}

#[test]
fn user_revokes_and_cleanup_must_finish_before_any_new_loan() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.user_input();
    assert!(!q.may_send(a, &owner("a", 1)));
    assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
    assert!(!q.allow(q.approval(), 1));
    assert_eq!(q.start(1), None);
    assert!(q.finish(a, 2));
    assert_eq!(q.request(a).unwrap().status, Status::Stopped(Stop::User));
    assert_eq!(q.start(2), None);
    restored(&mut q);
    assert!(q.allow(q.approval(), 3));
    assert_eq!(q.start(3), Some(b));
}

#[test]
fn revocation_before_a_loan_needs_fresh_approval_after_cleanup() {
    let mut q = queue();
    let request = add(&mut q, "a", 1, "click", 0);
    let approval = q.approval();
    assert!(q.allow(approval, 0));
    // Observer failure takes this same revocation path, even before
    // the first loan has armed input monitoring.
    q.user_input();
    assert!(q.grant().is_none());
    assert!(q.pending_end().is_some());
    assert!(!q.allow(q.approval(), 1));
    restored(&mut q);
    assert_eq!(q.start(2), None);
    assert!(!q.allow(approval, 2));
    assert_eq!(q.request(request).unwrap().status, Status::Queued);
    assert!(q.allow(q.approval(), 3));
    assert_eq!(q.start(3), Some(request));
}

#[test]
fn completion_by_one_session_does_not_end_anothers_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 1);
    q.done(&owner("a", 1), 2);
    assert!(q.grant().is_some());
    q.start(2);
    q.finish(b, 3);
    q.done(&owner("unrelated", 9), 4);
    assert!(q.grant().is_some());
    q.done(&owner("b", 2), 5);
    assert!(q.grant().is_none());
}

#[test]
fn takeovers_wait_without_blocking_other_sessions() {
    let mut q = queue();
    q.takeover(1, true, 0);
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(!q.allow(q.approval(), 0));
    let b = add(&mut q, "b", 2, "drag", 0);
    assert!(q.allow(q.approval(), 0));
    assert_eq!(q.start(0), Some(b));
    q.finish(b, 1);
    q.takeover(1, false, 2);
    assert_eq!(q.start(2), Some(a));
    q.takeover(1, true, 3);
    assert!(!q.may_send(a, &owner("a", 1)));
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopping(Stop::Takeover)
    );
}

#[test]
fn disconnect_cancels_only_its_owner_and_fences_the_active_loan() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    let a2 = add(&mut q, "a", 1, "drag2", 0);
    q.disconnect(owner("a", 1).connection, 1);
    assert_eq!(
        q.request(a2).unwrap().status,
        Status::Stopped(Stop::Disconnected)
    );
    assert_eq!(q.start(2), None);
    assert!(!q.may_send(a, &owner("a", 1)));
    q.finish(a, 3);
    assert_eq!(q.start(3), Some(b));
}

#[test]
fn end_display_cancels_queued_work_and_ends_an_empty_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.end_display(1, 1);
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopped(Stop::DisplayEnded)
    );
    assert!(q.grant().is_none());
}

#[test]
fn a_session_with_two_displays_is_done_with_both_at_once() {
    let mut q = queue();
    assert_eq!(
        q.register("a".into(), owner("a", 4).connection, 4),
        Some(owner("a", 4))
    );
    let x = add(&mut q, "a", 1, "drag", 0);
    let y = add(&mut q, "a", 4, "click", 0);
    let z = add(&mut q, "b", 2, "drag", 0);
    assert!(q.allow(q.approval(), 1));
    for (id, now) in [(x, 2), (y, 4), (z, 6)] {
        assert_eq!(q.start(now), Some(id));
        assert!(q.finish(id, now + 1));
    }
    // Session a says done once, on display 1: that covers display 4.
    q.done(&owner("a", 1), 10);
    assert!(q.grant().is_some(), "b hasn't said done");
    q.done(&owner("b", 2), 11);
    assert!(q.grant().is_none() && q.pending_end().is_some());
}

#[test]
fn active_operations_have_no_duration_limit() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    assert!(!q.tick(u64::MAX));
    assert!(q.may_send(a, &owner("a", 1)));
}

#[test]
fn done_does_not_cover_a_later_operation_from_the_same_session() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 1);
    q.done(&owner("a", 1), 2);
    let a2 = add(&mut q, "a", 1, "drag2", 3);
    q.start(4);
    q.finish(b, 5);
    q.done(&owner("b", 2), 6);
    assert_eq!(q.start(7), Some(a2));
    q.finish(a2, 8);
    assert!(q.grant().is_some());
    q.done(&owner("a", 1), 9);
    assert!(q.grant().is_none());
}

#[test]
fn a_takeover_hand_back_after_the_deadline_needs_new_approval() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.takeover(1, true, 1);
    q.takeover(1, false, IDLE_MS + 1);
    assert!(q.grant().is_none());
    assert_eq!(q.start(IDLE_MS + 1), None);
    restored(&mut q);
    assert!(q.allow(q.approval(), IDLE_MS + 2));
    assert_eq!(q.start(IDLE_MS + 2), Some(a));
}

#[test]
fn interleaved_transitions_never_make_two_loans_or_revive_a_stopped_one() {
    let mut q = queue();
    let mut seed = 73_u64;
    for now in 0..20_000 {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let display = u32::try_from(seed % 2 + 1).unwrap();
        let who = q.owners.get(&display).cloned().unwrap_or_else(|| {
            q.register(
                if seed & 1 == 0 {
                    "a".into()
                } else {
                    "b".into()
                },
                now + 10_000,
                display,
            )
            .unwrap()
        });
        match (seed >> 32) % 10 {
            0 => {
                q.enqueue(who.clone(), format!("op{}", seed % 16), "Drag".into(), now)
                    .ok();
            }
            1 => {
                q.allow(q.approval(), now);
            }
            2 => {
                q.start(now);
            }
            3 => {
                if let Some(r) = q.active() {
                    q.finish(r.id, now);
                }
            }
            4 => q.user_input(),
            5 => q.done(&who, now),
            6 => q.takeover(who.display, seed & 4 != 0, now),
            7 => q.disconnect(who.connection, now),
            8 => {
                if seed & 8 != 0 {
                    q.decline(q.approval(), 0);
                } else if let Some(id) = q.requests.keys().next().copied() {
                    q.withdraw(id, &who, now);
                }
            }
            _ => {
                q.tick(now);
                if let Some(end) = q.pending_end() {
                    q.acknowledge_end(end.id);
                }
            }
        }
        let running: Vec<_> = q
            .requests
            .values()
            .filter(|r| matches!(r.status, Status::Running | Status::Stopping(_)))
            .collect();
        assert!(running.len() <= 1);
        assert_eq!(running.first().map(|r| r.id), q.active);
        for r in q.requests.values() {
            assert_eq!(q.waiting.contains(&r.id), r.status == Status::Queued);
            if q.may_send(r.id, &r.owner) {
                assert_eq!(q.active, Some(r.id));
                assert_eq!(r.status, Status::Running);
                assert!(q.grant().is_some());
            }
        }
        let terminal: Vec<_> = q
            .requests
            .values()
            .filter(|r| r.status.terminal())
            .map(|r| r.id)
            .collect();
        for id in terminal {
            q.forget(id);
        }
    }
}

#[test]
fn old_card_answers_cannot_reapprove_or_decline_after_revocation() {
    let mut q = queue();
    add(&mut q, "a", 1, "drag", 0);
    let card = q.approval();
    assert!(q.allow(card, 0));
    q.user_input();
    assert!(!q.allow(card, 1));
    q.decline(card, 0);
    assert_eq!(q.waiting().count(), 1);
    restored(&mut q);
    assert!(q.allow(q.approval(), 2));
}

#[test]
fn a_delayed_allow_after_not_now_cannot_approve_new_work() {
    let mut q = queue();
    add(&mut q, "a", 1, "drag", 0);
    let card = q.approval();
    q.decline(card, 0);
    add(&mut q, "b", 2, "drag", 1);
    assert!(!q.allow(card, 2));
    assert!(q.allow(q.approval(), 2));
}

#[test]
fn restoration_is_durable_when_a_late_enqueue_expires_the_grant() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.finish(a, 1);
    add(&mut q, "b", 2, "drag", IDLE_MS + 1);
    assert!(!q.tick(IDLE_MS + 2));
    let end = q.pending_end().unwrap();
    assert!(end.restore);
    assert!(!q.allow(q.approval(), IDLE_MS + 2));
    assert!(!q.acknowledge_end(end.id + 1));
    assert_eq!(q.pending_end(), Some(end));
    assert!(q.acknowledge_end(end.id));
    assert!(q.allow(q.approval(), IDLE_MS + 3));
}

#[test]
fn user_touch_overrides_a_pending_normal_restore_and_existing_cancellation() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.start(0);
    q.disconnect(owner("a", 1).connection, 1);
    assert_eq!(
        q.request(a).unwrap().status,
        Status::Stopping(Stop::Disconnected)
    );
    q.user_input();
    let end = q.pending_end().unwrap();
    assert!(!end.restore);
    assert_eq!(q.request(a).unwrap().status, Status::Stopping(Stop::User));
    assert!(!q.acknowledge_end(end.id));
    q.finish(a, 2);
    assert_eq!(q.request(a).unwrap().status, Status::Stopped(Stop::User));
    assert_eq!(q.pending_end(), Some(end));
    restored(&mut q);
    let b = add(&mut q, "b", 2, "drag", 3);
    q.allow(q.approval(), 3);
    q.start(3);
    q.finish(b, 4);
    q.done(&owner("b", 2), 5);
    assert!(q.pending_end().unwrap().restore);
    q.user_input();
    assert!(!q.pending_end().unwrap().restore);
}

#[test]
fn a_busy_grant_cannot_be_declined_by_a_stale_card() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    q.allow(q.approval(), 0);
    q.decline(q.approval(), 0);
    assert_eq!(q.start(1), Some(a));
}

#[test]
fn a_failed_loan_is_stopped_not_completed_and_frees_the_slot() {
    let mut q = Queue::default();
    let a = q.register("a".into(), 1, 1).unwrap();
    let id = q.enqueue(a, "drag".into(), "Drag".into(), 0).unwrap();
    leave(&mut q, id, 0);
    assert!(q.allow(q.approval(), 0));
    assert_eq!(q.start(1), None, "a detached request does not run");
    q.attach(id, 1);
    assert_eq!(q.start(1), Some(id));
    q.fail(id);
    assert!(q.finish(id, 2));
    assert_eq!(q.request(id).unwrap().status, Status::Stopped(Stop::Failed));
    assert!(q.active().is_none());
}

#[test]
fn revoking_a_display_leaves_other_displays_input_running() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(2), Some(a));
    q.revoke_display(owner("b", 2).display, 3);
    assert_eq!(q.request(b).unwrap().status, Status::Stopped(Stop::User));
    assert!(q.may_send(a, &owner("a", 1)));
    let grant = q.grant.as_ref().unwrap();
    assert!(grant.participants.contains(&owner("a", 1)));
    assert!(!grant.participants.contains(&owner("b", 2)));
}

#[test]
fn revoking_a_display_stops_its_running_input() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(2), Some(a));
    q.revoke_display(owner("a", 1).display, 4);
    assert!(!q.may_send(a, &owner("a", 1)));
}

#[test]
fn stopping_a_display_ends_only_its_running_request() {
    let mut q = queue();
    let a = add(&mut q, "a", 1, "drag", 0);
    let b = add(&mut q, "b", 2, "drag", 0);
    assert!(q.allow(q.approval(), 1));
    assert_eq!(q.start(2), Some(a));
    let next = add(&mut q, "a", 1, "click", 2);
    q.stop_display(owner("b", 2).display, 3);
    assert!(q.may_send(a, &owner("a", 1)));
    q.stop_display(owner("a", 1).display, 4);
    assert!(!q.may_send(a, &owner("a", 1)));
    assert!(q.finish(a, 5));
    assert_eq!(q.request(a).unwrap().status, Status::Stopped(Stop::User));
    assert_eq!(
        q.start(6),
        Some(b),
        "the grant goes on without a new approval"
    );
    assert!(q.finish(b, 7));
    assert_eq!(q.start(8), Some(next));
}
