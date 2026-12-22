//! Ending Agent Displays and awaiting / reporting explicit `end_display`
//! transaction state.

use super::super::Args;
use super::super::user_display::DisplayBinding;
use super::lifetime::{ended_during_lifetime_in, ended_error};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::{CompatWindowEntry, Core, EndSeed};
use crate::mac::{cg, windows};
use crate::model::{
    DisplayId, DisplayKind, Displays, Disposition, EndReason, Origin, WindowTarget,
};
use agent_screen_model::end_transaction::{EndDisplayTransaction, EndTransactions, ReviewWindow};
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
        let binding = DisplayBinding {
            id,
            kind: d.kind,
            lifetime: d.lifetime,
            session: d.owner.as_ref().map(|o| o.session_key.clone()),
            ended: d.ended,
        };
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

pub(in crate::control::agent) async fn end_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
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
            not_its: pre_not_its,
        } => {
            let scale = super::super::screenshot::display_scale(core, id, cx);
            let (shown, away) = off(cx, move || {
                let shown = windows::on_display(id);
                let ids = shown.iter().map(|w| w.target.window_id).collect();
                let away = windows::held_off_screen(id, &recorded, &ids, &pre_not_its);
                (shown, away)
            })
            .await;
            let lifetime = core.update(cx, |core, cx| {
                if let Some(d) = core.displays.get(id)
                    && let Some(not_its) = ends_here(d, &binding)
                {
                    let lt = d.lifetime;
                    let mut in_flight_handovers: FxHashSet<u32> = core
                        .in_flight_returning_handovers(id, lt)
                        .into_iter()
                        .filter(|w| {
                            d.returned_records
                                .get(w)
                                .is_some_and(|r| r.origin == Origin::HandedOver)
                        })
                        .collect();
                    for w in core.displays.turn_leaving(id) {
                        if core.displays.turns.slot(w).is_some_and(|s| {
                            s.moving
                                && s.holder == id
                                && s.moving_origin == Some(Origin::HandedOver)
                        }) {
                            in_flight_handovers.insert(w);
                        }
                    }
                    let seed = build_end_seed(
                        &shown,
                        &away,
                        scale,
                        &d.records,
                        &d.started,
                        &not_its,
                        &in_flight_handovers,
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

pub(crate) fn build_end_seed(
    shown: &[windows::Window],
    away: &[(windows::Window, agent_screen_model::presence::Presence)],
    scale: f64,
    records: &std::collections::BTreeMap<u32, crate::model::Record>,
    started: &std::collections::BTreeSet<i32>,
    not_its: &HashSet<u32>,
    in_flight_handovers: &FxHashSet<u32>,
) -> EndSeed {
    let mut seed = EndSeed::default();
    let mut seen_review = FxHashSet::default();
    let mut push_window = |w: &windows::Window, off_screen: Option<&str>| {
        let wid = w.target.window_id;
        let base_json = || match off_screen {
            Some(why) => w.off_screen_json(why),
            None => w.display_json(scale),
        };
        if in_flight_handovers.contains(&wid) {
            seed.handover_apps.insert(wid, w.app.clone());
            let mut json = base_json();
            json["origin"] = json!("handedOver");
            json["disposition"] = Value::Null;
            seed.compat_windows.push(CompatWindowEntry {
                window_id: wid,
                is_handover: true,
                json,
            });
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
        let mut json = base_json();
        json["origin"] = json!(origin);
        json["disposition"] = json!(disposition.map(Disposition::as_str));
        if record.is_some_and(|r| r.origin == Origin::HandedOver) {
            seed.handover_apps.insert(wid, w.app.clone());
            seed.compat_windows.push(CompatWindowEntry {
                window_id: wid,
                is_handover: true,
                json,
            });
            return;
        }
        seed.compat_windows.push(CompatWindowEntry {
            window_id: wid,
            is_handover: false,
            json,
        });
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
        let compat = c.end_compat_windows.get(&(id, lifetime)).map(Vec::as_slice);
        c.end_transactions
            .get(id, lifetime)
            .map(|tx| end_transaction_reply(tx, compat))
            .ok_or_else(|| ended_during_lifetime_in(c, id, Some((DisplayKind::Virtual, lifetime))))
    })
}

/// Format an [`EndDisplayTransaction`] for the control socket reply (ADR 0005).
///
/// Includes explicit transaction state and disjoint window buckets (`review`,
/// `returning`, `returned`, `transit`, `failed`) plus a backwards-compatible
/// `windows` array that preserves legacy `title`, `kind`, scaled bounds,
/// `offDisplay`, and `offScreen` metadata for review windows and confirmed-returned
/// handovers only so older `AgentScreen mcp` pipes never misreport unconfirmed,
/// transit, or failed handovers as returned.
pub(crate) fn end_transaction_reply(
    tx: &EndDisplayTransaction,
    compat: Option<&[CompatWindowEntry]>,
) -> Value {
    let summary = tx.summary();
    let review_windows: Vec<Value> = summary
        .review
        .iter()
        .map(|w| {
            let mut obj = json!({
                "windowId": w.window_id,
                "app": w.app,
                "origin": w.origin,
                "disposition": w.disposition.map(Disposition::as_str),
            });
            if let Some(off_screen) = &w.off_screen {
                obj["offScreen"] = json!(off_screen);
            }
            obj
        })
        .collect();
    let failed: Vec<Value> = summary
        .failed
        .iter()
        .map(|f| {
            json!({
                "windowId": f.window_id,
                "app": f.app,
                "reason": f.reason,
            })
        })
        .collect();
    let compat_windows = if let Some(entries) = compat {
        let returned: FxHashSet<u32> = summary.returned.iter().copied().collect();
        let mut emitted_returned = FxHashSet::default();
        let mut list = Vec::with_capacity(entries.len());
        for entry in entries {
            // A panel claimed after the end was its app's window until then,
            // and a Handover may be a panel that stays for review.
            let claimed = !entry.is_handover && tx.handovers.contains_key(&entry.window_id);
            let for_review = summary
                .review
                .iter()
                .any(|r| r.window_id == entry.window_id);
            if for_review || (!entry.is_handover && !claimed) {
                list.push(entry.json.clone());
            } else if returned.contains(&entry.window_id)
                && emitted_returned.insert(entry.window_id)
            {
                let mut json = entry.json.clone();
                if claimed {
                    json["origin"] = json!("handedOver");
                    json["disposition"] = Value::Null;
                }
                list.push(json);
            }
        }
        for &wid in &summary.returned {
            if emitted_returned.insert(wid) {
                let app = tx.handovers.get(&wid).and_then(|h| h.app.as_deref());
                list.push(json!({
                    "windowId": wid,
                    "app": app,
                    "origin": "handedOver",
                    "disposition": Value::Null,
                }));
            }
        }
        // A panel that opened after the end's look has no entry.
        for (review, json) in summary.review.iter().zip(&review_windows) {
            if !entries.iter().any(|e| e.window_id == review.window_id) {
                list.push(json.clone());
            }
        }
        list
    } else {
        let mut list = review_windows.clone();
        for &wid in &summary.returned {
            let app = tx.handovers.get(&wid).and_then(|h| h.app.as_deref());
            list.push(json!({
                "windowId": wid,
                "app": app,
                "origin": "handedOver",
                "disposition": Value::Null,
            }));
        }
        list
    };
    let mut out = json!({
        "ended": true,
        "displayKind": "virtual",
        "state": summary.state.as_str(),
        "review": review_windows,
        "returning": summary.returning,
        "returned": summary.returned,
        "transit": summary.transit,
        "failed": failed,
        "windows": compat_windows,
    });
    if let Some(transit_display) = summary.transit_display {
        out["transitDisplayId"] = json!(transit_display);
    }
    out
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
    use crate::model::{Record, Rect};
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
        }
    }

    fn compat_fixture() -> (EndDisplayTransaction, Vec<CompatWindowEntry>) {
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
        let in_flight = FxHashSet::from_iter([23]);
        let seed = build_end_seed(&shown, &away, 2.0, &records, &started, &not_its, &in_flight);
        assert_eq!(
            seed.handover_apps.get(&23).map(String::as_str),
            Some("Finder")
        );
        let tx = EndDisplayTransaction::new(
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
        );
        (tx, seed.compat_windows)
    }

    #[test]
    fn end_transaction_reply_preserves_full_legacy_ndjson_shape_for_eligible_windows() {
        let (mut tx, compat_entries) = compat_fixture();

        // While all handovers are returning, `windows` includes only the 3 non-handover
        // entries with full legacy fields (scaled bounds, title, kind, offDisplay, offScreen).
        let early = end_transaction_reply(&tx, Some(&compat_entries));
        assert_eq!(early["state"], json!("returning"));
        assert_eq!(
            early["windows"],
            json!([
                {
                    "windowId": 10, "app": "Safari", "title": "Editor",
                    "x": 20, "y": 40, "width": 600, "height": 400,
                    "kind": "window", "origin": "launched", "disposition": "keep",
                },
                {
                    "windowId": 11, "app": "Preview", "title": "Off-Edge",
                    "kind": "dialog", "offDisplay": true,
                    "origin": "placed", "disposition": null,
                },
                {
                    "windowId": 12, "app": "Terminal", "title": "Hidden Dock",
                    "kind": "window", "offScreen": "minimized",
                    "origin": "launched", "disposition": "close",
                },
            ])
        );

        tx.confirm_returned(20).unwrap();
        tx.confirm_transit(21, 9).unwrap();
        tx.fail(22, "window stayed on display").unwrap();
        tx.confirm_returned(23).unwrap();

        let settled = end_transaction_reply(&tx, Some(&compat_entries));
        assert_eq!(settled["state"], json!("failed"));
        assert_eq!(settled["returned"], json!([20, 23]));
        assert_eq!(settled["transit"], json!([21]));
        assert_eq!(settled["transitDisplayId"], json!(9));
        assert_eq!(settled["failed"][0]["windowId"], json!(22));
        let compat = settled["windows"].as_array().unwrap();
        assert_eq!(compat.len(), 5);
        assert_eq!(
            compat[2],
            json!({
                "windowId": 20, "app": "Notes", "title": "Draft",
                "x": 20, "y": 40, "width": 600, "height": 400,
                "kind": "window", "origin": "handedOver", "disposition": null,
            })
        );
        assert_eq!(
            compat[3],
            json!({
                "windowId": 23, "app": "Finder", "title": "Taking Back",
                "x": 20, "y": 40, "width": 600, "height": 400,
                "kind": "window", "origin": "handedOver", "disposition": null,
            })
        );
        assert_eq!(compat[4]["windowId"], json!(12));
        assert_eq!(compat[4]["offScreen"], json!("minimized"));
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
            1.0,
            &records,
            &BTreeSet::new(),
            &HashSet::new(),
            &FxHashSet::default(),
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

        let ids = |reply: &Value| -> Vec<u64> {
            reply["windows"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|w| w["windowId"].as_u64())
                .collect()
        };
        let returning = end_transaction_reply(&tx, Some(&seed.compat_windows));
        assert_eq!(returning["review"], json!([]));
        assert_eq!(returning["returning"], json!([24]));
        assert_eq!(ids(&returning), vec![20]);

        let mut stayed = tx.clone();
        stayed.fail(24, "Preview is waiting").unwrap();
        let failed = end_transaction_reply(&stayed, Some(&seed.compat_windows));
        assert_eq!(
            failed["failed"],
            json!([{ "windowId": 24, "app": "Preview", "reason": "Preview is waiting" }])
        );
        assert_eq!(ids(&failed), vec![20]);

        tx.confirm_returned(24).unwrap();
        let returned = end_transaction_reply(&tx, Some(&seed.compat_windows));
        assert_eq!(returned["state"], json!("returned"));
        assert_eq!(ids(&returned), vec![20, 24]);
        assert_eq!(returned["windows"][1]["title"], json!("Open"));
        assert_eq!(returned["windows"][1]["origin"], json!("handedOver"));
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
            1.0,
            &BTreeMap::from([handed_over(20), handed_over(24)]),
            &BTreeSet::new(),
            &HashSet::new(),
            &FxHashSet::default(),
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
        let reply = end_transaction_reply(&tx, Some(&seed.compat_windows));
        assert_eq!(reply["review"][0]["windowId"], json!(24));
        assert_eq!(reply["failed"].as_array().unwrap().len(), 1);
        let windows = reply["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["windowId"], json!(24));
        assert_eq!(windows[0]["title"], json!("Open"));

        // Another panel opened after the look for `compat_windows`.
        late.add_review(ReviewWindow {
            window_id: 25,
            app: Some("Preview".into()),
            origin: "unknown".into(),
            disposition: None,
            off_screen: None,
        });
        let reply = end_transaction_reply(&late, Some(&seed.compat_windows));
        assert_eq!(reply["review"][1]["windowId"], json!(25));
        let windows = reply["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[1]["windowId"], json!(25));
    }
}
