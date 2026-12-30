//! Ending Agent Displays and awaiting / reporting explicit `end_display`
//! transaction state.

use super::super::Args;
use super::super::user_display::DisplayBinding;
use super::lifetime::{ended_during_lifetime_in, ended_error};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::{Core, EndSeed};
use crate::mac::{cg, windows};
use crate::model::{DisplayId, DisplayKind, Displays, EndReason, Origin, WindowTarget};
use agent_screen_model::end_transaction::{EndDisplayTransaction, EndTransactions, ReviewWindow};
use agent_screen_model::model::{Finish, LastCall};
use gpui::{AsyncApp, Entity};
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;

/// Bounded wait for in-flight handover returns or transit parking to confirm
/// before replying with an honest `state: "returning"` snapshot.
const END_TRANSACTION_WAIT: Duration = Duration::from_secs(5);

pub(crate) enum EndRequestPlan {
    User(DisplayBinding),
    VirtualStart {
        binding: DisplayBinding,
        recorded: Vec<WindowTarget>,
        handovers: Vec<WindowTarget>,
        not_its: HashSet<u32>,
    },
    JoinTransaction {
        lifetime: u64,
    },
    Error(ControlError),
}

/// Pure routing decision for an `endDisplay` request against the current model
/// and transaction registry: start a fresh end transaction, join an existing
/// idempotent/re-entrant `Finished` transaction of the same session, detach a
/// User Display, or return the appropriate error.
pub(crate) fn classify_end_request<H>(
    displays: &Displays<H>,
    end_transactions: &EndTransactions,
    sessions: &FxHashMap<u64, String>,
    connection: u64,
    id: DisplayId,
    named_session: Option<&str>,
    is_physical_display: impl FnOnce(DisplayId) -> bool,
) -> EndRequestPlan {
    let mine = named_session.or_else(|| sessions.get(&connection).map(String::as_str));
    let own_key = |key: Option<&str>| mine.is_some() && key == mine;

    if let Some(d) = displays.get(id) {
        let binding = DisplayBinding::capture(id, d);
        let own = own_key(binding.session.as_deref());
        if d.is_user_display() {
            if let Some(reason) = d.ended {
                return EndRequestPlan::Error(ended_error(id, d.kind, reason, own));
            }
            if mine.is_some() && !own {
                return EndRequestPlan::Error(ControlError::not_found(format!(
                    "screen {id} is attached to another session; call use_display once it is free"
                )));
            }
            return EndRequestPlan::User(binding);
        }
        if d.is_virtual() && !d.is_ended() && d.owner.is_some() {
            if mine.is_some() && !own {
                return EndRequestPlan::Error(ControlError::not_found(format!(
                    "display {id} belongs to another session; call create_display to get yours"
                )));
            }
            let recorded = d.records.values().map(|r| r.target).collect();
            let not_its = d.returned.iter().chain(d.given.iter()).copied().collect();
            return EndRequestPlan::VirtualStart {
                binding,
                recorded,
                handovers: d
                    .records
                    .values()
                    .chain(d.returned_records.values())
                    .filter(|r| r.origin == Origin::HandedOver)
                    .map(|r| r.target)
                    .collect(),
                not_its,
            };
        }
        if let Some(reason) = d.ended {
            if reason == EndReason::Finished
                && own
                && let Some(tx) = end_transactions.get(id, d.lifetime)
            {
                return EndRequestPlan::JoinTransaction {
                    lifetime: tx.lifetime,
                };
            }
            return EndRequestPlan::Error(ended_error(id, d.kind, reason, own));
        }
        if displays.transit.display == Some(id)
            && d.owner.is_none()
            && let Some(tx) = end_transactions.idempotent_for_display(id, mine, true)
        {
            return EndRequestPlan::JoinTransaction {
                lifetime: tx.lifetime,
            };
        }
        return EndRequestPlan::Error(ControlError::not_found(format!(
            "display {id} belongs to another session; call create_display to get yours"
        )));
    }

    if let Some(tx) = end_transactions.idempotent_for_display(id, mine, false) {
        let ending_agrees = displays.endings.get(id).is_none_or(|e| {
            e.kind == DisplayKind::Virtual
                && e.reason == EndReason::Finished
                && own_key(e.session_key.as_deref())
        });
        if ending_agrees {
            return EndRequestPlan::JoinTransaction {
                lifetime: tx.lifetime,
            };
        }
    }

    match displays.endings.get(id) {
        Some(e) => EndRequestPlan::Error(ended_error(
            id,
            e.kind,
            e.reason,
            own_key(e.session_key.as_deref()),
        )),
        None if is_physical_display(id) => EndRequestPlan::Error(ControlError::not_found(format!(
            "screen {id} is not attached; call use_display to attach to it"
        ))),
        None => EndRequestPlan::Error(ControlError::not_found(format!(
            "display {id} does not exist; call create_display again"
        ))),
    }
}

