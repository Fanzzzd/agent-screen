//! Creation, reuse, and ending of Agent Displays.

pub(super) mod changes;
pub(super) mod lifetime;

use super::Args;
use super::displays::lifetime::{display, ended_error};
use super::screenshot::display_scale;
use super::user_display::{DisplayBinding, display_binding};
use crate::control::off;
use crate::control::server::ControlError;
use crate::control::server::cast;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{
    DEFAULT_SIZE, DisplayId, Disposition, EndReason, Owner, WindowTarget, shot_scale,
};
use agent_screen_model::session::Orphans;
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) async fn create_display(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let session_key = p
        .string("sessionKey")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ControlError::invalid("sessionKey is required"))?;
    if core.read_with(cx, |c, _| c.closed.contains(&connection)) {
        return Err(ControlError::failed("the connection closed"));
    }
    core.update(cx, |c, _| {
        c.sessions.insert(connection, session_key.clone());
    });
    let asked = (p.number("width"), p.number("height"));
    // Another display for the session, beside the ones it has (ADR 0016).
    let new = p.flag("new");
    let orphans = orphans_param(p);
    if !new && let Some(existing) = reuse(core, connection, &session_key, &orphans, asked, cx) {
        return Ok(existing);
    }
    if new && let Err(cap) = core.read_with(cx, |c, _| c.displays.sessions.may_add(&session_key)) {
        return Err(ControlError::failed(cap.message()));
    }
    let width = asked
        .0
        .unwrap_or(DEFAULT_SIZE.0)
        .clamp(640.0, 2560.0)
        .round();
    let height = asked
        .1
        .unwrap_or(DEFAULT_SIZE.1)
        .clamp(480.0, 1600.0)
        .round();
    let clamped = asked.0.is_some_and(|a| (a.round() - width).abs() >= 0.5)
        || asked.1.is_some_and(|a| (a.round() - height).abs() >= 0.5);
    // The model numbers a second display's title as it joins.
    let title = p.string("title").unwrap_or_else(|| "Untitled".into());
    let owner = Owner {
        session_key,
        client: p.string("client").unwrap_or_else(|| "Agent".into()),
        title,
        connection,
    };
    // Where the user's AeroSpace workspaces are, so the guard can put back
    // any the new display takes. With ignored-monitors it takes none.
    // Note where the user's workspaces are while no Agent Display can have
    // taken one. Whether AeroSpace leaves the new display alone shows only
    // once it exists.
    cx.background_executor()
        .spawn(async move {
            if !crate::mac::aerospace::ignores_now()
                && let Some(aerospace) = crate::mac::aerospace::AeroSpace::current()
            {
                aerospace.remember_before_first();
            }
        })
        .await;
    let started = Instant::now();
    // A spare of this size costs macOS nothing; a new display is a
    // reconfiguration every app handles, so agents get only so many.
    // A spare of another size takes this one: a mode change, where a new
    // display would add one more for every later display change to cost.
    let (made, name) = match crate::core::make_display(core, (width, height), cx).await {
        Ok(Some((handle, name))) => (Some(handle), name),
        Ok(None) => (None, String::new()),
        Err(why) => return Err(ControlError::failed(why)),
    };
    // The session may have closed, got a display from a parallel call, or
    // reached its cap from one, while macOS made this one: then this one
    // goes.
    let key = owner.session_key.clone();
    let raced = core.read_with(cx, |c, _| {
        if c.closed.contains(&connection) {
            Some(Err(ControlError::failed("the connection closed")))
        } else if new {
            c.displays
                .sessions
                .may_add(&key)
                .err()
                .map(|cap| Err(ControlError::failed(cap.message())))
        } else {
            None
        }
    });
    if let Some(answer) = raced {
        drop(made);
        return answer;
    }
    // A parallel call made the session's display meanwhile: reuse it as a
    // call after it would, orphans and all.
    if !new && let Some(existing) = reuse(core, connection, &key, &orphans, asked, cx) {
        drop(made);
        return Ok(existing);
    }
    let reply = core
        .update(cx, |c, cx| {
            let id = c.adopt(made?, name, (width, height), Some(owner), cx)?;
            adopt_orphans(c, &key, id, &orphans);
            c.displays.get(id).map(|d| {
                let mut reply = describe(d, false);
                if clamped {
                    reply["note"] = json!(format!(
                        "sizes run from 640×480 to 2560×1600; made it {width}×{height}"
                    ));
                }
                reply
            })
        })
        .ok_or_else(|| {
            ControlError::failed(crate::mac::display::creation_refusal().unwrap_or_else(|| {
                "macOS could not create a virtual display at a verified safe position. No Agent Display was assigned.".into()
            }))
        })?;
    // Answer once the display is where it stays, so a first screenshot
    // shows only the display.
    let id = reply["displayId"]
        .as_u64()
        .and_then(|v| DisplayId::try_from(v).ok())
        .unwrap_or_default();
    let created = started.elapsed().as_millis();
    // Windows macOS put back on the display, of apps adopted above: claimed
    // before AeroSpace takes them for the user's, a second after they show.
    if !orphans.is_empty() {
        claim_adopted_windows(core, id, cx).await;
    }
    // Adoption already verified the position; there is no timeout that
    // can turn a failed parking attempt into a successful reply.
    // Stock AeroSpace may show one of the user's workspaces on the new
    // display until the shell's guard moves it back; their windows must
    // not reach the agent.
    let tucked = started.elapsed().as_millis();
    wait_for_aerospace_to_leave(id, cx).await;
    evacuate_unowned_windows(core, id, cx).await;
    log::debug!(
        "createDisplay {id}: created {created} ms, parked {tucked} ms, clear of the user's workspaces {} ms",
        started.elapsed().as_millis()
    );
    Ok(reply)
}

