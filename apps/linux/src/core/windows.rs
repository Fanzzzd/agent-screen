//! Window listing, placement, isolated launching, AT-SPI2 state reads,
//! element actions, and `wait_for_change` loops for a Linux Agent Display.

use super::Core;
use super::display::LinuxDisplay;
#[path = "window_match.rs"]
mod window_match;
use self::window_match::{find_launched_window, find_window_by_app, launch_identity_tokens};
use crate::linux::atspi;
use crate::linux::capture;
use crate::linux::launcher;
use crate::linux::sway_ipc::SwayWindow;
use agent_screen_mcp::protocol::{
    OwnWindowRequest, PlaceWindowRequest, WaitForChangeRequest, WindowStateRequest,
};
use agent_screen_model::launch::{LaunchOutcomeKind, resolve_polled_launch};
use agent_screen_model::numbers::relabel;
use agent_screen_model::tree::Completeness;
use agent_screen_model::watch::{Conditions, Read, Watch, poll_gap};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Format a `SwayWindow` into the JSON shape expected by `crates/mcp`,
/// scaling bounds by `shot_scale` so window geometry matches screenshot pixels.
pub(crate) fn window_to_json(w: &SwayWindow, disposition: Option<&str>, shot_scale: f64) -> Value {
    let s = if shot_scale > 0.0 { shot_scale } else { 1.0 };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "scaled window coordinates fit i32"
    )]
    let (x, y, width, height) = (
        (f64::from(w.rect.0) * s).round() as i32,
        (f64::from(w.rect.1) * s).round() as i32,
        (f64::from(w.rect.2) * s).round().max(1.0) as i32,
        (f64::from(w.rect.3) * s).round().max(1.0) as i32,
    );
    let mut obj = json!({
        "windowId": w.id,
        "app": w.app_id,
        "title": w.title,
        "pid": w.pid,
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "focused": w.focused,
    });
    if let Some(d) = disposition {
        obj["disposition"] = json!(d);
    }
    obj
}

/// List all live windows inside `display`.
pub(crate) fn list_windows(display: &LinuxDisplay) -> Result<Map<String, Value>> {
    let windows = display.windows()?;
    let scale = display.shot_scale();
    let disps = display.dispositions.lock();
    let list: Vec<Value> = windows
        .iter()
        .map(|w| window_to_json(w, disps.get(&w.id).map(String::as_str), scale))
        .collect();
    let mut out = Map::new();
    out.insert("windows".into(), Value::Array(list));
    Ok(out)
}

/// The window `asked` names on the session's `displays`, oldest first. Fails
/// when a display can't be read, as the window may be there.
pub(crate) fn own_window(
    displays: &[Arc<LinuxDisplay>],
    asked: &OwnWindowRequest,
) -> Result<Map<String, Value>> {
    let mut have = Vec::new();
    for display in displays {
        let windows = display.windows()?;
        let app = asked.own_window_of.as_deref();
        if let Some(window) = find_target_window(&windows, asked.own_window, app) {
            let front = windows.first().map(|w| w.id);
            have.push((i64::from(display.id), (window.id, front)));
        }
    }
    let found = the_one(&have, asked.first_display, asked.own_window.is_none());
    Ok(found.map_or_else(Map::new, |(display, (window, front))| {
        Map::from_iter([
            ("displayId".into(), json!(display)),
            ("windowId".into(), json!(window)),
            ("frontWindowId".into(), json!(front)),
        ])
    }))
}

/// Which of the displays that `have` a window asked for is meant. Each display
/// numbers its windows itself, so two may share a number: then only `first`
/// will do, unless `any` does.
fn the_one<T: Copy>(have: &[(i64, T)], first: Option<i64>, any: bool) -> Option<(i64, T)> {
    let preferred = have.iter().find(|(id, _)| Some(*id) == first);
    let other = have.last().filter(|_| any || have.len() == 1);
    preferred.or(other).copied()
}

#[test]
fn a_window_number_two_displays_share_means_the_one_worked_on() {
    let both = [(3, 'a'), (4, 'b')];
    assert_eq!(the_one(&both, Some(3), false), Some((3, 'a')));
    assert_eq!(the_one(&both, Some(9), false), None);
    assert_eq!(the_one(&both, None, true), Some((4, 'b')));
    assert_eq!(the_one(&both[..1], Some(4), false), Some((3, 'a')));
    assert_eq!(the_one::<char>(&[], Some(4), true), None);
}

