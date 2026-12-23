//! Window lists, dispositions, frames, and Placement within one Agent Session.

pub(super) mod follow;
pub(in crate::control::agent) mod hosted_panel;
pub(super) mod opened;
pub(super) mod place;
pub(super) mod place_lifecycle;
pub(super) mod recovery;
pub(super) mod reopen;
pub(super) mod strays;

use self::place_lifecycle::{ReopenCheck, guard_placed_with, place_and_hold_for_lifetime_with};
use self::reopen::reopened_token;
use self::strays::{app_followed, strays};
use super::Args;
use super::access::request::same_lifetime_in;
use super::displays::lifetime::{display, ended_during_lifetime_in};
use super::screenshot::display_scale;
use super::user_display::{DisplayBinding, display_binding, live_user_display_guard};
use crate::control::off;
use crate::control::server::{ControlError, Reply};
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{
    DisplayId, Disposition, FrameRequest, Origin, Rect, WindowTarget, frame_in_shot,
};
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Apply only an explicit frame request. The callback is the real AX writer
/// in `frame_window` and an offline capture in the geometry regression tests.
pub(super) fn apply_frame_request(
    asked: FrameRequest,
    current: Rect,
    area: Rect,
    scale: f64,
    reserved_top: f64,
    set: impl FnOnce(Rect) -> Result<(), String>,
) -> Result<bool, String> {
    if asked.is_empty() {
        return Ok(false);
    }
    let frame = asked.resolve_with_top_inset(current, area, scale, reserved_top);
    set(frame)?;
    Ok(frame != asked.resolve(current, area, scale))
}

fn settle_after_write(
    target: WindowTarget,
    before: Rect,
    refused: Option<Rect>,
    area: Rect,
) -> Result<Rect, String> {
    // Some apps, Electron's among them, answer a resize a moment
    // later: wait until two reads agree, up to half a second. An app
    // that answered with an error may be busy, with writes still
    // queued while its window stands still, so for it wait up to
    // 1.5 s while the window still has the frame it had.
    let reads = if refused.is_some() { 30 } else { 10 };
    let now = || windows::find(target.window_id).map(|w| w.bounds);
    let closed = || "the window closed".to_string();
    let mut last = None;
    for _ in 0..reads {
        std::thread::sleep(Duration::from_millis(50));
        let read = now().ok_or_else(closed)?;
        let steady = last == Some(read);
        last = Some(read);
        let unchanged = refused.is_some_and(|frame| {
            agent_screen_model::placement::frame_write(before, frame, read)
                == agent_screen_model::placement::FrameWrite::Unchanged
        });
        if steady && !unchanged {
            break;
        }
    }
    let bounds = last.unwrap_or(before);
    let centre = (
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    );
    if !area.contains(centre) {
        return Err("the app moved the window off the display after the frame was set".to_string());
    }
    Ok(bounds)
}

/// An error from the app says only that some write failed: the frame the
/// window settled at says what it did (#167).
fn check_refused_write(
    target: WindowTarget,
    before: Rect,
    frame: Rect,
    bounds: Rect,
    (area, scale): (Rect, f64),
) -> Result<(), String> {
    let write = agent_screen_model::placement::frame_write(before, frame, bounds);
    tracing::info!(
        "window {}: the app answered a frame write with an error; {write:?}, at {bounds:?} for {frame:?}",
        target.window_id
    );
    if write == agent_screen_model::placement::FrameWrite::Unchanged {
        if let Some(why) = ax::lock_shield_error_message() {
            return Err(format!("could not set the window's frame: {why}"));
        }
        let kept = frame_in_shot(bounds, area, scale);
        return Err(format!(
            "could not set the window's frame: the app rejected the change, and the window kept its frame x {}, y {}, width {}, height {}",
            kept.x, kept.y, kept.width, kept.height
        ));
    }
    Ok(())
}

