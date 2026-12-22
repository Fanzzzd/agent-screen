use crate::epoch;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_queue::{
    MAX_REQUESTS, MAX_SESSION_REQUESTS, Owner as QueueOwner, Queue, RequestId, Seat, Status,
};
use agent_screen_model::takeover_end::{Departure, RESUME_GUARD, Refused, Watch};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// 1. ADR 0004 / 0027: Takeover Watch state machine
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum WatchOp {
    Advance(u64),
    Input,
    PressDown,
    PressUp,
    Keep,
    ViewerLeft(Departure),
    ViewerBack,
    HearCurrent,
    Reset,
}

fn watch_op() -> impl Strategy<Value = WatchOp> {
    prop_oneof![
        (0u64..=30_000).prop_map(WatchOp::Advance),
        Just(WatchOp::Input),
        Just(WatchOp::PressDown),
        Just(WatchOp::PressUp),
        Just(WatchOp::Keep),
        Just(WatchOp::ViewerLeft(Departure::Collapsed)),
        Just(WatchOp::ViewerLeft(Departure::Switched)),
        Just(WatchOp::ViewerLeft(Departure::ByApp)),
        Just(WatchOp::ViewerBack),
        Just(WatchOp::HearCurrent),
        Just(WatchOp::Reset),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn takeover_watch_enforces_keep_press_guard_and_monotonic_signal_ids(
        ops in prop::collection::vec(watch_op(), 1..=80),
        probe_id in 0u64..=200,
    ) {
        let mut watch = Watch::default();
        let mut now = epoch();
        let mut kept = false;
        let mut away = false;
        let mut held = false;
        let mut last_input: Option<Instant> = None;
        let mut max_signal_id = 0u64;
        let mut retired_ids = BTreeSet::<u64>::new();
        let mut active_id: Option<u64> = None;
        let mut heard_id: Option<u64> = None;

        for op in ops {
            match op {
                WatchOp::Advance(ms) => {
                    now += Duration::from_millis(ms);
                }
                WatchOp::Input => {
                    watch.input(now);
                    last_input = Some(last_input.map_or(now, |t| t.max(now)));
                    if !away {
                        kept = false;
                    }
                }
                WatchOp::PressDown => {
                    watch.press(now, true);
                    last_input = Some(last_input.map_or(now, |t| t.max(now)));
                    if !away {
                        kept = false;
                        held = true;
                    }
                }
                WatchOp::PressUp => {
                    watch.press(now, false);
                    last_input = Some(last_input.map_or(now, |t| t.max(now)));
                    if !away {
                        kept = false;
                    }
                    held = false;
                }
                WatchOp::Keep => {
                    watch.keep(now);
                    kept = true;
                }
                WatchOp::ViewerLeft(how) => {
                    let asked = watch.viewer_left(now, how);
                    if held {
                        last_input = Some(last_input.map_or(now, |t| t.max(now)));
                        if !away {
                            kept = false;
                        }
                        held = false;
                    }
                    away = true;
                    // App-driven departures never trigger a user Control Request.
                    if how == Departure::ByApp {
                        prop_assert!(!asked);
                    }
                    // After Keep (without intervening non-away input), leaving never asks.
                    if kept {
                        prop_assert!(!asked);
                    }
                }
                WatchOp::ViewerBack => {
                    watch.viewer_back(now);
                    away = false;
                }
                WatchOp::HearCurrent => {
                    if let Some(cur) = watch.to_hear(now) {
                        let heard = watch.hear(cur.id, now);
                        prop_assert_eq!(heard, Some(cur));
                        heard_id = Some(cur.id);
                        // Hearing the same signal twice must return None.
                        prop_assert_eq!(watch.to_hear(now), None);
                    }
                }
                WatchOp::Reset => {
                    watch.reset();
                    kept = false;
                    away = false;
                    held = false;
                    last_input = None;
                    heard_id = None;
                }
            }

            let cur = watch.current(now);
            if active_id != cur.map(|c| c.id) {
                if let Some(prev) = active_id {
                    retired_ids.insert(prev);
                }
                active_id = cur.map(|c| c.id);
            }

            // Signal IDs never move backwards and withdrawn IDs never reappear.
            if let Some(c) = cur {
                prop_assert!(c.id >= max_signal_id);
                prop_assert!(!retired_ids.contains(&c.id));
                max_signal_id = c.id;
            }

            // Kept state suppresses every signal and blocks every resume.
            if kept {
                prop_assert_eq!(cur, None);
                prop_assert_eq!(watch.to_hear(now), None);
                prop_assert_eq!(watch.may_resume(probe_id, now), Err(Refused::Kept));
                if let Some(c) = cur {
                    prop_assert_eq!(watch.may_resume(c.id, now), Err(Refused::Kept));
                }
            }

            // A held press or input within RESUME_GUARD blocks resume on every ID.
            let within_guard = last_input
                .is_some_and(|t| now.saturating_duration_since(t) < RESUME_GUARD);
            if held || within_guard {
                prop_assert!(watch.to_hear(now).is_none());
                prop_assert!(watch.may_resume(probe_id, now).is_err());
                if let Some(c) = cur.filter(|c| heard_id == Some(c.id)) {
                    prop_assert!(matches!(
                        watch.may_resume(c.id, now),
                        Err(Refused::RecentInput(_) | Refused::Kept)
                    ));
                }
            }

            // A retired signal ID can never resume a Takeover.
            for &old_id in &retired_ids {
                prop_assert!(watch.may_resume(old_id, now).is_err());
            }

            // Idle signal never fires while a press is held.
            if held && let Some(c) = cur {
                prop_assert_ne!(c.signal, agent_screen_model::takeover_end::Signal::Idle);
            }

            // Whenever a signal stands and neither Keep, held press, nor RESUME_GUARD blocks it,
            // resuming with the current signal ID succeeds once a wait heard it.
            if let Some(c) = cur
                && !kept
                && !held
                && !within_guard
            {
                let expected = if heard_id == Some(c.id) { Ok(c.signal) } else { Err(Refused::Stale) };
                prop_assert_eq!(watch.may_resume(c.id, now), expected);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. ADR 0013 / 0025: Input Queue exclusivity & Protected App gating
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum QueueOp {
    Advance(u64),
    Enqueue {
        display: u8,
        kind: u8,
        token: u8,
    },
    Allow {
        stale_offset: u8,
    },
    AllowHands {
        display: u8,
        stale_offset: u8,
    },
    OpenByMode {
        yolo: bool,
    },
    Start,
    Finish {
        sent: bool,
    },
    Withdraw {
        slot: u8,
    },
    Decline,
    UserInput,
    Stop,
    AcknowledgeEnd,
    SetTakeover {
        display: u8,
        active: bool,
    },
    SessionDone {
        display: u8,
    },
    Tick,
    StartFront {
        slot: u8,
    },
    Attach {
        slot: u8,
    },
    Detach {
        slot: u8,
    },
    RequeueFront {
        slot: u8,
    },
    FinishFront {
        slot: u8,
        completed: bool,
        sent: Option<bool>,
    },
}

fn queue_op() -> impl Strategy<Value = QueueOp> {
    prop_oneof![
        (0u64..=35_000).prop_map(QueueOp::Advance),
        (0u8..3, 0u8..4, 0u8..6).prop_map(|(display, kind, token)| QueueOp::Enqueue {
            display,
            kind,
            token
        }),
        (0u8..=2).prop_map(|stale_offset| QueueOp::Allow { stale_offset }),
        (0u8..3, 0u8..=2).prop_map(|(display, stale_offset)| QueueOp::AllowHands {
            display,
            stale_offset
        }),
        any::<bool>().prop_map(|yolo| QueueOp::OpenByMode { yolo }),
        Just(QueueOp::Start),
        any::<bool>().prop_map(|sent| QueueOp::Finish { sent }),
        (0u8..8).prop_map(|slot| QueueOp::Withdraw { slot }),
        Just(QueueOp::Decline),
        Just(QueueOp::UserInput),
        Just(QueueOp::Stop),
        Just(QueueOp::AcknowledgeEnd),
        (0u8..3, any::<bool>())
            .prop_map(|(display, active)| QueueOp::SetTakeover { display, active }),
        (0u8..3).prop_map(|display| QueueOp::SessionDone { display }),
        Just(QueueOp::Tick),
        (0u8..8).prop_map(|slot| QueueOp::StartFront { slot }),
        (0u8..8).prop_map(|slot| QueueOp::Attach { slot }),
        (0u8..8).prop_map(|slot| QueueOp::Detach { slot }),
        (0u8..8).prop_map(|slot| QueueOp::RequeueFront { slot }),
        (0u8..8, any::<bool>(), any::<Option<bool>>()).prop_map(|(slot, completed, sent)| {
            QueueOp::FinishFront {
                slot,
                completed,
                sent,
            }
        }),
    ]
}

/// The request in `slot`, one of the latest eight still kept.
fn at_slot(ids: &[RequestId], slot: u8) -> Option<RequestId> {
    ids.iter().rev().nth(usize::from(slot)).copied()
}

fn assert_queue_invariants(
    q: &Queue,
    takeovers: &BTreeSet<u32>,
    had_pending_end: bool,
    was_grant_some: bool,
) -> Result<(), TestCaseError> {
    // 1. Single-loan exclusivity among non-front requests.
    let mut non_front_active = Vec::new();
    let mut per_session: BTreeMap<(&str, u64), usize> = BTreeMap::new();
    let mut total = 0usize;
    for r in q.requests() {
        total += 1;
        *per_session
            .entry((r.owner.session.as_str(), r.owner.connection))
            .or_insert(0) += 1;
        if !r.front && matches!(r.status, Status::Running | Status::Stopping(_)) {
            non_front_active.push(r.id);
        }
        // Protected (`ask_only`) and per-action (`each`) requests never run
        // without explicit user approval.
        if (r.ask_only || r.each) && r.status == Status::Running {
            prop_assert!(
                r.approved,
                "unapproved protected/each request {} ran: {:?}",
                r.id,
                r
            );
        }
        // `may_send` must be false for displays in Takeover and non-active requests.
        if takeovers.contains(&r.owner.display) {
            prop_assert!(!q.may_send(r.id, &r.owner));
            prop_assert!(!q.front_may_send(r.id));
        }
        if r.status != Status::Running || !r.front {
            prop_assert!(!q.front_may_send(r.id));
        }
        if q.active().map(|a| a.id) != Some(r.id) {
            prop_assert!(!q.may_send(r.id, &r.owner));
        }
    }
    prop_assert!(total <= MAX_REQUESTS);
    for (_, count) in per_session {
        prop_assert!(count <= MAX_SESSION_REQUESTS);
    }
    prop_assert!(
        non_front_active.len() <= 1,
        "multiple concurrent non-front loans: {non_front_active:?}"
    );
    prop_assert_eq!(non_front_active.first().copied(), q.active().map(|a| a.id));

    // 2. Pending cleanup acknowledgement blocks any new grant.
    if had_pending_end && !was_grant_some && q.pending_end().is_some() {
        prop_assert!(q.grant().is_none());
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
    #[test]
    fn input_queue_enforces_exclusivity_protected_approval_and_cleanup_ack(
        ops in prop::collection::vec(queue_op(), 1..=90),
    ) {
        let mut q = Queue::default();
        // Displays 1 & 2 belong to session A; display 3 belongs to session B.
        let owners: [QueueOwner; 3] = [
            q.register("session-a".into(), 1, 1).unwrap(),
            q.register("session-a".into(), 1, 2).unwrap(),
            q.register("session-b".into(), 2, 3).unwrap(),
        ];
        let mut now = 1_000u64;
        let mut ids: Vec<RequestId> = Vec::new();
        let mut takeovers = BTreeSet::<u32>::new();
        // The calls that wait for each front request, and whether one came
        // since the last Takeover of its display.
        let mut calls: BTreeMap<RequestId, Vec<(Seat, bool)>> = BTreeMap::new();

        for op in ops {
            let had_pending = q.pending_end().is_some();
            let was_grant = q.grant().is_some();
            // What a call waits to read stays, whatever the owner does next.
            let unread: Vec<RequestId> = q
                .requests()
                .filter(|r| r.front && r.waiters.count() > 0 && r.status.terminal())
                .map(|r| r.id)
                .collect();
            match op {
                QueueOp::Advance(ms) => now = now.saturating_add(ms),
                QueueOp::Enqueue { display, kind, token } => {
                    let owner = owners[usize::from(display)].clone();
                    let op_name = format!("op-{token}");
                    let reason = format!("reason-{token}");
                    let res = match kind {
                        0 => q.enqueue_for(owner, op_name, reason, false, now),
                        1 => q.enqueue_for(owner, op_name, reason, true, now),
                        2 => q.enqueue_each(owner, op_name, reason, now),
                        _ => q.enqueue_front(owner, op_name, reason, now),
                    };
                    if let Ok(id) = res {
                        ids.push(id);
                        if q.request(id).unwrap().front {
                            calls.entry(id).or_default().push((q.seat(id).unwrap(), true));
                        }
                    }
                }
                QueueOp::Allow { stale_offset } => {
                    let rev = q.approval().saturating_sub(u64::from(stale_offset));
                    let ok = q.allow_matching(rev, now, |_| true);
                    if stale_offset > 0 && rev != q.approval() {
                        prop_assert!(!ok, "stale approval revision {rev} succeeded");
                    }
                    if had_pending && !was_grant {
                        prop_assert!(!ok, "allow succeeded while pending_end awaited ack");
                    }
                }
                QueueOp::AllowHands { display, stale_offset } => {
                    let disp = u32::from(display) + 1;
                    let rev = q.approval().saturating_sub(u64::from(stale_offset));
                    let ok = q.allow_hands(disp, rev, now);
                    if stale_offset > 0 && rev != q.approval() {
                        prop_assert!(!ok, "stale allow_hands revision {rev} succeeded");
                    }
                    if had_pending && !was_grant {
                        prop_assert!(!ok, "allow_hands succeeded while pending_end awaited ack");
                    }
                }
                QueueOp::OpenByMode { yolo } => {
                    let mode = if yolo { Mode::Yolo } else { Mode::Auto };
                    let ok = q.open_by_mode(mode, now);
                    if had_pending && !was_grant {
                        prop_assert!(!ok, "open_by_mode succeeded while pending_end awaited ack");
                    }
                }
                QueueOp::Start => {
                    if let Some(id) = q.start(now) {
                        let req = q.request(id).unwrap();
                        prop_assert!(!takeovers.contains(&req.owner.display));
                        if req.ask_only || req.each {
                            prop_assert!(req.approved);
                        }
                    }
                }
                QueueOp::Finish { sent } => {
                    if let Some(active_id) = q.active().map(|a| a.id) {
                        if sent {
                            prop_assert!(q.finish(active_id, now));
                        } else {
                            prop_assert!(q.finish_unsent(active_id, now));
                        }
                    }
                }
                QueueOp::Withdraw { slot } => {
                    if !ids.is_empty() {
                        let id = ids[usize::from(slot) % ids.len()];
                        if let Some(owner) = q.request(id).map(|r| r.owner.clone()) {
                            let _ = q.withdraw(id, &owner, now);
                        }
                    }
                }
                QueueOp::Decline => {
                    let rev = q.approval();
                    q.decline_matching(rev, now, |_| true);
                }
                QueueOp::UserInput => q.user_input(),
                QueueOp::Stop => q.stop(),
                QueueOp::AcknowledgeEnd => {
                    if let Some(end) = q.pending_end() {
                        let ok = q.acknowledge_end(end.id);
                        if q.active().is_none() {
                            prop_assert!(ok);
                            prop_assert!(q.pending_end().is_none());
                        } else {
                            prop_assert!(!ok);
                        }
                    }
                }
                QueueOp::SetTakeover { display, active } => {
                    let disp = u32::from(display) + 1;
                    q.takeover(disp, active, now);
                    let changed = if active {
                        takeovers.insert(disp)
                    } else {
                        takeovers.remove(&disp)
                    };
                    if changed {
                        for (id, seats) in &mut calls {
                            if q.request(*id).is_some_and(|r| r.owner.display == disp) {
                                for (_, since) in seats {
*since = false;
}
                            }
                        }
                    }
                }
                QueueOp::SessionDone { display } => {
                    let owner = &owners[usize::from(display)];
                    q.done(owner, now);
                }
                QueueOp::Tick => {
                    let _ = q.tick(now);
                }
                QueueOp::StartFront { slot } => {
                    if let Some(id) = at_slot(&ids, slot) {
                        let before = q.request(id).cloned();
                        if q.start_front(id, now) {
                            let before = before.unwrap();
                            prop_assert!(before.front && before.status == Status::Queued);
                            prop_assert!(before.attached(), "a front started with no call waiting");
                            prop_assert!(!takeovers.contains(&before.owner.display));
                            prop_assert!(q.front_may_send(id));
                        }
                    }
                }
                QueueOp::Attach { slot } => {
                    if let Some(id) = at_slot(&ids, slot) {
                        let seat = q.attach(id, now);
                        if let Some(seat) = seat
                            && q.request(id).unwrap().front
                        {
                            calls.entry(id).or_default().push((seat, true));
                        }
                    }
                }
                QueueOp::Detach { slot } => {
                    if let Some(id) = at_slot(&ids, slot) {
                        // The one that waits longest leaves first.
                        let seat = match calls.get_mut(&id) {
                            Some(seats) if !seats.is_empty() => Some(seats.remove(0).0),
                            Some(_) => None,
                            None => q.seat(id),
                        };
                        if let Some(seat) = seat {
                            q.detach(id, seat, now);
                        }
                    }
                }
                QueueOp::RequeueFront { slot } => {
                    if let Some(id) = at_slot(&ids, slot) {
                        let before = q.request(id).map(|r| r.status);
                        let _ = q.requeue_front(id, now);
                        if let Some(Status::Stopping(why)) = before
                            && q.request(id).is_some_and(|r| r.front)
                        {
                            prop_assert_eq!(q.request(id).unwrap().status, Status::Stopped(why));
                        }
                    }
                }
                QueueOp::FinishFront { slot, completed, sent } => {
                    if let Some(id) = at_slot(&ids, slot)
                        && q.request(id).is_some_and(|r| r.front)
                    {
                        let before = q.request(id).unwrap().status;
                        let _ = q.finish_front(id, completed, sent, now);
                        let after = q.request(id).unwrap().status;
                        if matches!(before, Status::Running | Status::Stopping(_)) {
                            prop_assert!(after.terminal());
                        }
                        // A front never ran unless a call started it.
                        if before == Status::Queued {
                            prop_assert_ne!(after, Status::Completed);
                        }
                    }
                }
            }
            for id in unread {
                prop_assert!(q.request(id).is_some(), "an unread end was forgotten");
            }
            for (id, seats) in &calls {
                let Some(r) = q.request(*id) else { continue };
                prop_assert_eq!(usize::try_from(r.waiters.count()).unwrap(), seats.len());
                let since = seats.iter().any(|(_, since)| *since);
                prop_assert_eq!(r.attached(), since, "a call from before a Takeover may start it");
                for (seat, since) in seats {
                    prop_assert_eq!(q.outdated(*id, seat), !since);
                }
            }
            assert_queue_invariants(&q, &takeovers, had_pending, was_grant)?;
        }
    }
}
