//! Pure-Rust AT-SPI2 accessibility client over each Agent Display's private `atspi.sock`.
//!
//! Uses `WINDOW_COORDS` (`coord_type = 1`) plus Sway's authoritative window
//! content origin so GTK4, Qt6, Electron, and Firefox all report accurate
//! screenshot-pixel centers on Wayland.

use super::AtspiRef;
use super::atspi_format::{
    ATSPI_CHILD_CAP, FormattedNode, RoleKind, classify_indexed_child, classify_name_read,
    collect_child_refs, format_node_line, is_password_role, map_atspi_role,
    window_coords_to_display_center,
};
use super::sway_ipc::SwayWindow;
use agent_screen_model::tree::{
    Completeness, Cut, MAX_DEPTH, MAX_ELEMENTS, MAX_VISITS, TruncationReasons, cut_line,
};
use agent_screen_model::{model::Rect, numbers::Face};
use anyhow::{Context, Result};
use std::collections::HashSet;
mod action;
mod patience;
pub(crate) use action::LiveElement;
pub(crate) use patience::NoAnswer;
use patience::{call_timed_out, timed_out, within};
use std::time::Duration;
use tokio::task::JoinSet;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

const ATSPI_REGISTRY_BUS: &str = "org.a11y.atspi.Registry";
const ATSPI_ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";

/// `ATSPI_COORD_TYPE_WINDOW = 1` (relative to the top-level window content area).
const COORD_TYPE_WINDOW: u32 = 1;
/// `ATSPI_COORD_TYPE_SCREEN = 0` (fallback when window coords are empty).
const COORD_TYPE_SCREEN: u32 = 0;

/// Ancestors an element can have below its window, with room for the unnamed
/// ones a walk skips.
const MAX_ANCESTORS: usize = 256;

/// Bit positions in AT-SPI2 `GetState()` bitset (`[u32; 2]`).
const STATE_ENABLED: u32 = 8;
const STATE_FOCUSED: u32 = 11;
const STATE_SENSITIVE: u32 = 24;

/// Result of reading one window's accessibility tree.
#[derive(Debug)]
pub(crate) struct AtspiSnapshot {
    pub tree: String,
    pub elements: Vec<AtspiRef>,
    pub faces: Vec<(Face, Option<Rect>)>,
    pub completeness: Completeness,
    pub depth_limited: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("The element may have changed. Call get_window_state again.")]
pub(crate) struct StaleElement;

/// Why an element could not be asked: its app is silent, or it is gone.
fn gone(why: &anyhow::Error) -> anyhow::Error {
    if timed_out(why) {
        NoAnswer.into()
    } else {
        StaleElement.into()
    }
}

/// Outcome of an `act_on_element` request.
#[derive(Debug)]
pub(crate) enum ElementOutcome {
    Done {
        note: Option<String>,
    },
    ReadText {
        text: String,
        selected: Option<String>,
    },
    /// Nothing was done yet: the element takes a virtual pointer click.
    Click {
        right: bool,
    },
}

/// Connect to a display's private AT-SPI2 bus (`atspi_address`). No call on
/// it waits longer than `patience::CALL`.
async fn connect_atspi(atspi_address: &str) -> Result<Connection> {
    let conn = tokio::time::timeout(
        Duration::from_secs(3),
        zbus::connection::Builder::address(atspi_address)?
            .method_timeout(patience::CALL)
            .build(),
    )
    .await
    .context("timed out connecting to private AT-SPI2 bus")??;
    Ok(conn)
}