/// Launch an app inside `display`'s isolated Wayland/D-Bus/AT-SPI2 environment
/// and wait briefly for its first window to map.
pub(crate) async fn launch_app(
    display: Arc<LinuxDisplay>,
    app: String,
    open: Option<String>,
    arguments: Option<Vec<String>>,
    environment: Option<BTreeMap<String, String>>,
) -> Result<Map<String, Value>> {
    if display.is_closing() {
        anyhow::bail!("display {} is shutting down", display.id);
    }
    let disp_before = display.clone();
    let before_ids: HashSet<i64> =
        tokio::task::spawn_blocking(move || disp_before.windows().unwrap_or_default())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|w| w.id)
            .collect();
    let (pid, resolved) = spawn_linux_launch(&display, &app, open, arguments, environment).await?;
    let launch_tokens = launch_identity_tokens(&app, &resolved);
    let mapped = wait_for_launched_window(&display, &before_ids, pid, &launch_tokens).await;
    Ok(build_linux_launch_reply(&display, pid, &resolved, mapped))
}

async fn spawn_linux_launch(
    display: &Arc<LinuxDisplay>,
    app: &str,
    open: Option<String>,
    arguments: Option<Vec<String>>,
    environment: Option<BTreeMap<String, String>>,
) -> Result<(u32, launcher::ResolvedLaunch)> {
    let env = display.env.clone();
    let profiles = display.profile_dir.clone();
    let disp_for_spawn = display.clone();
    let app_for_spawn = app.to_string();
    // Register inside `spawn_blocking` so neither async task cancellation nor a
    // concurrent `end_display` / `shutdown` can leave a spawned process untracked.
    tokio::task::spawn_blocking(move || {
        if disp_for_spawn.is_closing() {
            anyhow::bail!("display {} is shutting down", disp_for_spawn.id);
        }
        if disp_for_spawn.is_in_takeover() {
            anyhow::bail!(
                "user took over display {}; call wait_for_control",
                disp_for_spawn.id
            );
        }
        let (pid, start_ticks, resolved) = launcher::spawn_in_display(
            &env,
            &profiles,
            &app_for_spawn,
            open.as_deref(),
            arguments.as_deref(),
            environment.as_ref(),
            || {
                if disp_for_spawn.is_closing() {
                    anyhow::bail!("display {} is shutting down", disp_for_spawn.id);
                }
                if disp_for_spawn.is_in_takeover() {
                    anyhow::bail!(
                        "user took over display {}; call wait_for_control",
                        disp_for_spawn.id
                    );
                }
                Ok(())
            },
        )?;
        if !disp_for_spawn.register_launched_pid(pid, start_ticks) {
            anyhow::bail!(
                "display {} ended while launching '{}'",
                disp_for_spawn.id,
                app_for_spawn
            );
        }
        Ok::<_, anyhow::Error>((pid, resolved))
    })
    .await?
}

async fn wait_for_launched_window(
    display: &Arc<LinuxDisplay>,
    before_ids: &HashSet<i64>,
    pid: u32,
    launch_tokens: &[String],
) -> Option<SwayWindow> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if display.is_closing() || display.is_in_takeover() {
            return None;
        }
        let disp_poll = display.clone();
        if let Ok(Ok(windows)) = tokio::task::spawn_blocking(move || disp_poll.windows()).await
            && let Some(win) = find_launched_window(&windows, before_ids, pid, launch_tokens)
        {
            if display.is_closing() || display.is_in_takeover() {
                return None;
            }
            return Some(win);
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    None
}