/// `finished`: the call that said the agent was done, when the display ends
/// by itself.
pub(in crate::control::agent) async fn end_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    finished: Option<LastCall>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = super::super::wire::display_id_arg(p)?;
    let named = super::super::wire::session_key_arg(p);
    let plan = core.read_with(cx, |c, _| {
        classify_end_request(
            &c.displays,
            &c.end_transactions,
            &c.sessions,
            connection,
            id,
            named.as_deref(),
            |phys| cg::physical_displays().contains(&phys),
        )
    });
    match plan {
        EndRequestPlan::Error(err) => Err(err),
        EndRequestPlan::User(binding) => Ok(end_user_display(core, id, &binding, cx)),
        EndRequestPlan::JoinTransaction { lifetime } => {
            wait_end_transaction(core, id, lifetime, cx).await;
            transaction_reply_or_ended(core, id, lifetime, cx)
        }
        EndRequestPlan::VirtualStart {
            binding,
            recorded,
            handovers,
            not_its: pre_not_its,
        } => {
            let (shown, away, owners) = off(cx, move || {
                let shown = windows::on_display(id);
                let ids: HashSet<_> = shown.iter().map(|w| w.target.window_id).collect();
                let owners = handover_names(id, handovers, &ids);
                let away = windows::held_off_screen(id, &recorded, &ids, &pre_not_its);
                (shown, away, owners)
            })
            .await;
            let lifetime = core.update(cx, |core, cx| {
                if finished.is_some_and(|last| core.displays.finish_due(id, last) != Finish::Now) {
                    return Err(ControlError::failed("the display is in use again"));
                }
                if let Some(d) = core.displays.get(id)
                    && let Some(not_its) = ends_here(d, &binding)
                {
                    let lt = d.lifetime;
                    let mut in_flight_handovers: FxHashMap<u32, i32> = core
                        .in_flight_returning_handovers(id, lt)
                        .into_iter()
                        .filter_map(|w| {
                            d.returned_records
                                .get(&w)
                                .filter(|r| r.origin == Origin::HandedOver)
                                .map(|r| (w, r.target.pid))
                        })
                        .collect();
                    for w in core.displays.turn_leaving(id) {
                        if let Some(slot) = core.displays.turns.slot(w).filter(|s| {
                            s.moving
                                && s.holder == id
                                && s.moving_origin == Some(Origin::HandedOver)
                        }) {
                            in_flight_handovers.insert(w, slot.pid);
                        }
                    }
                    let mut seed = build_end_seed(
                        &shown,
                        &away,
                        &d.records,
                        &d.started,
                        &not_its,
                        &in_flight_handovers,
                    );
                    seed_owners(
                        &mut seed,
                        d.records
                            .values()
                            .chain(d.returned_records.values().filter(|r| {
                                in_flight_handovers.get(&r.target.window_id) == Some(&r.target.pid)
                            })),
                        &owners,
                    );
                    core.end_with_seed(id, EndReason::Finished, Some(seed), cx);
                    return Ok(binding.lifetime);
                }
                if core
                    .end_transactions
                    .get(id, binding.lifetime)
                    .is_some_and(|tx| {
                        tx.reason == EndReason::Finished && tx.session_key == binding.session
                    })
                {
                    return Ok(binding.lifetime);
                }
                Err(ended_during_lifetime_in(
                    core,
                    id,
                    Some((DisplayKind::Virtual, binding.lifetime)),
                ))
            })?;
            wait_end_transaction(core, id, lifetime, cx).await;
            transaction_reply_or_ended(core, id, lifetime, cx)
        }
    }
}