/// Read the accessibility tree of `window`, optionally rooted at `subtree_root`.
/// `shot_scale` maps native display pixels into screenshot pixels.
pub(crate) async fn snapshot_window(
    atspi_address: &str,
    window: &SwayWindow,
    subtree_root: Option<&AtspiRef>,
    max_depth: Option<usize>,
    shot_scale: f64,
) -> Result<AtspiSnapshot> {
    let deadline = tokio::time::Instant::now() + patience::TREE;
    let conn = connect_atspi(atspi_address).await?;
    let frame = find_window_accessible(&conn, window)
        .await?
        .with_context(|| {
            format!(
                "no AT-SPI2 accessible tree found for window {} (pid {}, app {})",
                window.id, window.pid, window.app_id
            )
        })?;
    if let Some(root) = subtree_root {
        belongs(&conn, root, &frame).await?;
    }
    let root_ref = subtree_root.unwrap_or(&frame).clone();

    let mut read = TreeRead::default();
    let walk = read.walk(&conn, root_ref, window, max_depth, shot_scale);
    if tokio::time::timeout_at(deadline, walk).await.is_err() {
        read.truncation |= TruncationReasons::TIME_BUDGET;
        read.stalled = true;
    }
    if read.elements.is_empty() && read.stalled {
        return Err(NoAnswer.into());
    }

    // The app may have moved the root to another window during the walk.
    if let Some(root) = subtree_root {
        belongs(&conn, root, &frame).await?;
    }

    Ok(AtspiSnapshot {
        tree: render_tree_with_cuts(&read.lines, &read.cuts),
        elements: read.elements,
        faces: read.faces,
        completeness: Completeness::from_reasons(read.truncation),
        depth_limited: read.depth_limited,
    })
}

/// What a walk down a window's tree has read by now, also when it is cut short.
#[derive(Default)]
struct TreeRead {
    lines: Vec<String>,
    elements: Vec<AtspiRef>,
    faces: Vec<(Face, Option<Rect>)>,
    cuts: Vec<Cut>,
    truncation: TruncationReasons,
    depth_limited: bool,
    /// Some element did not answer in time.
    stalled: bool,
}

impl TreeRead {
    async fn walk(
        &mut self,
        conn: &Connection,
        root: AtspiRef,
        window: &SwayWindow,
        max_depth: Option<usize>,
        shot_scale: f64,
    ) {
        let mut visited = 0usize;
        let mut seen: HashSet<AtspiRef> = HashSet::new();
        // A part of the window can be another process, so one that hangs
        // leaves the rest to read.
        let mut silent: HashSet<String> = HashSet::new();
        // Stack holds (ref, depth_in_named_elements, raw_nesting_depth).
        let mut stack: Vec<(AtspiRef, usize, usize)> = vec![(root, 0, 0)];

        while let Some((node_ref, depth, raw_depth)) = stack.pop() {
            if self.elements.len() >= MAX_ELEMENTS || visited >= MAX_VISITS {
                self.truncation |= TruncationReasons::NODE_CAP;
                break;
            }
            if raw_depth > MAX_DEPTH + 16 || depth > MAX_DEPTH {
                self.truncation |= TruncationReasons::DEPTH_CAP;
                continue;
            }
            if silent.contains(&node_ref.bus_name) || !seen.insert(node_ref.clone()) {
                continue;
            }
            visited += 1;

            let info =
                match read_node_info(conn, &node_ref, window.content_origin, shot_scale).await {
                    Ok(info) => info,
                    Err(why) => {
                        self.truncation |= TruncationReasons::PARTIAL_READ;
                        if timed_out(&why) {
                            self.stalled = true;
                            silent.insert(node_ref.bus_name);
                        }
                        continue;
                    }
                };
            self.truncation |= info.truncation;

            let next_depth = if info.is_named() {
                self.add(node_ref.clone(), info, depth, shot_scale);
                depth + 1
            } else {
                depth
            };

            if max_depth.is_some_and(|limit| next_depth > limit) {
                let hidden = get_child_count(conn, &node_ref).await;
                if hidden > 0 && !self.elements.is_empty() {
                    self.depth_limited = true;
                    self.cuts.push(Cut {
                        after: self.elements.len() - 1,
                        depth: next_depth,
                        children: hidden,
                    });
                }
                continue;
            }

            let (children, child_trunc) =
                get_children(conn, &node_ref).await.unwrap_or_else(|why| {
                    self.stalled |= timed_out(&why);
                    (Vec::new(), TruncationReasons::PARTIAL_READ)
                });
            self.truncation |= child_trunc;
            for child in children.into_iter().rev() {
                stack.push((child, next_depth, raw_depth + 1));
            }
        }
    }

    fn add(&mut self, node: AtspiRef, info: NodeInfo, depth: usize, shot_scale: f64) {
        let role = match info.role_kind {
            RoleKind::Named(r) | RoleKind::Container(r) => r,
        };
        let frame = info.bounds.map(|(cx, cy, w, h)| {
            let native = |v: i32| f64::from(v) / shot_scale;
            Rect::new(
                native(cx) - native(w) / 2.,
                native(cy) - native(h) / 2.,
                native(w),
                native(h),
            )
        });
        self.faces
            .push((info.role_kind.face(info.label.as_deref()), frame));
        let formatted = FormattedNode {
            depth,
            role,
            label: info.label,
            value: info.value,
            disabled: info.disabled,
            focused: info.focused,
            bounds: info.bounds,
        };
        self.lines
            .push(format_node_line(self.elements.len(), &formatted));
        self.elements.push(node);
    }
}