fn build_linux_launch_reply(
    display: &LinuxDisplay,
    pid: u32,
    resolved: &launcher::ResolvedLaunch,
    mapped: Option<SwayWindow>,
) -> Map<String, Value> {
    let (outcome, reason, intervention) = resolve_polled_launch(
        mapped.is_some(),
        display.is_closing(),
        display.is_in_takeover(),
    );
    let accepted = mapped.filter(|_| outcome == LaunchOutcomeKind::Launched);
    let bundle_id = resolved
        .desktop_id
        .clone()
        .or_else(|| accepted.as_ref().map(|w| w.app_id.clone()));

    let mut out = Map::new();
    out.insert("pid".into(), json!(pid));
    out.insert("wasRunning".into(), json!(false));
    out.insert("outcome".into(), json!(outcome.as_str()));
    if let Some(ref b) = bundle_id {
        out.insert("bundleId".into(), json!(b));
        if let Some(note) = crate::state::store().app_note(b) {
            out.insert("appNote".into(), note.to_json());
        }
    }
    let scale = display.shot_scale();
    if let Some(win) = accepted {
        out.insert("window".into(), window_to_json(&win, None, scale));
    } else {
        out.insert("window".into(), Value::Null);
        if let Some(reason) = reason {
            out.insert("reason".into(), json!(reason));
        }
        if let Some(intervention) = intervention {
            out.insert("intervention".into(), json!(intervention.as_str()));
        }
    }
    out
}

/// Move, resize, and focus an existing window on `display`.
pub(crate) fn place_window(
    display: &LinuxDisplay,
    request: &PlaceWindowRequest,
) -> Result<Map<String, Value>> {
    let windows = display.windows()?;
    let target = find_target_window(&windows, request.window_id, request.app.as_deref()).ok_or_else(|| {
        anyhow::anyhow!(
            "No matching window was found on display {}. On Linux Wayland, windows from the user's host desktop cannot be moved into an isolated Agent Display; call launch_app to start the app on this display.",
            display.id
        )
    })?;

    let scale = display.shot_scale();
    let inv = if scale > 0.0 { 1.0 / scale } else { 1.0 };

    #[expect(
        clippy::cast_possible_truncation,
        reason = "window pixel coordinates fit i32"
    )]
    let px = request.x.map(|v| (v * inv).round() as i32);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "window pixel coordinates fit i32"
    )]
    let py = request.y.map(|v| (v * inv).round() as i32);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "window pixel dimensions fit i32"
    )]
    let pw = request.width.map(|v| (v * inv).round().max(1.0) as i32);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "window pixel dimensions fit i32"
    )]
    let ph = request.height.map(|v| (v * inv).round().max(1.0) as i32);

    {
        let comp = display.compositor.lock();
        if display.is_in_takeover() {
            anyhow::bail!(
                "user took over display {}; call wait_for_control",
                display.id
            );
        }
        comp.place_window(target.id, px, py, pw, ph)?;
    }

    // Re-read the window frame after Sway applies the floating resize/move.
    std::thread::sleep(Duration::from_millis(60));
    let updated = display
        .windows()
        .ok()
        .and_then(|list| list.into_iter().find(|w| w.id == target.id))
        .unwrap_or(target);

    let mut out = Map::new();
    out.insert("placed".into(), json!(true));
    out.insert("windowId".into(), json!(updated.id));
    out.insert("title".into(), json!(updated.title));
    out.insert("bundleId".into(), json!(updated.app_id));
    out.insert("window".into(), window_to_json(&updated, None, scale));
    if let Some(note) = crate::state::store().app_note(&updated.app_id) {
        out.insert("appNote".into(), note.to_json());
    }
    Ok(out)
}

fn find_target_window(
    windows: &[SwayWindow],
    window_id: Option<i64>,
    app: Option<&str>,
) -> Option<SwayWindow> {
    if let Some(id) = window_id {
        return windows.iter().find(|w| w.id == id).cloned();
    }
    if let Some(name) = app {
        return find_window_by_app(windows, name);
    }
    windows.first().cloned()
}