fn handover_names(
    id: DisplayId,
    handovers: Vec<WindowTarget>,
    shown: &HashSet<u32>,
) -> std::collections::HashMap<WindowTarget, String> {
    let mut names = std::collections::HashMap::new();
    let mut missing = HashSet::new();
    for target in handovers {
        if let Some(w) = windows::seen_on(id, target.window_id)
            && w.target == target
            && !w.app.is_empty()
        {
            names.insert(target, w.app);
        } else if !shown.contains(&target.window_id) {
            missing.insert(target);
        }
    }
    names.extend(cg::owner_names(&missing));
    names
}

fn seed_owners<'a>(
    seed: &mut EndSeed,
    records: impl Iterator<Item = &'a crate::model::Record>,
    owners: &std::collections::HashMap<WindowTarget, String>,
) {
    for r in records.filter(|r| r.origin == Origin::HandedOver) {
        if let Some(name) = owners.get(&r.target) {
            seed.handover_apps.insert(r.target.window_id, name.clone());
        }
    }
}

pub(crate) fn build_end_seed(
    shown: &[windows::Window],
    away: &[(windows::Window, agent_screen_model::presence::Presence)],
    records: &std::collections::BTreeMap<u32, crate::model::Record>,
    started: &std::collections::BTreeSet<i32>,
    not_its: &HashSet<u32>,
    in_flight_handovers: &FxHashMap<u32, i32>,
) -> EndSeed {
    let mut seed = EndSeed::default();
    let mut seen_review = FxHashSet::default();
    let mut push_window = |w: &windows::Window, off_screen: Option<&str>| {
        let wid = w.target.window_id;
        if let Some(&pid) = in_flight_handovers.get(&wid) {
            if pid == w.target.pid && off_screen.is_none() && !w.app.is_empty() {
                seed.handover_apps.insert(wid, w.app.clone());
            }
            return;
        }
        if not_its.contains(&wid) {
            return;
        }
        let record = records.get(&wid);
        let unrecorded = if started.contains(&w.target.pid) {
            "launched"
        } else {
            "unknown"
        };
        let origin = record.map_or(unrecorded, |r| r.origin.as_str());
        let disposition = record.and_then(|r| r.disposition);
        if record.is_some_and(|r| r.origin == Origin::HandedOver) {
            if off_screen.is_none()
                && !w.app.is_empty()
                && record.is_some_and(|r| r.target == w.target)
            {
                seed.handover_apps.insert(wid, w.app.clone());
            }
            return;
        }
        if (off_screen.is_some() || !w.off_display) && seen_review.insert(wid) {
            seed.review_windows.push(ReviewWindow {
                window_id: wid,
                app: Some(w.app.clone()),
                origin: origin.into(),
                disposition,
                off_screen: off_screen.map(String::from),
            });
        }
    };

    for w in shown {
        push_window(w, None);
    }
    for (w, presence) in away {
        if let Some(off_screen) = presence.off_screen() {
            push_window(w, Some(off_screen));
        }
    }
    seed
}