fn render_tree_with_cuts(lines: &[String], cuts: &[Cut]) -> String {
    if cuts.is_empty() {
        return lines.join("\n");
    }
    let mut out = Vec::with_capacity(lines.len() + cuts.len());
    for (idx, line) in lines.iter().enumerate() {
        out.push(line.clone());
        for cut in cuts.iter().filter(|c| c.after == idx) {
            out.push(cut_line(cut));
        }
    }
    out.join("\n")
}

/// Return `true` when the currently focused accessible element in `window` is a
/// password field (`ATSPI_ROLE_PASSWORD_TEXT`).
pub(crate) async fn is_password_focused(atspi_address: &str, window: &SwayWindow) -> bool {
    let look = find_focused_password(atspi_address, window);
    tokio::time::timeout(patience::TREE, look)
        .await
        .unwrap_or(false)
}

async fn find_focused_password(atspi_address: &str, window: &SwayWindow) -> bool {
    let Ok(conn) = connect_atspi(atspi_address).await else {
        return false;
    };
    let Ok(Some(root)) = find_window_accessible(&conn, window).await else {
        return false;
    };
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(node) = stack.pop() {
        if visited >= 400 {
            break;
        }
        visited += 1;
        if let Ok(role) = get_role(&conn, &node).await
            && is_password_role(role)
            && let Ok(states) = get_state(&conn, &node).await
            && has_state(&states, STATE_FOCUSED)
        {
            return true;
        }
        if let Ok((children, _)) = get_children(&conn, &node).await {
            stack.extend(children);
        }
    }
    false
}

struct NodeInfo {
    role_kind: RoleKind,
    label: Option<String>,
    value: Option<String>,
    disabled: bool,
    focused: bool,
    bounds: Option<(i32, i32, i32, i32)>,
    truncation: TruncationReasons,
}

impl NodeInfo {
    fn is_named(&self) -> bool {
        matches!(self.role_kind, RoleKind::Named(_)) || self.label.is_some() || self.value.is_some()
    }
}

async fn read_node_info(
    conn: &Connection,
    node: &AtspiRef,
    window_origin: (i32, i32),
    shot_scale: f64,
) -> Result<NodeInfo> {
    let role_id = get_role(conn, node).await?;
    let role_kind = map_atspi_role(role_id);
    let (label, truncation) = classify_name_read(get_name(conn, node).await.map_err(|_| ()));
    let states = get_state(conn, node).await.unwrap_or_default();
    let focused = has_state(&states, STATE_FOCUSED);
    let disabled = !states.is_empty()
        && !has_state(&states, STATE_ENABLED)
        && !has_state(&states, STATE_SENSITIVE);

    let value = if is_password_role(role_id) {
        Some("(password)".to_string())
    } else {
        read_node_value(conn, node, role_id).await
    };

    let bounds = get_bounds(conn, node, window_origin, shot_scale).await;
    Ok(NodeInfo {
        role_kind,
        label,
        value,
        disabled,
        focused,
        bounds,
        truncation,
    })
}

/// Build an uncached zbus proxy (AT-SPI2 nodes do not implement `Properties.GetAll`).
async fn uncached_proxy<'a>(
    conn: &'a Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> Result<Proxy<'a>> {
    let builder: zbus::proxy::Builder<'a, Proxy<'a>> = zbus::proxy::Builder::new(conn);
    let proxy = builder
        .destination(dest)?
        .path(path)?
        .interface(iface)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    Ok(proxy)
}

async fn node_proxy<'a>(
    conn: &'a Connection,
    node: &'a AtspiRef,
    iface: &'a str,
) -> Result<Proxy<'a>> {
    uncached_proxy(conn, &node.bus_name, &node.path, iface).await
}

