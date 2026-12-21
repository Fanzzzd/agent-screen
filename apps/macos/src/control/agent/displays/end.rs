//! Ending Agent Displays and awaiting / reporting explicit `end_display`
//! transaction state.

use super::super::Args;
use super::super::user_display::DisplayBinding;
use super::lifetime::{ended_during_lifetime_in, ended_error};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::{Core, EndSeed};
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
                    let seed = build_end_seed(&shown, &away, &d.records, &d.started, &not_its);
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

fn build_end_seed(
    shown: &[windows::Window],
    away: &[(windows::Window, agent_screen_model::presence::Presence)],
    records: &std::collections::BTreeMap<u32, crate::model::Record>,
    started: &std::collections::BTreeSet<i32>,
    not_its: &HashSet<u32>,
) -> EndSeed {
    let mut review_windows = Vec::new();
    let mut handover_apps = FxHashMap::default();
    let mut seen_review = FxHashSet::default();

    let origin_of = |w: &windows::Window| {
        let record = records.get(&w.target.window_id);
        let unrecorded = if started.contains(&w.target.pid) {
            "launched"
        } else {
            "unknown"
        };
        (record, record.map_or(unrecorded, |r| r.origin.as_str()))
    };

    for w in shown {
        let wid = w.target.window_id;
        if not_its.contains(&wid) {
            continue;
        }
        let (record, origin) = origin_of(w);
        if record.is_some_and(|r| r.origin == Origin::HandedOver) {
            handover_apps.insert(wid, w.app.clone());
            continue;
        }
        if !w.off_display && seen_review.insert(wid) {
            review_windows.push(ReviewWindow {
                window_id: wid,
                app: Some(w.app.clone()),
                origin: origin.into(),
                disposition: record.and_then(|r| r.disposition),
                off_screen: None,
            });
        }
    }

    for (w, presence) in away {
        let wid = w.target.window_id;
        if not_its.contains(&wid) {
            continue;
        }
        let Some(off_screen) = presence.off_screen() else {
            continue;
        };
        let (record, origin) = origin_of(w);
        if record.is_some_and(|r| r.origin == Origin::HandedOver) {
            handover_apps.insert(wid, w.app.clone());
            continue;
        }
        if seen_review.insert(wid) {
            review_windows.push(ReviewWindow {
                window_id: wid,
                app: Some(w.app.clone()),
                origin: origin.into(),
                disposition: record.and_then(|r| r.disposition),
                off_screen: Some(off_screen.into()),
            });
        }
    }

    EndSeed {
        review_windows,
        handover_apps,
    }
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
    let _ = futures::future::select(rx, timer).await;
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

/// Format an [`EndDisplayTransaction`] for the control socket reply (ADR 0005).
///
/// Includes explicit transaction state and disjoint window buckets (`review`,
/// `returning`, `returned`, `transit`, `failed`) plus a backwards-compatible
/// `windows` array that contains review windows and confirmed-returned
/// handovers only so older `AgentScreen mcp` pipes never misreport unconfirmed,
/// transit, or failed handovers as returned.
pub(crate) fn end_transaction_reply(tx: &EndDisplayTransaction) -> Value {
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
    let mut compat_windows = review_windows.clone();
    for &wid in &summary.returned {
        let app = tx.handovers.get(&wid).and_then(|h| h.app.as_deref());
        compat_windows.push(json!({
            "windowId": wid,
            "app": app,
            "origin": "handedOver",
            "disposition": Value::Null,
        }));
    }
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