/// Claims the windows of the apps adopted onto the new display.
async fn claim_adopted_windows(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) {
    let started = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(|d| d.started.clone())
            .unwrap_or_default()
    });
    off(cx, move || {
        for w in windows::on_display(id) {
            if started.contains(&w.target.pid) {
                crate::mac::claims::claim(w.target.window_id, id);
            }
        }
    })
    .await;
}

/// Waits (up to 3 s) until AeroSpace shows none of the user's windows on
/// the new display, when it is going to take workspaces at all.
async fn wait_for_aerospace_to_leave(id: DisplayId, cx: &mut AsyncApp) {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    // Read AeroSpace's state now that the display exists: the user may have
    // started, quit or reconfigured it since Agent Screen last looked.
    let aerospace_takes = cx
        .background_executor()
        .spawn(async move {
            use crate::mac::aerospace;
            aerospace::ignoring_with_display().is_some_and(|i| i != aerospace::Ignoring::Yes)
        })
        .await;
    let Some(screen) = screen.filter(|_| aerospace_takes) else {
        return;
    };
    for _ in 0..30 {
        let clear = cx
            .background_executor()
            .spawn({
                let screen = screen.clone();
                async move {
                    let Some(aerospace) = crate::mac::aerospace::AeroSpace::current() else {
                        return true;
                    };
                    aerospace
                        .visible_windows_on(&screen)
                        .ok()
                        .is_none_or(|windows| windows.is_empty())
                }
            })
            .await;
        if clear {
            break;
        }
        cx.background_executor()
            .timer(Duration::from_millis(100))
            .await;
    }
}

/// Sends the windows that appeared on the new display and belong to no
/// agent back to the user.
async fn evacuate_unowned_windows(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) {
    let on_new = off(cx, move || windows::on_display(id)).await;
    if on_new.is_empty() {
        return;
    }
    let targets: Vec<WindowTarget> = on_new.iter().map(|w| w.target).collect();
    let unowned = core.update(cx, |c, _| {
        c.displays.reconcile_new_display_windows(id, &targets)
    });
    if unowned.is_empty() {
        return;
    }
    off(cx, move || {
        for w in on_new {
            if unowned.contains(&w.target) {
                crate::core::evacuate_window_to_user(w.target, &w.app, id, "new display");
            }
        }
    })
    .await;
}

/// createDisplay's `adoptGroups`: the apps the session started on displays
/// that ended when the app quit, by the display they were on. An MCP
/// server built before ADR 0016 sends only `adopt`, bare pids, which go to
/// the display this call makes or reuses.
fn orphans_param(p: &Args) -> Vec<Orphans> {
    let pids = |v: &Value| -> Vec<i32> {
        v.as_array()
            .map(|pids| {
                pids.iter()
                    .filter_map(Value::as_i64)
                    .filter_map(|pid| i32::try_from(pid).ok().filter(|p| *p > 0))
                    .collect()
            })
            .unwrap_or_default()
    };
    // `adoptGroups` names the display each group was on; `adopt` is the
    // same pids flat, for an app older than ADR 0016 (ADR 0005).
    if let Some(groups) = p.0.get("adoptGroups").and_then(Value::as_array) {
        return groups
            .iter()
            .filter_map(Value::as_object)
            .map(|group| Orphans {
                display: group
                    .get("display")
                    .and_then(Value::as_u64)
                    .and_then(|d| DisplayId::try_from(d).ok())
                    .unwrap_or_default(),
                pids: group.get("pids").map(pids).unwrap_or_default(),
            })
            .collect();
    }
    let bare = p.0.get("adopt").map(pids).unwrap_or_default();
    if bare.is_empty() {
        return Vec::new();
    }
    vec![Orphans {
        display: 0,
        pids: bare,
    }]
}