async fn read_node_value(conn: &Connection, node: &AtspiRef, role_id: u32) -> Option<String> {
    // Only query Text/Value interfaces on authoritative text/entry/range roles:
    // 52=SPIN_BUTTON, 60=TERMINAL, 61=TEXT, 73=PARAGRAPH, 79=ENTRY, 94=DOCUMENT_TEXT.
    if matches!(role_id, 52 | 60 | 61 | 73 | 79 | 94)
        && let Ok(proxy) = node_proxy(conn, node, "org.a11y.atspi.Text").await
        && let Ok(count) = proxy.get_property::<i32>("CharacterCount").await
        && count > 0
    {
        let end = count.min(160);
        if let Ok(text) = proxy.call::<_, _, String>("GetText", &(0_i32, end)).await
            && !text.trim().is_empty()
        {
            return Some(text);
        }
    }
    if matches!(role_id, 42 | 48 | 51 | 52)
        && let Ok(proxy) = node_proxy(conn, node, "org.a11y.atspi.Value").await
        && let Ok(v) = proxy.get_property::<f64>("CurrentValue").await
    {
        return Some(format!("{v}"));
    }
    None
}

#[derive(Default)]
struct WindowMatchCandidates {
    saw_pid_match: bool,
    pid_title: Vec<AtspiRef>,
    pid_any: Vec<AtspiRef>,
    name_title: Vec<AtspiRef>,
}

impl WindowMatchCandidates {
    fn select(mut self) -> Option<AtspiRef> {
        if !self.pid_title.is_empty() {
            return (self.pid_title.len() == 1).then(|| self.pid_title.remove(0));
        }
        if !self.pid_any.is_empty() {
            return (self.pid_any.len() == 1).then(|| self.pid_any.remove(0));
        }
        // When the target PID is present in AT-SPI2, never fall back to a
        // different process.
        if self.saw_pid_match {
            return None;
        }
        if self.name_title.len() == 1 {
            return Some(self.name_title.remove(0));
        }
        None
    }
}

fn atspi_app_matches_window(app_name: &str, window_app_id: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches(".desktop").to_ascii_lowercase();
    let (a, w) = (norm(app_name), norm(window_app_id));
    if a.is_empty() || w.is_empty() || w == "unknown" {
        return false;
    }
    if a == w {
        return true;
    }
    if a.contains('.') && w.contains('.') {
        return false;
    }
    a.rsplit('.').next() == w.rsplit('.').next()
}

/// The AT-SPI2 root of `window`. Only apps that can own it are asked, so one
/// that hangs elsewhere on the display holds up nothing.
async fn find_window_accessible(
    conn: &Connection,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    within(patience::LOOK, find_frame(conn, window)).await
}

async fn find_frame(conn: &Connection, window: &SwayWindow) -> Result<Option<AtspiRef>> {
    let root = AtspiRef {
        bus_name: ATSPI_REGISTRY_BUS.to_string(),
        path: ATSPI_ROOT_PATH.to_string(),
    };
    let apps = get_children(conn, &root)
        .await
        .map(|(v, _)| v)
        .unwrap_or_default();
    // The bus itself knows each app's process.
    let target_pid = u32::try_from(window.pid).ok();
    let (mut ours, mut others) = (Vec::new(), Vec::new());
    for app in apps {
        let pid = connection_pid(conn, &app.bus_name).await;
        if target_pid.is_some() && pid == target_pid {
            ours.push(app);
        } else {
            others.push(app);
        }
    }
    let (ours_seen, others_seen) = (ours.len(), others.len());

    let mut candidates = WindowMatchCandidates {
        saw_pid_match: !ours.is_empty(),
        ..Default::default()
    };
    let mut silent = false;
    for app in ours {
        silent |= add_frames_by_pid(conn, &app, window, &mut candidates).await;
    }
    if !candidates.saw_pid_match {
        candidates.name_title = frames_by_name(conn, others, window).await;
    }

    if let Some(found) = candidates.select() {
        return Ok(Some(found));
    }
    if silent {
        return Err(NoAnswer.into());
    }
    tracing::debug!(
        "AT-SPI2 no unambiguous match for win {} (pid={}, app={}, title={:?}); registry apps: {ours_seen} of its pid, {others_seen} others",
        window.id,
        window.pid,
        window.app_id,
        window.title,
    );
    Ok(None)
}

