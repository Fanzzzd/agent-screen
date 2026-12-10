//! Waits for changes in an accessibility tree and handles cancellation.

use super::super::Args;
use super::super::displays::lifetime::display;
use super::super::input::takeover;
use super::super::screenshot::display_scale;
use super::super::user_display::{
    authorize_user_display_pid_read, display_binding, verify_user_display_window_read,
};
use super::{read_root, read_scope, window_on};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, EndReason};
use crate::numbers;
use agent_screen_model::presence::Presence;
use futures::FutureExt;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

thread_local! {
    /// Waits for change by connection and the MCP's wait id: running ones,
    /// with the way to stop each when its MCP call is cancelled, and cancels
    /// that came before their wait registered.
    static WAITS: std::cell::RefCell<std::collections::HashMap<(u64, u64), WaitSlot>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

enum WaitSlot {
    Running(futures::channel::oneshot::Sender<()>),
    /// Cancelled before it started, at this time.
    Cancelled(Instant),
}

/// Forget early cancels older than this, as for a wait that never came.
const EARLY_CANCEL: Duration = Duration::from_secs(30);

/// Register a wait: the receiver its cancel fires, or None when the cancel
/// already came.
fn register_wait(key: (u64, u64)) -> Option<futures::channel::oneshot::Receiver<()>> {
    WAITS.with(|w| {
        let mut waits = w.borrow_mut();
        waits.retain(
            |_, slot| !matches!(slot, WaitSlot::Cancelled(at) if at.elapsed() > EARLY_CANCEL),
        );
        if matches!(waits.remove(&key), Some(WaitSlot::Cancelled(_))) {
            return None;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        waits.insert(key, WaitSlot::Running(tx));
        Some(rx)
    })
}

/// Stop a running wait, or remember the cancel for one not started yet.
fn cancel_wait(key: (u64, u64)) {
    WAITS.with(|w| {
        let mut waits = w.borrow_mut();
        match waits.remove(&key) {
            Some(WaitSlot::Running(stop)) => {
                let _ = stop.send(());
            }
            _ => {
                waits.insert(key, WaitSlot::Cancelled(Instant::now()));
            }
        }
    });
}

/// Takes a running wait out of `WAITS` however it ends.
pub(in crate::control::agent) struct Waiting(Option<(u64, u64)>);

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(key) = self.0 {
            WAITS.with(|w| {
                let mut waits = w.borrow_mut();
                if matches!(waits.get(&key), Some(WaitSlot::Running(_))) {
                    waits.remove(&key);
                }
            });
        }
    }
}