/// Give a window on display `id` the frame the agent asked for, if any, and
/// say where it ended up, in screenshot pixels: apps hold to their own
/// minimum and maximum sizes.
pub(super) async fn frame_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let scale = display_scale(core, id, cx);
    // A window the user took back is theirs: no frame of the agent's
    // follows it home. A Take Back after this read bumps the count, and
    // the write in the window's lane then doesn't happen. Also verify the
    // display lifetime and capture its live flag so a write waiting on the
    // window lane aborts if the display ended, entered Review, or entered
    // Takeover.
    let (taken_back, forwarder, live_flag) = core.update(cx, |c, _| {
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            return Err(ended_during_lifetime_in(c, id, initial));
        };
        let taken_back = c
            .displays
            .get(id)
            .is_none_or(|d| d.returned.contains(&target.window_id));
        Ok((taken_back, c.forwarder(id), live_flag))
    })?;
    if taken_back && !asked.is_empty() {
        return Err(ControlError::failed(
            "the user took the window back; it stays where they put it",
        ));
    }
    let seen = windows::times_returned(target.window_id);
    // Use the same main-thread policy as outside_menu_bar, not a second
    // hard-coded strip height. Empty frame requests still leave it unchanged.
    let reserved_top = crate::mac::menubar_height(id);
    let frame_live = live_flag.clone();
    let frame_forwarder = forwarder.clone();
    let frame = off(cx, move || {
        let area = cg::display_bounds(id);
        let now = || windows::find(target.window_id).map(|w| w.bounds);
        let closed = || "the window closed".to_string();
        let mut bounds = now().ok_or_else(closed)?;
        let before = bounds;
        // The frame written, when the app answered the write with an error.
        let mut refused = None;
        let constrained = apply_frame_request(asked, bounds, area, scale, reserved_top, |frame| {
            // `true` when the window had no AX element: the lock shield is
            // checked after the lane is released, as that may take 300 ms.
            let no_window = windows::write_frame_unless_returned(target.window_id, seen, || {
                let still_valid = || {
                    frame_live.load(std::sync::atomic::Ordering::Acquire)
                        && !frame_forwarder.agent_stopped()
                };
                if !still_valid() {
                    return Err("the display ended".to_string());
                }
                match ax::set_frame_asked_if(target, frame, still_valid) {
                    Err(ax::MoveError::Rejected) => refused = Some(frame),
                    Err(ax::MoveError::Cancelled) => return Err("the display ended".to_string()),
                    Err(ax::MoveError::NoWindow) => return Ok(true),
                    Err(e) => return Err(format!("could not set the window's frame: {e}")),
                    Ok(()) => {}
                }
                Ok(false)
            })?;
            if no_window {
                // The primitive doesn't check the lock shield (the Viewer's
                // drag recovery calls it too): ask here (#423).
                let why = ax::lock_shield_error_message().unwrap_or("no such window");
                return Err(format!("could not set the window's frame: {why}"));
            }
            Ok(())
        })?;
        if !asked.is_empty() {
            bounds = settle_after_write(target, before, refused, area)?;
        }
        if let Some(frame) = refused {
            check_refused_write(target, before, frame, bounds, (area, scale))?;
        }
        Ok::<_, String>((frame_in_shot(bounds, area, scale), constrained))
    })
    .await;
    let (frame, constrained) = frame.map_err(ControlError::failed)?;
    core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(())
    })?;
    core.update(cx, |c, _| {
        if let Some(d) = c.displays.get_mut(id) {
            _ = d.set_pending_recovery(target.window_id, false);
        }
    });
    if forwarder.agent_stopped() {
        return Err(ControlError::takeover(format!(
            "the user took over display {id}; the window was not raised. Call wait_for_control to wait until they hand it back."
        )));
    }
    // A window the agent placed goes above its app's other windows on the
    // display, as a click on it would put it (#342): a child window an app
    // opened behind its main window, or one moved here from the user's
    // screen, is otherwise only in get_window_state, not in a screenshot.
    if !taken_back {
        let raise_live = live_flag.clone();
        let raise_forwarder = forwarder.clone();
        let raised = off(cx, move || {
            windows::raise_on_display_if(target, id, seen, || {
                raise_live.load(std::sync::atomic::Ordering::Acquire)
                    && !raise_forwarder.agent_stopped()
            })
        })
        .await;
        if raised != agent_screen_model::placement::RaiseStep::Front {
            tracing::info!(
                "window {}: placed on display {id}, not raised: {raised:?}",
                target.window_id
            );
        }
    }
    Ok(Map::from_iter([
        ("frameConstrained".into(), json!(constrained)),
        (
            "window".into(),
            json!({
                "x": crate::num::round_i64(frame.x),
                "y": crate::num::round_i64(frame.y),
                "width": crate::num::round_i64(frame.width),
                "height": crate::num::round_i64(frame.height),
            }),
        ),
    ]))
}