/// Give the session's orphaned apps to its displays (`session::adoption`):
/// each to the display it was on when that one was made again, otherwise
/// to `id`. A pid a display already holds, or one no longer running, stays
/// out. Orphans arrive only from the asking session's own MCP record, so
/// another session's apps never come here.
fn adopt_orphans(c: &mut Core, key: &str, id: DisplayId, orphans: &[Orphans]) {
    if orphans.is_empty() {
        return;
    }
    let live = c.displays.of_session(key);
    let given = {
        let displays = &c.displays;
        agent_screen_model::session::adoption(orphans, &live, id, |pid| {
            displays.list.iter().any(|d| d.started.contains(&pid))
                // SAFETY: `kill` with signal 0 only checks that the pid exists; it sends no signal and touches no memory.
                || unsafe { libc::kill(pid, 0) } != 0
        })
    };
    for (display, pid) in given {
        if let Some(d) = c.displays.get_mut(display) {
            log::info!("display {display}: adopts app {pid}, started on an earlier connection");
            d.started.insert(pid);
        }
    }
}

/// The Window Turns the session's windows had when the app quit, on the
/// display that adopted each window's app (ADR 0030), and any return of
/// another session's that waited for this session to be back.
fn restore_turns(core: &Entity<Core>, id: DisplayId, p: &Args, cx: &mut AsyncApp) {
    let turns: Vec<window_turn::Saved> =
        p.0.get("turns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|t| {
                Some(window_turn::Saved {
                    holder: id,
                    window: u32::try_from(t["window"].as_u64()?).ok()?,
                    pid: i32::try_from(t["pid"].as_i64()?).ok()?,
                    app: t["app"].as_str().unwrap_or_default().to_string(),
                    turn: t["turn"].as_str().and_then(window_turn::Turn::parse)?,
                    from: t["from"].as_str().map(str::to_string),
                    purpose: t["purpose"].as_str().map(str::to_string),
                })
            })
            .collect();
    let (restored, resolved) = core.update(cx, |c, cx| {
        let now = c.elapsed_ms();
        let key = c
            .displays
            .get(id)
            .and_then(|d| d.session())
            .map(str::to_string);
        let restored = match key {
            Some(key) if !turns.is_empty() => c.displays.turn_restore(&key, &turns, now),
            _ => 0,
        };
        let resolved = c.displays.turn_resolve(now);
        cx.notify();
        (restored, resolved)
    });
    if restored > 0 {
        log::info!("display {id}: {restored} window turn(s) restored from before the restart");
    }
    if restored > 0 || resolved {
        crate::control::turn::kick(core, cx);
    }
}

/// createDisplay without `new` for a session with a live display: its
/// latest, which adopts the session's orphans, with a note naming the
/// session's displays when it has several. None when it has none.
pub(super) fn reuse(
    core: &Entity<Core>,
    connection: u64,
    key: &str,
    orphans: &[Orphans],
    asked: (Option<f64>, Option<f64>),
    cx: &mut AsyncApp,
) -> Option<Value> {
    let (mut existing, (w, h)) = core.update(cx, |c, cx| {
        let now_ms = c.elapsed_ms();
        let id = c.reuse_session_display(connection, key, now_ms)?;
        adopt_orphans(c, key, id, orphans);
        cx.notify();
        let d = c.displays.get(id)?;
        Some((describe(d, true), (d.width, d.height)))
    })?;
    let mut notes = Vec::new();
    if asked.0.is_some_and(|a| (a.round() - w).abs() >= 0.5)
        || asked.1.is_some_and(|a| (a.round() - h).abs() >= 0.5)
    {
        notes.push(format!(
            "this session already has a {w}×{h} display, reused as is; end_display first for another size, or pass new: true for another display"
        ));
    }
    let id = existing["displayId"]
        .as_u64()
        .and_then(|v| DisplayId::try_from(v).ok())
        .unwrap_or_default();
    if let Some(several) = core.read_with(cx, |c, _| session_displays(c, key, id)) {
        existing["displays"] = several.0;
        notes.push(several.1);
    }
    if !notes.is_empty() {
        existing["note"] = json!(notes.join(". "));
    }
    Some(existing)
}

/// The session's live displays and a note naming them, when it has more
/// than one: which one a `create_display` without `new` reused.
fn session_displays(c: &Core, key: &str, reused: DisplayId) -> Option<(Value, String)> {
    let ids = c.displays.of_session(key);
    if ids.len() < 2 {
        return None;
    }
    let list: Vec<Value> = ids
        .iter()
        .filter_map(|&id| c.displays.get(id))
        .map(|d| json!({ "displayId": d.id, "label": d.label() }))
        .collect();
    let named: Vec<String> = ids
        .iter()
        .filter_map(|&id| c.displays.get(id))
        .map(|d| format!("{} ({})", d.id, d.label()))
        .collect();
    Some((
        json!(list),
        format!(
            "this session has {} displays: {}. Reused {reused}, the latest; pass new: true for another one, and use each display_id for the display you mean",
            ids.len(),
            named.join(", ")
        ),
    ))
}