/// Snapshot a window's AT-SPI2 element tree, assign stable numbers, and optionally crop a PNG.
pub(crate) async fn window_state(
    display: Arc<LinuxDisplay>,
    request: &WindowStateRequest,
) -> Result<Map<String, Value>> {
    let window_id = request.window_id;
    let disp = display.clone();
    let window = tokio::task::spawn_blocking(move || disp.windows())
        .await??
        .into_iter()
        .find(|w| w.id == window_id)
        .with_context(|| format!("window {window_id} not found on display {}", display.id))?;
    let read = window_state_for_window(&display, &window, request.root, request.max_depth).await;
    let mut reply = Map::new();
    if request.image.unwrap_or(true) && (read.is_ok() || request.root.is_none()) {
        let cap = display.capture.clone();
        let rect = window.rect;
        if let Ok(Ok(img)) = tokio::task::spawn_blocking(move || {
            let frame = cap.capture_now()?;
            let x1 = u32::try_from(rect.0.max(0)).unwrap_or(0);
            let y1 = u32::try_from(rect.1.max(0)).unwrap_or(0);
            let x2 = x1.saturating_add(u32::try_from(rect.2.max(1)).unwrap_or(frame.width));
            let y2 = y1.saturating_add(u32::try_from(rect.3.max(1)).unwrap_or(frame.height));
            capture::encode_crop_png(&frame, x1, y1, x2, y2)
        })
        .await
        {
            reply.insert("data".into(), json!(img.data_base64));
            reply.insert("mimeType".into(), json!(img.mime_type));
        }
    }
    match read {
        Ok((state, shown)) => {
            shown.record(&display, window_id);
            reply.extend(state);
        }
        Err(error)
            if window.visible
                && request.root.is_none()
                && (!request.image.unwrap_or(true) || reply.contains_key("data")) =>
        {
            let disp = display.clone();
            let current = tokio::task::spawn_blocking(move || disp.windows()).await??;
            if display.is_closing() || !current.contains(&window) {
                return Err(error);
            }
            reply.insert(
                "window".into(),
                window_to_json(&window, None, display.shot_scale()),
            );
            reply.insert(
                "treeError".into(),
                json!("the window did not answer AT-SPI2"),
            );
        }
        Err(error) => return Err(error),
    }
    if let Some(note) = crate::state::store().app_note(&window.app_id) {
        reply.insert("appNote".into(), note.to_json());
    }
    Ok(reply)
}

struct Shown {
    epoch: agent_screen_model::numbers::Epoch,
    title: String,
    entries: Vec<(
        usize,
        agent_screen_model::numbers::Face,
        Option<agent_screen_model::model::Rect>,
    )>,
}
impl Shown {
    fn record(self, display: &LinuxDisplay, id: i64) {
        if let Some(nums) = display.elements.lock().get_mut(&id) {
            nums.saw(&self.entries, Some(&self.title), self.epoch);
        }
    }
}

/// Snapshot a pre-fetched `SwayWindow` without blocking the async worker on Sway IPC.
async fn window_state_for_window(
    display: &LinuxDisplay,
    window: &SwayWindow,
    root: Option<usize>,
    max_depth: Option<usize>,
) -> Result<(Map<String, Value>, Shown)> {
    let window_id = window.id;

    let root_ref = if let Some(n) = root {
        let guard = display.elements.lock();
        let found = guard
            .get(&window_id)
            .and_then(|nums| nums.get(n))
            .cloned()
            .ok_or(StaleElement)?;
        Some(found)
    } else {
        None
    };

    let epoch = display.elements.numbers(window_id, |nums| nums.epoch());
    let snap = atspi::snapshot_window(
        &display.env.atspi_address,
        window,
        root_ref.as_ref(),
        max_depth,
        display.shot_scale(),
    )
    .await?;

    let complete = root.is_none() && max_depth.is_none() && snap.completeness.is_complete();
    let assigned = display
        .elements
        .numbers(window_id, |nums| nums.refresh(snap.elements, complete));
    let relabeled = relabel(&snap.tree, &assigned);

    let mut out = Map::new();
    let label = if window.title.is_empty() {
        window.app_id.clone()
    } else {
        format!("{} — {}", window.app_id, window.title)
    };
    out.insert("window".into(), json!(label));
    out.insert("elements".into(), json!(assigned.len()));
    out.insert("tree".into(), json!(relabeled));
    out.insert("truncated".into(), json!(snap.completeness.is_truncated()));
    let reasons = snap.completeness.wire_tags();
    if !reasons.is_empty() {
        out.insert("truncationReasons".into(), json!(reasons));
    }
    out.insert("depthLimited".into(), json!(snap.depth_limited));

    let entries = assigned
        .into_iter()
        .zip(snap.faces)
        .map(|(n, (face, frame))| (n, face, frame))
        .collect();
    Ok((
        out,
        Shown {
            epoch,
            title: window.title.clone(),
            entries,
        },
    ))
}