/// `place_window` for a window on `from`, another live display of the same
/// Agent Session: a Placement between the session's own displays, never a
/// Window Request. The window's record goes with it, so a Handover stays a
/// Handover and still goes home when its new display ends (ADR 0016).
pub(super) async fn move_between_own(
    core: &Entity<Core>,
    from: DisplayId,
    to: DisplayId,
    to_initial: Option<(crate::model::DisplayKind, u64)>,
    target: WindowTarget,
    asked: FrameRequest,
    cx: &mut AsyncApp,
) -> Reply {
    if core.read_with(cx, |c, _| c.displays.get(from).is_some_and(|d| d.takeover)) {
        return Err(ControlError::takeover(format!(
            "window {} is on your display {from}, which the user is operating. Call wait_for_control on display {from}, or ask the user to hand it back",
            target.window_id
        )));
    }
    let moved = core.update(cx, |c, cx| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        cx.notify();
        c.window_left(from, target.window_id);
        c.displays
            .move_between(from, to, target, true)
            .map_err(ControlError::failed)
    })?;
    let captured_reopen_token = reopened_token(target);
    let move_reopen = match captured_reopen_token {
        Some(token) => ReopenCheck::TokenFrom {
            token,
            from,
            allow_from_source: true,
        },
        None => ReopenCheck::None,
    };
    if let Err(e) = place_and_hold_for_lifetime_with(
        core,
        target,
        to,
        to_initial,
        None,
        None,
        None,
        Some(moved.to_serial),
        None,
        move_reopen,
        cx,
    )
    .await
    {
        let same_lt_now = core.read_with(cx, |c, _| same_lifetime_in(c, to, to_initial));
        let physically_on_to =
            same_lt_now && off(cx, move || windows::physically_on_display(to, target)).await;
        let ended_err = core.update(cx, |c, cx| {
            let same_lt = same_lifetime_in(c, to, to_initial);
            let same_live =
                to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt));
            c.displays.placed(&moved);
            if same_lt && !physically_on_to {
                c.displays.undo_move(moved);
                cx.notify();
            }
            (!same_live).then(|| ended_during_lifetime_in(c, to, to_initial))
        });
        if let Some(err) = ended_err {
            return Err(err);
        }
        // It may have landed all the same, and then kept its record there.
        app_followed(core, to, target, physically_on_to, cx).await;
        return Err(ControlError::failed(format!(
            "could not move window {} from display {from}: {e}",
            target.window_id
        )));
    }
    core.update(cx, |c, _| c.displays.placed(&moved));
    app_followed(core, to, target, true, cx).await;
    core.read_with(cx, |c, _| {
        if !to_initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(to, lt)) {
            return Err(ended_during_lifetime_in(c, to, to_initial));
        }
        Ok(())
    })?;
    tracing::info!(
        "window {} moved from display {from} to display {to}, both of one session",
        target.window_id
    );
    guard_placed_with(core, target, to, None, None, captured_reopen_token, cx);
    let mut reply = frame_window(core, to, to_initial, target, asked, cx).await?;
    reply.insert("movedFrom".into(), json!(from));
    Ok(reply)
}

pub(super) async fn list_strays(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
        return Ok(json!({ "windows": [] }));
    }
    let list: Vec<Value> = strays(core, id, cx)
        .await
        .iter()
        .map(windows::Window::json)
        .collect();
    Ok(json!({ "windows": list }))
}