/// Add the windows of `app`, whose process is that of `window`. True if it
/// did not answer in time.
async fn add_frames_by_pid(
    conn: &Connection,
    app: &AtspiRef,
    window: &SwayWindow,
    candidates: &mut WindowMatchCandidates,
) -> bool {
    let frames = match get_children(conn, app).await {
        Ok((frames, _)) => frames,
        Err(why) => return timed_out(&why),
    };
    let mut silent = false;
    for frame in frames {
        match get_name(conn, &frame).await {
            Ok(title) if !window.title.is_empty() && title == window.title => {
                candidates.pid_title.push(frame.clone());
            }
            Ok(_) => {}
            Err(why) => silent |= timed_out(&why),
        }
        candidates.pid_any.push(frame);
    }
    silent
}

/// The windows titled as `window` in those of `apps` with the name of its
/// app. All are asked at once, and one that hangs is left out.
async fn frames_by_name(
    conn: &Connection,
    apps: Vec<AtspiRef>,
    window: &SwayWindow,
) -> Vec<AtspiRef> {
    if window.title.is_empty() {
        return Vec::new();
    }
    let mut asks = JoinSet::new();
    for app in apps {
        let (conn, window) = (conn.clone(), window.clone());
        asks.spawn(async move {
            within(patience::CALL, app_frames_by_name(&conn, &app, &window))
                .await
                .unwrap_or_default()
        });
    }
    asks.join_all().await.into_iter().flatten().collect()
}

async fn app_frames_by_name(
    conn: &Connection,
    app: &AtspiRef,
    window: &SwayWindow,
) -> Result<Vec<AtspiRef>> {
    if !atspi_app_matches_window(&get_name(conn, app).await?, &window.app_id) {
        return Ok(Vec::new());
    }
    let mut titled = Vec::new();
    for frame in get_children(conn, app).await?.0 {
        if get_name(conn, &frame)
            .await
            .is_ok_and(|title| title == window.title)
        {
            titled.push(frame);
        }
    }
    Ok(titled)
}

/// Whether `node` is in the window whose AT-SPI2 root is `frame`. An app can
/// move an element to another window or drop it, and its reference still
/// answers, so only its ancestors tell.
async fn belongs(conn: &Connection, node: &AtspiRef, frame: &AtspiRef) -> Result<()> {
    within(patience::LOOK, climb(conn, node, frame)).await
}

async fn climb(conn: &Connection, node: &AtspiRef, frame: &AtspiRef) -> Result<()> {
    let mut at = node.clone();
    for _ in 0..MAX_ANCESTORS {
        if at == *frame {
            return Ok(());
        }
        at = get_parent(conn, &at).await.map_err(|why| gone(&why))?;
    }
    Err(StaleElement.into())
}