mod element;
#[cfg(test)]
pub(crate) use element::Gate;
pub(crate) use element::{NoAnswer, StaleElement, element_action};

/// Poll `window`'s AT-SPI2 tree until `conditions` fire, the window/display ends,
/// timeout expires, or `cancel` triggers.
async fn race_until<F: Future>(
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    fut: F,
) -> Option<F::Output> {
    tokio::select! {
        () = cancel.cancelled() => None,
        () = tokio::time::sleep_until(deadline) => None,
        res = fut => Some(res),
    }
}

async fn sleep_or_cancel(cancel: &CancellationToken, duration: Duration) -> bool {
    tokio::select! {
        () = cancel.cancelled() => false,
        () = tokio::time::sleep(duration) => true,
    }
}

enum WindowPoll {
    Present(SwayWindow),
    Closed,
    Error,
    CancelledOrExpired,
}

async fn poll_window_alive(
    display: &Arc<LinuxDisplay>,
    window_id: i64,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> WindowPoll {
    let disp = display.clone();
    let Some(res) = race_until(
        cancel,
        deadline,
        tokio::task::spawn_blocking(move || disp.windows()),
    )
    .await
    else {
        return WindowPoll::CancelledOrExpired;
    };
    if let Ok(Ok(windows)) = res {
        if let Some(window) = windows.into_iter().find(|w| w.id == window_id) {
            WindowPoll::Present(window)
        } else {
            WindowPoll::Closed
        }
    } else {
        WindowPoll::Error
    }
}

fn insert_watch_truncation(out: &mut Map<String, Value>, watch: &Watch) {
    if let Some(last) = watch.last() {
        out.insert("tree".into(), json!(last.tree));
        out.insert("treeTruncated".into(), json!(last.is_truncated()));
        let tree_reasons = last.completeness.wire_tags();
        if !tree_reasons.is_empty() {
            out.insert("treeTruncationReasons".into(), json!(tree_reasons));
        }
    }
    out.insert("truncated".into(), json!(watch.any_cut()));
    let any_reasons = watch.any_completeness().wire_tags();
    if !any_reasons.is_empty() {
        out.insert("truncationReasons".into(), json!(any_reasons));
    }
}

fn wait_fired_reply(
    started: Instant,
    baseline_from_agent: bool,
    takeover: bool,
    fired: &[agent_screen_model::watch::Fired],
    watch: &Watch,
    any_depth_limited: bool,
) -> Map<String, Value> {
    let fired_names: Vec<&str> = fired
        .iter()
        .map(agent_screen_model::watch::Fired::name)
        .collect();
    let matched: Vec<String> = fired
        .iter()
        .flat_map(|f| f.elements().iter().cloned())
        .collect();
    let mut out = Map::new();
    out.insert("outcome".into(), json!("fired"));
    out.insert("waitedSeconds".into(), json!(round_tenths(started)));
    out.insert("baselineFromAgent".into(), json!(baseline_from_agent));
    out.insert("takeover".into(), json!(takeover));
    out.insert("fired".into(), json!(fired_names));
    out.insert("matched".into(), json!(matched));
    if let Some(changes) = watch.changes() {
        out.insert("changes".into(), json!(changes));
    }
    insert_watch_truncation(&mut out, watch);
    out.insert("depthLimited".into(), json!(any_depth_limited));
    out
}

pub(crate) async fn wait_for_change(
    core: Arc<Core>,
    display: Arc<LinuxDisplay>,
    request: WaitForChangeRequest,
    conditions: Conditions,
    cancel: CancellationToken,
) -> Result<Map<String, Value>> {
    let WaitForChangeRequest {
        window_id,
        root,
        max_depth,
        baseline,
        ..
    } = request;
    let baseline_completeness = Completeness::from_wire_json(
        Some(request.baseline_truncated),
        Some(&json!(request.baseline_truncation_reasons)),
    );
    let started = Instant::now();
    let deadline = started + Duration::from_secs_f64(request.timeout_seconds.clamp(0.0, 120.0));
    let tokio_deadline = tokio::time::Instant::from_std(deadline);
    let baseline_from_agent = baseline.is_some();
    let initial = baseline.map(|tree| Read::new(tree, baseline_completeness));
    let mut watch = Watch::new(conditions, initial);
    let mut last_shown = None;
    let mut last_elements: Option<usize> = None;
    let mut unanswered = 0u64;
    let mut any_depth_limited = false;

    loop {
        if cancel.is_cancelled() || Instant::now() >= deadline {
            break;
        }

        if core.get_display(display.id).is_none() {
            return Ok(wait_simple_reply(
                "displayEnded",
                started,
                baseline_from_agent,
                display.is_in_takeover(),
            ));
        }

        let window = match poll_window_alive(&display, window_id, &cancel, tokio_deadline).await {
            WindowPoll::Present(w) => w,
            WindowPoll::Closed => {
                return Ok(wait_simple_reply(
                    "windowClosed",
                    started,
                    baseline_from_agent,
                    display.is_in_takeover(),
                ));
            }
            WindowPoll::CancelledOrExpired => break,
            WindowPoll::Error => {
                unanswered += 1;
                let gap = Duration::from_millis(120)
                    .min(deadline.saturating_duration_since(Instant::now()));
                if !sleep_or_cancel(&cancel, gap).await {
                    break;
                }
                continue;
            }
        };

        let read_start = Instant::now();
        let Some(read_res) = race_until(
            &cancel,
            tokio_deadline,
            window_state_for_window(&display, &window, root, max_depth),
        )
        .await
        else {
            break;
        };

        if let Ok((state, shown)) = read_res {
            let tree = state
                .get("tree")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let completeness = Completeness::from_wire_json(
                state.get("truncated").and_then(Value::as_bool),
                state.get("truncationReasons"),
            );
            any_depth_limited |= state.get("depthLimited") == Some(&Value::Bool(true));
            last_elements = state
                .get("elements")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok());

            let fired = watch.read(Read::new(tree, completeness));
            if !fired.is_empty() {
                shown.record(&display, window_id);
                return Ok(wait_fired_reply(
                    started,
                    baseline_from_agent,
                    display.is_in_takeover(),
                    &fired,
                    &watch,
                    any_depth_limited,
                ));
            }
            last_shown = Some(shown);
        } else {
            unanswered += 1;
        }

        let now = Instant::now();
        if now >= deadline || cancel.is_cancelled() {
            break;
        }

        let gap = poll_gap(read_start.elapsed(), watch.quiet())
            .min(deadline.saturating_duration_since(now));
        if !sleep_or_cancel(&cancel, gap).await {
            break;
        }
    }

    if let Some(shown) = last_shown {
        shown.record(&display, window_id);
    }
    Ok(wait_timeout_reply(
        started,
        baseline_from_agent,
        display.is_in_takeover(),
        last_elements,
        unanswered,
        &watch,
        any_depth_limited,
    ))
}