async fn list_user_windows(
    core: &Entity<Core>,
    id: DisplayId,
    binding: &DisplayBinding,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    live_user_display_guard(core, binding, cx)?;
    let scale = display_scale(core, id, cx);
    let shown = off(cx, move || windows::on_user_display(id)).await;
    live_user_display_guard(core, binding, cx)?;
    let list: Vec<Value> = shown
        .iter()
        .map(|w| {
            let mut json = w.display_json(scale);
            if agent_screen_model::alerts::is_system_window(
                app::bundle_id(w.target.pid).as_deref(),
                &w.app,
            ) {
                json["systemDialog"] = json!(true);
            }
            json
        })
        .collect();
    Ok(json!({
        "windows": list,
        "scale": scale,
        "displayKind": "user",
        "autonomyMode": crate::autonomy::mode().as_str(),
    }))
}

pub(super) async fn list_windows(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        return list_user_windows(core, id, &binding, cx).await;
    }
    let (records, started, not_its) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| {
                // Windows the user took back or gave away: never
                // listed as the display's, wherever they are.
                let not_its: std::collections::HashSet<u32> =
                    d.returned.iter().chain(d.given.iter()).copied().collect();
                (d.records.clone(), d.started.clone(), not_its)
            })
            .unwrap_or_default()
    });
    let scale = display_scale(core, id, cx);
    // The display's windows that show nowhere now stay listed, with
    // why: minimized, their app hidden, or on another Space.
    let recorded: Vec<_> = records.values().map(|r| r.target).collect();
    let recorded_ids: std::collections::HashSet<u32> = records.keys().copied().collect();
    let (shown, away, system, on_screen) = off(cx, move || {
        let shown = windows::on_display(id);
        let ids = shown.iter().map(|w| w.target.window_id).collect();
        let away = windows::held_off_screen(id, &recorded, &ids, &not_its);
        // Windows no one placed here that belong to macOS itself,
        // as a crash report that opened on the display (#342).
        let system: std::collections::HashSet<u32> = shown
            .iter()
            .filter(|w| !recorded_ids.contains(&w.target.window_id))
            .filter(|w| {
                agent_screen_model::alerts::is_system_window(
                    app::bundle_id(w.target.pid).as_deref(),
                    &w.app,
                )
            })
            .map(|w| w.target.window_id)
            .collect();
        let on_screen = cg::on_screen_ids();
        (shown, away, system, on_screen)
    })
    .await;
    let advice: Vec<String> = away
        .iter()
        .filter_map(|(w, p)| p.advice(i64::from(w.target.window_id), id))
        .map(|advice| format!("{advice}."))
        .collect();
    let pending_by_pid = pending_recovery_groups(&records);
    let active_pending = off(cx, move || live_pending_windows(pending_by_pid)).await;
    let away_json = away.iter().filter_map(|(w, p)| {
        let mut json = w.off_screen_json(p.off_screen()?);
        let record = records.get(&w.target.window_id);
        let unrecorded = if started.contains(&w.target.pid) {
            "launched"
        } else {
            "unknown"
        };
        json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
        json["disposition"] = json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
        if record.is_some_and(|r| r.pending_recovery)
            && active_pending.contains(&w.target.window_id)
        {
            json["pendingRecovery"] = json!(true);
        }
        Some(json)
    });
    // A turn other than `use` on the window's row (ADR 0030).
    let turns: std::collections::HashMap<u32, &'static str> = core.read_with(cx, |c, _| {
        c.displays
            .turns
            .slots()
            .filter(|(_, s)| s.holder == id && s.turn != window_turn::Turn::Use)
            .map(|(&w, s)| (w, s.turn.as_str()))
            .collect()
    });
    let list: Vec<Value> = shown
        .iter()
        .map(|w| {
            let mut json = w.display_json(scale);
            if let Some(turn) = turns.get(&w.target.window_id) {
                json["turn"] = json!(turn);
            }
            let record = records.get(&w.target.window_id);
            // A further window of an app the agent started, which its
            // catch moved here, is as launched as the first.
            let unrecorded = if started.contains(&w.target.pid) {
                "launched"
            } else {
                "unknown"
            };
            json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
            json["disposition"] =
                json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
            if system.contains(&w.target.window_id) && !started.contains(&w.target.pid) {
                json["systemDialog"] = json!(true);
            }
            json
        })
        .chain(away_json)
        .collect();
    let system_notes: Vec<String> = shown
        .iter()
        .filter(|w| system.contains(&w.target.window_id) && !started.contains(&w.target.pid))
        .map(|w| agent_screen_model::placement::system_window_note(w.target.window_id, &w.app))
        .collect();
    let mut reply = json!({
        "windows": list,
        "scale": scale,
        "autonomyMode": crate::autonomy::mode().as_str(),
    });
    let pending_recovery = pending_recovery_entries(&records, &active_pending, &on_screen, id);
    // list_windows shows the reply as it is: the note says it.
    let mut notes = Vec::new();
    notes.extend(advice);
    notes.extend(system_notes);
    if !pending_recovery.is_empty() {
        notes.extend(
            pending_recovery
                .iter()
                .filter_map(|entry| entry["instruction"].as_str().map(str::to_owned)),
        );
        reply["pendingRecovery"] = json!(pending_recovery);
    }
    if !notes.is_empty() {
        reply["note"] = json!(notes.join(" "));
    }
    Ok(reply)
}