async fn get_parent(conn: &Connection, node: &AtspiRef) -> Result<AtspiRef> {
    let proxy = node_proxy(conn, node, "org.a11y.atspi.Accessible").await?;
    let parent: zbus::zvariant::OwnedValue = proxy.get_property("Parent").await?;
    let (bus_name, path): (String, zbus::zvariant::ObjectPath<'_>) =
        zbus::zvariant::Value::from(parent).downcast()?;
    Ok(AtspiRef {
        bus_name,
        path: path.to_string(),
    })
}

async fn connection_pid(conn: &Connection, bus_name: &str) -> Option<u32> {
    let proxy = uncached_proxy(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    .ok()?;
    proxy
        .call::<_, _, u32>("GetConnectionUnixProcessID", &(bus_name,))
        .await
        .ok()
}

async fn get_role(conn: &Connection, node: &AtspiRef) -> Result<u32> {
    let proxy = node_proxy(conn, node, "org.a11y.atspi.Accessible").await?;
    Ok(proxy.call("GetRole", &()).await?)
}

async fn get_name(conn: &Connection, node: &AtspiRef) -> Result<String> {
    let proxy = node_proxy(conn, node, "org.a11y.atspi.Accessible").await?;
    Ok(proxy.get_property("Name").await?)
}

async fn get_state(conn: &Connection, node: &AtspiRef) -> Result<Vec<u32>> {
    let proxy = node_proxy(conn, node, "org.a11y.atspi.Accessible").await?;
    Ok(proxy.call("GetState", &()).await?)
}

fn has_state(words: &[u32], bit: u32) -> bool {
    let word = (bit / 32) as usize;
    let mask = 1u32 << (bit % 32);
    words.get(word).is_some_and(|w| (w & mask) != 0)
}

async fn get_child_count(conn: &Connection, node: &AtspiRef) -> usize {
    let Ok(proxy) = node_proxy(conn, node, "org.a11y.atspi.Accessible").await else {
        return 0;
    };
    if let Ok(count) = proxy.get_property::<i32>("ChildCount").await {
        return usize::try_from(count).unwrap_or(0);
    }
    proxy
        .call::<_, _, Vec<(String, OwnedObjectPath)>>("GetChildren", &())
        .await
        .map_or(0, |list| list.len())
}

async fn get_children(
    conn: &Connection,
    node: &AtspiRef,
) -> Result<(Vec<AtspiRef>, TruncationReasons)> {
    let proxy = node_proxy(conn, node, "org.a11y.atspi.Accessible").await?;
    let list: zbus::Result<Vec<(String, OwnedObjectPath)>> = proxy.call("GetChildren", &()).await;
    if list.as_ref().is_err_and(call_timed_out) {
        return Err(NoAnswer.into());
    }
    if let Ok(list) = list {
        let raw = list
            .into_iter()
            .map(|(bus, path)| (bus, path.to_string()))
            .collect();
        let (pairs, reasons) = collect_child_refs(raw);
        let children = pairs
            .into_iter()
            .map(|(bus_name, path)| AtspiRef { bus_name, path })
            .collect();
        return Ok((children, reasons));
    }
    let count: i32 = proxy.get_property("ChildCount").await?;
    if count <= 0 {
        return Ok((Vec::new(), TruncationReasons::empty()));
    }
    let cap_i32 = i32::try_from(ATSPI_CHILD_CAP).unwrap_or(256);
    let mut reasons = if count > cap_i32 {
        TruncationReasons::NODE_CAP
    } else {
        TruncationReasons::empty()
    };
    let capped = count.min(cap_i32);
    let mut out = Vec::with_capacity(usize::try_from(capped).unwrap_or(0));
    for idx in 0..capped {
        let res = proxy
            .call::<_, _, (String, OwnedObjectPath)>("GetChildAtIndex", &(idx,))
            .await
            .map(|(bus, path)| (bus, path.to_string()))
            .map_err(|_| ());
        let (child, child_reason) = classify_indexed_child(res);
        reasons |= child_reason;
        if let Some((bus_name, path)) = child {
            out.push(AtspiRef { bus_name, path });
        }
    }
    Ok((out, reasons))
}

async fn get_bounds(
    conn: &Connection,
    node: &AtspiRef,
    window_origin: (i32, i32),
    scale: f64,
) -> Option<(i32, i32, i32, i32)> {
    let proxy = uncached_proxy(
        conn,
        node.bus_name.as_str(),
        node.path.as_str(),
        "org.a11y.atspi.Component",
    )
    .await
    .ok()?;
    // Prefer WINDOW_COORDS + Sway content origin (GTK4 returns 0,0 for DESKTOP_COORDS on Wayland).
    let in_window = proxy
        .call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(COORD_TYPE_WINDOW,))
        .await;
    if in_window.as_ref().is_err_and(call_timed_out) {
        return None;
    }
    if let Ok(extents) = in_window
        && let Some(center) = window_coords_to_display_center(window_origin, extents, scale)
    {
        return Some(center);
    }
    if let Ok(extents) = proxy
        .call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(COORD_TYPE_SCREEN,))
        .await
        && let Some(center) = window_coords_to_display_center((0, 0), extents, scale)
    {
        return Some(center);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(path: &str) -> AtspiRef {
        AtspiRef {
            bus_name: ":1.1".into(),
            path: path.into(),
        }
    }

    #[test]
    fn pid_match_beats_name_and_rejects_ambiguous_fallbacks() {
        let mut c = WindowMatchCandidates {
            saw_pid_match: true,
            ..Default::default()
        };
        c.name_title.push(mk("/other"));
        c.pid_any.push(mk("/pid"));
        assert_eq!(c.select().map(|r| r.path), Some("/pid".into()));

        let amb_pid = WindowMatchCandidates {
            saw_pid_match: true,
            pid_any: vec![mk("/a"), mk("/b")],
            name_title: vec![mk("/other")],
            ..Default::default()
        };
        assert!(amb_pid.select().is_none());

        let amb_name = WindowMatchCandidates {
            name_title: vec![mk("/x"), mk("/y")],
            ..Default::default()
        };
        assert!(amb_name.select().is_none());
    }
}