fn wait_timeout_reply(
    started: Instant,
    baseline_from_agent: bool,
    takeover: bool,
    last_elements: Option<usize>,
    unanswered: u64,
    watch: &Watch,
    any_depth_limited: bool,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("outcome".into(), json!("timedOut"));
    out.insert("waitedSeconds".into(), json!(round_tenths(started)));
    out.insert("baselineFromAgent".into(), json!(baseline_from_agent));
    out.insert("takeover".into(), json!(takeover));
    if let Some(count) = last_elements {
        out.insert("elements".into(), json!(count));
    }
    out.insert("unanswered".into(), json!(unanswered));
    out.insert("disappearsAbsent".into(), json!(watch.disappears_absent()));
    if let Some(changes) = watch.changes() {
        out.insert("changes".into(), json!(changes));
    }
    insert_watch_truncation(&mut out, watch);
    out.insert("depthLimited".into(), json!(any_depth_limited));
    out
}

fn wait_simple_reply(
    outcome: &str,
    started: Instant,
    baseline_from_agent: bool,
    takeover: bool,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("outcome".into(), json!(outcome));
    out.insert("waitedSeconds".into(), json!(round_tenths(started)));
    out.insert("baselineFromAgent".into(), json!(baseline_from_agent));
    out.insert("takeover".into(), json!(takeover));
    out
}

fn round_tenths(started: Instant) -> f64 {
    (started.elapsed().as_secs_f64() * 10.0).round() / 10.0
}