async fn wait_end_transaction(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    cx: &mut AsyncApp,
) {
    let rx = core.update(cx, |c, _| c.end_transaction_waiter(id, lifetime));
    let Some(rx) = rx else {
        return;
    };
    let timer = std::pin::pin!(cx.background_executor().timer(END_TRANSACTION_WAIT));
    if let futures::future::Either::Right(((), rx)) = futures::future::select(rx, timer).await {
        drop(rx);
        core.update(cx, |c, _| {
            c.prune_closed_end_transaction_waiters(id, lifetime);
        });
    }
}

fn transaction_reply_or_ended(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    cx: &AsyncApp,
) -> Result<Value, ControlError> {
    core.read_with(cx, |c, _| {
        c.end_transactions
            .get(id, lifetime)
            .map(end_transaction_reply)
            .ok_or_else(|| ended_during_lifetime_in(c, id, Some((DisplayKind::Virtual, lifetime))))
    })
}

/// The `endDisplay` reply for a virtual display: its transaction's summary (ADR 0005).
pub(crate) fn end_transaction_reply(tx: &EndDisplayTransaction) -> Value {
    let mut reply = json!(tx.summary());
    reply["ended"] = json!(true);
    reply["displayKind"] = json!("virtual");
    reply
}

fn end_user_display(
    core: &Entity<Core>,
    id: DisplayId,
    binding: &DisplayBinding,
    cx: &mut AsyncApp,
) -> Value {
    core.update(cx, |core, cx| {
        if core
            .displays
            .get(id)
            .is_some_and(|d| d.lifetime == binding.lifetime && d.is_user_display())
        {
            core.end(id, EndReason::Finished, cx);
        }
    });
    json!({
        "ended": true,
        "displayKind": "user",
        "note": "Detached from the user's screen. No window was closed or moved.",
    })
}