fn pending_recovery_groups(
    records: &std::collections::BTreeMap<u32, crate::model::Record>,
) -> std::collections::HashMap<i32, std::collections::HashSet<u32>> {
    records
        .iter()
        .filter(|(_, record)| record.pending_recovery)
        .fold(
            std::collections::HashMap::new(),
            |mut grouped, (window, record)| {
                grouped
                    .entry(record.target.pid)
                    .or_default()
                    .insert(*window);
                grouped
            },
        )
}

fn live_pending_windows(
    pending_by_pid: std::collections::HashMap<i32, std::collections::HashSet<u32>>,
) -> std::collections::HashSet<u32> {
    let mut active = std::collections::HashSet::new();
    for (pid, pending) in pending_by_pid {
        // SAFETY: kill with signal 0 only checks whether the named PID exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            continue;
        }
        match ax::windows_quick_status(pid) {
            Some(status) if !status.incomplete => {
                active.extend(
                    status
                        .windows
                        .into_iter()
                        .filter(|w| w.role != ax::QuickRole::Other && pending.contains(&w.id))
                        .map(|w| w.id),
                );
            }
            Some(_) | None => active.extend(pending),
        }
    }
    active
}

fn pending_recovery_entries(
    records: &std::collections::BTreeMap<u32, crate::model::Record>,
    active_pending: &std::collections::HashSet<u32>,
    on_screen: &std::collections::HashSet<u32>,
    id: DisplayId,
) -> Vec<Value> {
    records
        .iter()
        .filter(|(window, record)| {
            record.pending_recovery
                && active_pending.contains(window)
                && !on_screen.contains(window)
        })
        .map(|(window, record)| {
            json!({
                "windowId": window,
                "pid": record.target.pid,
                "instruction": format!(
                    "Call place_window with window_id {window} to bring this hidden window onto display {id}; Agent Screen shows its app only after placement is confirmed."
                ),
            })
        })
        .collect()
}

pub(super) async fn set_disposition(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    // Only a turn or purpose: `handle` applies it as the call ends (ADR 0030, #412).
    let (wanted, disposition) = match super::wire::set_disposition_params(p)? {
        super::wire::SetDispositionParams::TurnOnly => {
            // A window this display has no say in fails as the turn is
            // applied, in the same step (#542).
            return Ok(json!({}));
        }
        super::wire::SetDispositionParams::Disposition {
            window_id,
            disposition,
        } => (window_id, disposition),
    };
    let window = off(cx, move || {
        let w = wanted?;
        windows::on_display(id)
            .into_iter()
            .find(|x| i64::from(x.target.window_id) == w)
    })
    .await
    .ok_or_else(|| {
        ControlError::not_found(format!(
            "no window with that id on display {id}; call list_windows for its windows"
        ))
    })?;
    let handed_over = core.update(cx, |c, cx| {
        let d = c.displays.get_mut(id)?;
        d.set_disposition(window.target, disposition);
        cx.notify();
        Some(d.records[&window.target.window_id].origin == Origin::HandedOver)
    });
    Ok(json!({ "handedOver": handed_over.unwrap_or(false) }))
}