pub(super) fn describe<H>(d: &crate::model::Display<H>, reused: bool) -> Value {
    let mut out = json!({
        "displayId": d.id,
        "width": cast::px(d.width),
        "height": cast::px(d.height),
        "scale": shot_scale((d.width, d.height)),
        "label": d.label(),
        "reused": reused,
        // This app takes `new` and `adoptGroups` (ADR 0016). An MCP server
        // refuses `new` against an app whose reply lacks it.
        "multiDisplay": true
    });
    if let Some(url) = crate::web::preview_url(d.id) {
        out["preview_url"] = json!(url);
    }
    out
}

/// Note the windows the user made in the display's apps, which the kept
/// catches left alone.
pub(super) fn sync_user_made(c: &mut Core, id: DisplayId) {
    let made: Vec<u32> = c
        .kept_catches
        .iter()
        .filter(|(display, _)| *display == id)
        .flat_map(|(_, k)| k.skipped())
        .collect();
    if let Some(d) = c.displays.get_mut(id) {
        d.user_made.extend(made);
    }
}

pub(super) async fn create(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let mut reply = create_display(core, connection, p, cx).await?;
    if let Some(id) = reply["displayId"].as_u64() {
        restore_turns(core, DisplayId::try_from(id).unwrap_or_default(), p, cx);
    }
    reply["autonomyMode"] = json!(crate::autonomy::mode().as_str());
    Ok(reply)
}

pub(super) async fn end_display(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    if binding.kind == crate::model::DisplayKind::User {
        return Ok(end_user_display(core, id, &binding, cx));
    }
    let pre = core.read_with(cx, |core, _| {
        let d = core.displays.get(id)?;
        let not_its = ends_here(d, &binding)?;
        let recorded: Vec<_> = d.records.values().map(|r| r.target).collect();
        Some((recorded, not_its))
    });
    let Some((recorded, pre_not_its)) = pre else {
        return Err(virtual_ended(core, id, cx));
    };
    let scale = display_scale(core, id, cx);
    let (shown, away) = off(cx, move || {
        let shown = windows::on_display(id);
        let ids = shown.iter().map(|w| w.target.window_id).collect();
        let away = windows::held_off_screen(id, &recorded, &ids, &pre_not_its);
        (shown, away)
    })
    .await;
    let snapshot = core.update(cx, |core, cx| {
        let d = core.displays.get(id)?;
        let not_its = ends_here(d, &binding)?;
        let records = d.records.clone();
        let started = d.started.clone();
        core.end(id, EndReason::Finished, cx);
        Some((records, started, not_its))
    });
    let Some((records, started, not_its)) = snapshot else {
        return Err(virtual_ended(core, id, cx));
    };
    let origin = |json: &mut Value, w: &windows::Window| {
        let record = records.get(&w.target.window_id);
        let unrecorded = if started.contains(&w.target.pid) {
            "launched"
        } else {
            "unknown"
        };
        json["origin"] = json!(record.map_or(unrecorded, |r| r.origin.as_str()));
        json["disposition"] = json!(record.and_then(|r| r.disposition).map(Disposition::as_str));
    };
    let away_json = away.iter().filter_map(|(w, p)| {
        if not_its.contains(&w.target.window_id) {
            return None;
        }
        let mut json = w.off_screen_json(p.off_screen()?);
        origin(&mut json, w);
        Some(json)
    });
    let list: Vec<Value> = shown
        .iter()
        .filter(|w| !not_its.contains(&w.target.window_id))
        .map(|w| {
            let mut json = w.display_json(scale);
            origin(&mut json, w);
            json
        })
        .chain(away_json)
        .collect();
    Ok(json!({
        "ended": true,
        "displayKind": "virtual",
        "windows": list,
    }))
}

/// Ends a User Display the agent attached to; no window is touched.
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

/// The windows the display handed back or was given are not its own to
/// report; `None` when this call cannot end the display (another
/// lifetime, session or already ended).
fn ends_here<H>(
    d: &crate::model::Display<H>,
    binding: &DisplayBinding,
) -> Option<std::collections::HashSet<u32>> {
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

/// The error for a virtual display that ended before this call could.
fn virtual_ended(core: &Entity<Core>, id: DisplayId, cx: &AsyncApp) -> ControlError {
    let reason = core
        .read_with(cx, |c, _| c.displays.ended_reason(id))
        .unwrap_or(EndReason::Finished);
    ended_error(id, crate::model::DisplayKind::Virtual, reason, true)
}