fn ends_here<H>(d: &crate::model::Display<H>, binding: &DisplayBinding) -> Option<HashSet<u32>> {
    if d.lifetime != binding.lifetime
        || !d.is_virtual()
        || d.is_ended()
        || binding
            .session
            .as_deref()
            .is_some_and(|s| d.session() != Some(s))
    {
        return None;
    }
    Some(d.returned.iter().chain(d.given.iter()).copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Disposition, Record, Rect};
    use agent_screen_model::presence::Presence;
    use std::collections::{BTreeMap, BTreeSet};

    fn win(
        id: u32,
        pid: i32,
        app: &str,
        title: &str,
        layer: i64,
        off_display: bool,
    ) -> windows::Window {
        windows::Window {
            target: WindowTarget { pid, window_id: id },
            app: app.into(),
            title: title.into(),
            bounds: Rect::new(10.0, 20.0, 300.0, 200.0),
            layer,
            off_display,
        }
    }

    fn rec(id: u32, pid: i32, origin: Origin, disposition: Option<Disposition>) -> Record {
        Record {
            target: WindowTarget { pid, window_id: id },
            origin,
            disposition,
            home: None,
            left: false,
            pending_recovery: false,
            proven: false,
        }
    }

    fn fixture() -> EndDisplayTransaction {
        let shown = vec![
            win(10, 1, "Safari", "Editor", 0, false),
            win(11, 2, "Preview", "Off-Edge", 8, true),
            win(20, 3, "Notes", "Draft", 0, false),
            win(21, 4, "Mail", "Inbox", 0, false),
            win(22, 5, "Slack", "Stuck Sheet", 3, false),
            win(23, 6, "Finder", "Taking Back", 0, false),
        ];
        let away = vec![(
            win(12, 7, "Terminal", "Hidden Dock", 0, false),
            Presence::Minimized,
        )];
        let records = BTreeMap::from([
            (10, rec(10, 1, Origin::Launched, Some(Disposition::Keep))),
            (11, rec(11, 2, Origin::Placed, None)),
            (12, rec(12, 7, Origin::Launched, Some(Disposition::Close))),
            (20, rec(20, 3, Origin::HandedOver, None)),
            (21, rec(21, 4, Origin::HandedOver, None)),
            (22, rec(22, 5, Origin::HandedOver, None)),
        ]);
        let started = BTreeSet::from([1, 7]);
        // Window 23 is already in `not_its` (its Take Back removed its record)
        // AND in `in_flight_handovers` while placement is still running.
        let not_its = HashSet::from([23]);
        let in_flight = FxHashMap::from_iter([(23, 6)]);
        let seed = build_end_seed(&shown, &away, &records, &started, &not_its, &in_flight);
        assert_eq!(
            seed.handover_apps.get(&23).map(String::as_str),
            Some("Finder")
        );
        EndDisplayTransaction::new(
            7,
            1,
            EndReason::Finished,
            Some("s1".into()),
            seed.review_windows,
            [
                (
                    WindowTarget {
                        pid: 3,
                        window_id: 20,
                    },
                    Some("Notes".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 4,
                        window_id: 21,
                    },
                    Some("Mail".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 5,
                        window_id: 22,
                    },
                    Some("Slack".into()),
                    false,
                ),
                (
                    WindowTarget {
                        pid: 6,
                        window_id: 23,
                    },
                    Some("Finder".into()),
                    false,
                ),
            ],
        )
    }

    #[test]
    fn the_reply_lists_only_the_agents_own_windows_for_review() {
        let mut tx = fixture();
        let early = end_transaction_reply(&tx);
        assert_eq!(early["ended"], json!(true));
        assert_eq!(early["displayKind"], json!("virtual"));
        assert_eq!(early["state"], json!("returning"));
        assert_eq!(
            early["review"],
            json!([
                { "windowId": 10, "app": "Safari", "origin": "launched", "disposition": "keep" },
                {
                    "windowId": 12, "app": "Terminal", "origin": "launched",
                    "disposition": "close", "offScreen": "minimized",
                },
            ])
        );

        tx.confirm_returned(20).unwrap();
        tx.confirm_transit(21, 9).unwrap();
        tx.fail(22, "window stayed on display").unwrap();
        tx.confirm_returned(23).unwrap();

        let settled = end_transaction_reply(&tx);
        assert_eq!(settled["state"], json!("failed"));
        assert_eq!(settled["returned"], json!([20, 23]));
        assert_eq!(settled["transit"], json!([21]));
        assert_eq!(settled["transitDisplayId"], json!(9));
        assert_eq!(settled["failed"][0]["windowId"], json!(22));
    }

    #[test]
    fn an_in_flight_return_does_not_take_a_replacement_windows_name() {
        let seed = build_end_seed(
            &[win(23, 9, "Replacement", "", 0, false)],
            &[],
            &BTreeMap::new(),
            &BTreeSet::new(),
            &HashSet::from([23]),
            &FxHashMap::from_iter([(23, 6)]),
        );
        assert!(!seed.handover_apps.contains_key(&23));
    }

    #[test]
    fn failed_replies_keep_the_owner_captured_for_the_exact_window() {
        let records = [
            rec(20, 3, Origin::HandedOver, None),
            rec(21, 4, Origin::HandedOver, None),
            rec(22, 5, Origin::HandedOver, None),
        ];
        let mut seed = EndSeed::default();
        let owners = std::collections::HashMap::from([
            (records[0].target, "Notes".into()),
            (
                WindowTarget {
                    window_id: 21,
                    pid: 9,
                },
                "Other owner".into(),
            ),
            (
                WindowTarget {
                    window_id: 23,
                    pid: 5,
                },
                "Reused PID".into(),
            ),
        ]);
        seed_owners(&mut seed, records.iter(), &owners);
        let mut tx = EndDisplayTransaction::new(
            7,
            1,
            EndReason::Finished,
            None,
            vec![],
            records.iter().map(|r| {
                (
                    r.target,
                    seed.handover_apps.get(&r.target.window_id).cloned(),
                    false,
                )
            }),
        );
        for record in &records {
            tx.fail(record.target.window_id, "stayed").unwrap();
        }
        let reply = end_transaction_reply(&tx);
        assert_eq!(reply["failed"][0]["app"], "Notes");
        assert!(reply["failed"][1]["app"].is_null());
        assert!(reply["failed"][2]["app"].is_null());
    }

    #[test]
    fn a_claimed_panel_is_listed_once_it_returned() {
        let shown = vec![
            win(20, 3, "Preview", "Photo", 0, false),
            win(24, 3, "Preview", "Open", 8, false),
        ];
        let records = BTreeMap::from([(20, rec(20, 3, Origin::HandedOver, None))]);
        let seed = build_end_seed(
            &shown,
            &[],
            &records,
            &BTreeSet::new(),
            &HashSet::new(),
            &FxHashMap::default(),
        );
        let target = |window_id| WindowTarget { pid: 3, window_id };
        let mut tx = EndDisplayTransaction::new(
            7,
            1,
            EndReason::Finished,
            None,
            seed.review_windows,
            [(target(20), Some("Preview".into()), false)],
        );
        tx.track_deferred_handover(target(24), Some("Preview".into()));
        tx.confirm_returned(20).unwrap();

        let returning = end_transaction_reply(&tx);
        assert_eq!(returning["review"], json!([]));
        assert_eq!(returning["returning"], json!([24]));
        assert_eq!(returning["returned"], json!([20]));

        let mut stayed = tx.clone();
        stayed.fail(24, "Preview is waiting").unwrap();
        let failed = end_transaction_reply(&stayed);
        assert_eq!(
            failed["failed"],
            json!([{ "windowId": 24, "app": "Preview", "reason": "Preview is waiting" }])
        );
        assert_eq!(failed["returned"], json!([20]));

        tx.confirm_returned(24).unwrap();
        let returned = end_transaction_reply(&tx);
        assert_eq!(returned["state"], json!("returned"));
        assert_eq!(returned["returned"], json!([20, 24]));
    }

    #[test]
    fn a_handed_over_panel_left_for_review_is_listed_once() {
        let shown = vec![
            win(20, 3, "Preview", "Photo", 0, false),
            win(24, 3, "Preview", "Open", 8, false),
        ];
        let handed_over = |id| (id, rec(id, 3, Origin::HandedOver, None));
        let seed = build_end_seed(
            &shown,
            &[],
            &BTreeMap::from([handed_over(20), handed_over(24)]),
            &BTreeSet::new(),
            &HashSet::new(),
            &FxHashMap::default(),
        );
        assert!(seed.review_windows.is_empty());
        let handover = |window_id| {
            let target = WindowTarget { pid: 3, window_id };
            (target, Some("Preview".into()), false)
        };
        let mut tx = EndDisplayTransaction::new(
            7,
            1,
            EndReason::Finished,
            None,
            seed.review_windows,
            [handover(20), handover(24)],
        );
        tx.fail(20, "stayed").unwrap();
        let panel = ReviewWindow {
            window_id: 24,
            app: Some("Preview".into()),
            origin: "handedOver".into(),
            disposition: None,
            off_screen: None,
        };
        tx.release(panel).unwrap();
        let mut late = tx.clone();
        let reply = end_transaction_reply(&tx);
        assert_eq!(reply["review"][0]["windowId"], json!(24));
        assert_eq!(reply["failed"].as_array().unwrap().len(), 1);
        assert_eq!(reply["review"].as_array().unwrap().len(), 1);

        // Another panel opened after the look at the end.
        late.add_review(ReviewWindow {
            window_id: 25,
            app: Some("Preview".into()),
            origin: "unknown".into(),
            disposition: None,
            off_screen: None,
        });
        let reply = end_transaction_reply(&late);
        assert_eq!(reply["review"][1]["windowId"], json!(25));
        assert_eq!(reply["review"].as_array().unwrap().len(), 2);
    }
}