/// wait_for_change: read one window's tree, off the main thread, until a
/// condition holds against the baseline, the window goes, the display
/// ends, the connection closes, the MCP cancels the call or the time is
/// up. The baseline is the tree the agent last got in this scope, which
/// the MCP sends, or the first read. Reads work in a Takeover, as
/// windowState's do.
pub(in crate::control::agent) async fn wait_for_change(
    core: &Entity<Core>,
    connection: u64,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use agent_screen_model::watch;
    let cancelled = || ControlError::failed("the wait was cancelled");
    // Registered before anything waits, so a cancel can't slip in first.
    // Without a wait id, from an older MCP, nothing cancels it.
    let key = p.int("waitId").map(|wait| (connection, wait as u64));
    let (_never, idle) = futures::channel::oneshot::channel();
    let mut cancel = match key {
        Some(key) => register_wait(key).ok_or_else(cancelled)?,
        None => idle,
    }
    .fuse();
    let _waiting = Waiting(key);
    let scope = read_scope(p)?;
    let conditions = watch::Conditions::from_json(p.0.get("conditions").unwrap_or(&Value::Null))
        .map_err(ControlError::invalid)?;
    let timeout = watch::timeout(p.number("timeoutSeconds")).map_err(ControlError::invalid)?;
    let id = display(core, p, true, cx)?;
    // A window away on a visit: wait until it is back (ADR 0030).
    if let Some(w) = p.int("windowId").map(|w| w as u32)
        && away_from(core, id, w, cx)
    {
        return wait_back(core, id, w, timeout, &mut cancel, cx).await;
    }
    let binding = display_binding(core, id, cx);
    let window = window_on(core, id, p, cx).await?;
    let target = window.target;
    if binding.kind == crate::model::DisplayKind::User {
        verify_user_display_window_read(core, &binding, target, cx).await?;
    }
    let root = read_root(core, id, target, scope.root, cx).await?;
    let area = cg::display_bounds(id);
    let origin = (area.x, area.y);
    let scale = display_scale(core, id, cx);
    let started = Instant::now();
    let deadline = started + timeout;
    // The agent's tree names numbers of this app run only if it read the
    // window since the app started.
    let numbered = core.read_with(cx, |c, _| c.elements.contains_key(&(id, target.window_id)));
    let baseline = p
        .string("baseline")
        .filter(|_| numbered)
        .map(|tree| watch::Read {
            tree,
            truncated: p.flag("baselineTruncated"),
        });
    let from_agent = baseline.is_some();
    let mut watch = watch::Watch::new(conditions, baseline);
    let mut depth_limited = false;
    let mut count = None;
    let mut unanswered = 0;
    let waited = |started: Instant| (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let outcome = loop {
        let (closed, ended, reason) = core.read_with(cx, |c, _| {
            let d = c.displays.get(id);
            (
                c.closed.contains(&connection),
                d.is_none_or(|d| d.is_ended() || d.lifetime != binding.lifetime),
                c.displays.ended_reason(id),
            )
        });
        if closed {
            return Err(ControlError::failed("the connection closed"));
        }
        if ended {
            return Ok(json!({
                "outcome": "displayEnded",
                "closedByUser": reason == Some(EndReason::ClosedByUser),
                "endedReason": reason.map(EndReason::tag),
                "endedMessage": reason
                    .map(|r| agent_screen_model::ended::ended_message(id, binding.kind, r, true)),
                "waitedSeconds": waited(started),
            }));
        }
        if binding.kind == crate::model::DisplayKind::User {
            authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
        }
        let window_id = target.window_id;
        // Off the display and on screen elsewhere, it left. Off screen, it
        // closed, or it is still open: minimized, its app hidden, or on a
        // Space the display isn't showing. Why is asked only then.
        let (here, elsewhere) = if binding.kind == crate::model::DisplayKind::User {
            off(cx, move || {
                let on_user = windows::on_user_display(id)
                    .iter()
                    .any(|w| w.target.window_id == window_id);
                if on_user {
                    (true, false)
                } else {
                    windows::window_presence(id, window_id)
                }
            })
            .await
        } else {
            off(cx, move || windows::window_presence(id, window_id)).await
        };
        // It went on a visit to another session: say so now; a wait on it
        // again waits until it is back.
        if !here && away_from(core, id, window_id, cx) {
            return Ok(json!({
                "outcome": "went",
                "waitedSeconds": waited(started),
            }));
        }
        if !here {
            let presence = if elsewhere {
                Presence::Elsewhere
            } else {
                off(cx, move || windows::presence(id, target)).await
            };
            // Back on the display meanwhile: go on waiting.
            if let Some(outcome) = presence.outcome() {
                if binding.kind == crate::model::DisplayKind::User {
                    authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
                }
                return Ok(json!({
                    "outcome": outcome,
                    "waitedSeconds": waited(started),
                }));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let read_root = root.as_ref().map(|r| ax::Sendable(r.get().clone()));
        let read_started = Instant::now();
        let read = cx.background_executor().spawn(async move {
            ax::snapshot(
                target,
                origin,
                scale,
                read_root.map(|r| r.0),
                scope.max_depth,
            )
        });
        // A read still running at the deadline is left to finish alone.
        let timer = cx.background_executor().timer(remaining.max(watch::POLL));
        let snapshot = futures::select! {
            snapshot = FutureExt::fuse(read) => snapshot,
            _ = FutureExt::fuse(timer) => break "timedOut",
            _ = cancel => return Err(cancelled()),
        };
        let read_time = read_started.elapsed();
        match snapshot {
            Ok(snapshot) => {
                if binding.kind == crate::model::DisplayKind::User {
                    verify_user_display_window_read(core, &binding, target, cx).await?;
                }
                count = Some(snapshot.elements.len());
                depth_limited |= snapshot.depth_limited;
                let truncated = snapshot.truncated;
                let complete = scope.root.is_none() && !truncated && !snapshot.depth_limited;
                let tree = core.update(cx, |c, _| {
                    let numbers = c.elements.entry((id, target.window_id)).or_default();
                    numbers::relabel(
                        &snapshot.tree,
                        &numbers.refresh(snapshot.elements, complete),
                    )
                });
                let fired = watch.read(watch::Read { tree, truncated });
                if !fired.is_empty() {
                    let names: Vec<&str> = fired.iter().map(|f| f.name()).collect();
                    let matched: Vec<&String> = fired.iter().flat_map(|f| f.elements()).collect();
                    return Ok(json!({
                        "outcome": "fired",
                        "fired": names,
                        "matched": matched,
                        "changes": watch.changes(),
                        "tree": watch.last().map(|r| &r.tree),
                        "treeTruncated": truncated,
                        "elements": count,
                        "truncated": watch.any_cut(),
                        "depthLimited": depth_limited,
                        "baselineFromAgent": from_agent,
                        "takeover": takeover(core, id, cx),
                        "waitedSeconds": waited(started),
                    }));
                }
            }
            Err(ax::SnapshotError::RootUnavailable) => {
                if binding.kind == crate::model::DisplayKind::User {
                    authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
                }
                return Ok(json!({ "outcome": "rootGone", "waitedSeconds": waited(started) }));
            }
            // Busy or not answering: try again at the next read.
            Err(ax::SnapshotError::WindowUnavailable) => unanswered += 1,
        }
        if Instant::now() >= deadline {
            break "timedOut";
        }
        let gap = watch::poll_gap(read_time, watch.quiet())
            .min(deadline.saturating_duration_since(Instant::now()));
        let timer = cx.background_executor().timer(gap);
        futures::select! {
            _ = FutureExt::fuse(timer) => {}
            _ = cancel => return Err(cancelled()),
        }
    };
    if binding.kind == crate::model::DisplayKind::User {
        authorize_user_display_pid_read(core, &binding, target.pid, cx).await?;
    }
    Ok(json!({
        "outcome": outcome,
        "changes": watch.changes(),
        "tree": watch.last().map(|r| &r.tree),
        "treeTruncated": watch.last().is_some_and(|r| r.truncated),
        "elements": watch.last().and(count),
        "unanswered": unanswered,
        "truncated": watch.any_cut(),
        "depthLimited": depth_limited,
        "disappearsAbsent": watch.disappears_absent(),
        "baselineFromAgent": from_agent,
        "takeover": takeover(core, id, cx),
        "waitedSeconds": waited(started),
    }))
}

/// Window `window` is away from display `id` on a visit (ADR 0030).
fn away_from(core: &Entity<Core>, id: DisplayId, window: u32, cx: &AsyncApp) -> bool {
    core.read_with(cx, |c, _| {
        c.displays
            .turns
            .slot(window)
            .is_some_and(|s| s.holder != id && s.away.as_ref().is_some_and(|a| a.from == id))
    })
}

/// wait_for_change on a window away on a visit: it returns when the window
/// is back (`back`), when it will not come back (`gone`), or at the
/// timeout.
async fn wait_back(
    core: &Entity<Core>,
    id: DisplayId,
    window: u32,
    timeout: Duration,
    mut cancel: &mut futures::future::Fuse<futures::channel::oneshot::Receiver<()>>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let started = Instant::now();
    let waited = || (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    loop {
        let (back, away, live) = core.read_with(cx, |c, _| {
            let slot = c.displays.turns.slot(window);
            (
                slot.is_some_and(|s| s.holder == id && !s.moving),
                slot.is_some_and(|s| s.away.as_ref().is_some_and(|a| a.from == id)),
                c.displays.get(id).is_some_and(|d| d.is_live()),
            )
        });
        if back {
            return Ok(json!({ "outcome": "back", "waitedSeconds": waited() }));
        }
        if !live {
            return Ok(json!({ "outcome": "displayEnded", "waitedSeconds": waited() }));
        }
        if !away {
            return Ok(json!({ "outcome": "gone", "waitedSeconds": waited() }));
        }
        if started.elapsed() >= timeout {
            return Ok(json!({ "outcome": "timedOut", "waitedSeconds": waited() }));
        }
        let timer = cx.background_executor().timer(Duration::from_millis(250));
        futures::select! {
            _ = FutureExt::fuse(timer) => {}
            _ = cancel => return Err(ControlError::failed("the wait was cancelled")),
        }
    }
}

pub(in crate::control::agent) fn cancel_wait_for_change(
    connection: u64,
    p: &Args<'_>,
) -> Result<Value, ControlError> {
    let wait = p
        .int("waitId")
        .ok_or_else(|| ControlError::invalid("waitId is required"))?;
    cancel_wait((connection, wait as u64));
    Ok(json!({ "cancelled": true }))
}
