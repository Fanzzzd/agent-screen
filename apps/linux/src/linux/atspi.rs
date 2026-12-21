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
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

const ATSPI_REGISTRY_BUS: &str = "org.a11y.atspi.Registry";
const ATSPI_ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";

/// `ATSPI_COORD_TYPE_WINDOW = 1` (relative to the top-level window content area).
const COORD_TYPE_WINDOW: u32 = 1;
/// `ATSPI_COORD_TYPE_SCREEN = 0` (fallback when window coords are empty).
const COORD_TYPE_SCREEN: u32 = 0;

/// Bit positions in AT-SPI2 `GetState()` bitset (`[u32; 2]`).
const STATE_ENABLED: u32 = 8;
const STATE_FOCUSED: u32 = 11;
const STATE_SENSITIVE: u32 = 24;

/// Result of reading one window's accessibility tree.
#[derive(Debug)]
pub(crate) struct AtspiSnapshot {
    pub tree: String,
    pub elements: Vec<AtspiRef>,
    pub completeness: Completeness,
    pub depth_limited: bool,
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
    /// Action requested virtual pointer fallback at `(x, y)` in display pixels.
    ClickAt {
        x: f64,
        y: f64,
        right: bool,
    },
}

/// Connect to a display's private AT-SPI2 bus (`atspi_address`).
async fn connect_atspi(atspi_address: &str) -> Result<Connection> {
    let conn = tokio::time::timeout(
        Duration::from_secs(3),
        zbus::connection::Builder::address(atspi_address)?.build(),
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
    let conn = connect_atspi(atspi_address).await?;
    let root_ref = match subtree_root {
        Some(r) => r.clone(),
        None => find_window_accessible(&conn, window)
            .await?
            .with_context(|| {
                format!(
                    "no AT-SPI2 accessible tree found for window {} (pid {}, app {})",
                    window.id, window.pid, window.app_id
                )
            })?,
    };

    let mut visited = 0usize;
    let mut truncation = TruncationReasons::empty();
    let mut depth_limited = false;
    let mut elements = Vec::new();
    let mut lines = Vec::new();
    let mut cuts: Vec<Cut> = Vec::new();
    let mut seen: HashSet<AtspiRef> = HashSet::new();

    // Stack holds (ref, depth_in_named_elements, raw_nesting_depth).
    let mut stack: Vec<(AtspiRef, usize, usize)> = vec![(root_ref, 0, 0)];

    while let Some((node_ref, depth, raw_depth)) = stack.pop() {
        if elements.len() >= MAX_ELEMENTS || visited >= MAX_VISITS {
            truncation |= TruncationReasons::NODE_CAP;
            break;
        }
        if raw_depth > MAX_DEPTH + 16 || depth > MAX_DEPTH {
            truncation |= TruncationReasons::DEPTH_CAP;
            continue;
        }
        if !seen.insert(node_ref.clone()) {
            continue;
        }
        visited += 1;

        let Ok(info) = read_node_info(&conn, &node_ref, window.content_origin, shot_scale).await
        else {
            truncation |= TruncationReasons::PARTIAL_READ;
            continue;
        };
        truncation |= info.truncation;

        let is_named = match info.role_kind {
            RoleKind::Named(_) => true,
            RoleKind::Container(_) => info.label.is_some() || info.value.is_some(),
        };

        let next_depth = if is_named {
            let walk_index = elements.len();
            let role = match info.role_kind {
                RoleKind::Named(r) | RoleKind::Container(r) => r,
            };
            let formatted = FormattedNode {
                depth,
                role,
                label: info.label,
                value: info.value,
                disabled: info.disabled,
                focused: info.focused,
                bounds: info.bounds,
            };
            lines.push(format_node_line(walk_index, &formatted));
            elements.push(node_ref.clone());
            depth + 1
        } else {
            depth
        };

        if max_depth.is_some_and(|limit| next_depth > limit) {
            let hidden = get_child_count(&conn, &node_ref).await;
            if hidden > 0 && !elements.is_empty() {
                depth_limited = true;
                cuts.push(Cut {
                    after: elements.len() - 1,
                    depth: next_depth,
                    children: hidden,
                });
            }
            continue;
        }

        let (children, child_trunc) = get_children(&conn, &node_ref)
            .await
            .unwrap_or_else(|_| (Vec::new(), TruncationReasons::PARTIAL_READ));
        truncation |= child_trunc;
        for child in children.into_iter().rev() {
            stack.push((child, next_depth, raw_depth + 1));
        }
    }

    let tree = render_tree_with_cuts(&lines, &cuts);
    Ok(AtspiSnapshot {
        tree,
        elements,
        completeness: Completeness::from_reasons(truncation),
        depth_limited,
    })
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

fn ensure_agent_control(in_takeover: &AtomicBool) -> Result<()> {
    if in_takeover.load(Ordering::Acquire) {
        anyhow::bail!("user took over display during action; call wait_for_control");
    }
    Ok(())
}

/// Perform an accessibility action on a resolved `AtspiRef`, re-checking `in_takeover`
/// immediately before every mutating AT-SPI2 call.
pub(crate) async fn perform_action(
    atspi_address: &str,
    target: &AtspiRef,
    window_origin: (i32, i32),
    action: &str,
    value: Option<&str>,
    in_takeover: &AtomicBool,
) -> Result<ElementOutcome> {
    let conn = connect_atspi(atspi_address).await?;
    ensure_agent_control(in_takeover)?;
    match action {
        "read_text" => read_element_text(&conn, target).await,
        "set_value" => {
            let text = value.unwrap_or("");
            set_element_text(&conn, target, text, in_takeover).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "insert_text" => {
            let text = value.unwrap_or("");
            insert_element_text(&conn, target, text, in_takeover).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "focus" => {
            grab_focus(&conn, target, in_takeover).await?;
            Ok(ElementOutcome::Done { note: None })
        }
        "right_click" => {
            let (cx, cy) = element_center(&conn, target, window_origin)
                .await
                .context("element has no screen coordinates for right_click")?;
            ensure_agent_control(in_takeover)?;
            Ok(ElementOutcome::ClickAt {
                x: f64::from(cx),
                y: f64::from(cy),
                right: true,
            })
        }
        "press" => {
            if try_do_action(&conn, target, in_takeover).await? {
                return Ok(ElementOutcome::Done { note: None });
            }
            let (cx, cy) = element_center(&conn, target, window_origin)
                .await
                .context("element exposes no AT-SPI Action and has no clickable bounds")?;
            ensure_agent_control(in_takeover)?;
            Ok(ElementOutcome::ClickAt {
                x: f64::from(cx),
                y: f64::from(cy),
                right: false,
            })
        }
        other => anyhow::bail!("unsupported element action: {other}"),
    }
}

/// Return `true` when the currently focused accessible element in `window` is a
/// password field (`ATSPI_ROLE_PASSWORD_TEXT`).
pub(crate) async fn is_password_focused(atspi_address: &str, window: &SwayWindow) -> bool {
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

async fn find_window_accessible(
    conn: &Connection,
    window: &SwayWindow,
) -> Result<Option<AtspiRef>> {
    let root = AtspiRef {
        bus_name: ATSPI_REGISTRY_BUS.to_string(),
        path: ATSPI_ROOT_PATH.to_string(),
    };
    let apps = get_children(conn, &root)
        .await
        .map(|(v, _)| v)
        .unwrap_or_default();
    let target_pid = u32::try_from(window.pid).ok();
    let mut candidates = WindowMatchCandidates::default();
    let mut debug_apps = Vec::new();

    for app in apps {
        let app_pid = connection_pid(conn, &app.bus_name).await;
        let pid_matches = target_pid.is_some() && app_pid == target_pid;
        if pid_matches {
            candidates.saw_pid_match = true;
        }
        let app_name = get_name(conn, &app).await.unwrap_or_default();
        let frames = get_children(conn, &app)
            .await
            .map(|(v, _)| v)
            .unwrap_or_default();
        debug_apps.push(format!(
            "{}(pid={:?}, bus={}, frames={})",
            app_name,
            app_pid,
            app.bus_name,
            frames.len()
        ));

        let name_matches = atspi_app_matches_window(&app_name, &window.app_id);

        for frame in &frames {
            let title = get_name(conn, frame).await.unwrap_or_default();
            let title_matches = !window.title.is_empty() && title == window.title;
            if pid_matches {
                if title_matches {
                    candidates.pid_title.push(frame.clone());
                }
                candidates.pid_any.push(frame.clone());
            } else if title_matches && name_matches {
                candidates.name_title.push(frame.clone());
            }
        }
    }

    if let Some(found) = candidates.select() {
        return Ok(Some(found));
    }
    tracing::debug!(
        "AT-SPI2 no unambiguous match for win {} (pid={}, app={}, title={:?}); registry apps: {:?}",
        window.id,
        window.pid,
        window.app_id,
        window.title,
        debug_apps
    );
    Ok(None)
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
    if let Ok(list) = proxy
        .call::<_, _, Vec<(String, OwnedObjectPath)>>("GetChildren", &())
        .await
    {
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
    if let Ok(extents) = proxy
        .call::<_, _, (i32, i32, i32, i32)>("GetExtents", &(COORD_TYPE_WINDOW,))
        .await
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

async fn element_center(
    conn: &Connection,
    target: &AtspiRef,
    window_origin: (i32, i32),
) -> Option<(i32, i32)> {
    // Element click fallback sends native compositor pixels directly to InputHandle.
    let (cx, cy, _, _) = get_bounds(conn, target, window_origin, 1.0).await?;
    Some((cx, cy))
}

async fn try_do_action(
    conn: &Connection,
    target: &AtspiRef,
    in_takeover: &AtomicBool,
) -> Result<bool> {
    let Ok(proxy) = uncached_proxy(
        conn,
        target.bus_name.as_str(),
        target.path.as_str(),
        "org.a11y.atspi.Action",
    )
    .await
    else {
        return Ok(false);
    };
    let n: i32 = proxy.get_property("NActions").await.unwrap_or(0);
    if n <= 0 {
        return Ok(false);
    }
    ensure_agent_control(in_takeover)?;
    Ok(proxy
        .call::<_, _, bool>("DoAction", &(0_i32,))
        .await
        .unwrap_or(false))
}

async fn grab_focus(conn: &Connection, target: &AtspiRef, in_takeover: &AtomicBool) -> Result<()> {
    let proxy = uncached_proxy(
        conn,
        target.bus_name.as_str(),
        target.path.as_str(),
        "org.a11y.atspi.Component",
    )
    .await?;
    ensure_agent_control(in_takeover)?;
    let focused: bool = proxy.call("GrabFocus", &()).await?;
    if !focused {
        anyhow::bail!("AT-SPI Component.GrabFocus returned false");
    }
    Ok(())
}

async fn read_element_text(conn: &Connection, target: &AtspiRef) -> Result<ElementOutcome> {
    // Fail closed: never read text or selection unless role lookup succeeds
    // and confirms the element is not a password field.
    let role = get_role(conn, target)
        .await
        .context("failed to verify AT-SPI element role before reading text")?;
    if is_password_role(role) {
        return Ok(ElementOutcome::ReadText {
            text: "(password)".to_string(),
            selected: None,
        });
    }
    let proxy = node_proxy(conn, target, "org.a11y.atspi.Text").await?;
    let count: i32 = proxy.get_property("CharacterCount").await.unwrap_or(0);
    let text = if count > 0 {
        proxy
            .call::<_, _, String>("GetText", &(0_i32, count))
            .await
            .unwrap_or_default()
    } else {
        get_name(conn, target).await.unwrap_or_default()
    };
    let n_sel: i32 = proxy.call("GetNSelections", &()).await.unwrap_or(0);
    let selected = if n_sel > 0
        && let Ok((start, end)) = proxy
            .call::<_, _, (i32, i32)>("GetSelection", &(0_i32,))
            .await
        && end > start
    {
        proxy
            .call::<_, _, String>("GetText", &(start, end))
            .await
            .ok()
    } else {
        None
    };
    Ok(ElementOutcome::ReadText { text, selected })
}

async fn set_element_text(
    conn: &Connection,
    target: &AtspiRef,
    text: &str,
    in_takeover: &AtomicBool,
) -> Result<()> {
    let proxy = node_proxy(conn, target, "org.a11y.atspi.EditableText").await?;
    ensure_agent_control(in_takeover)?;
    let ok: bool = proxy.call("SetTextContents", &(text,)).await?;
    if !ok {
        anyhow::bail!("AT-SPI EditableText.SetTextContents returned false");
    }
    Ok(())
}

async fn insert_element_text(
    conn: &Connection,
    target: &AtspiRef,
    text: &str,
    in_takeover: &AtomicBool,
) -> Result<()> {
    let text_proxy = node_proxy(conn, target, "org.a11y.atspi.Text").await?;
    let caret: i32 = text_proxy.get_property("CaretOffset").await.unwrap_or(0);
    let edit_proxy = node_proxy(conn, target, "org.a11y.atspi.EditableText").await?;
    ensure_agent_control(in_takeover)?;
    let len = i32::try_from(text.chars().count()).unwrap_or(i32::MAX);
    let ok: bool = edit_proxy.call("InsertText", &(caret, text, len)).await?;
    if !ok {
        anyhow::bail!("AT-SPI EditableText.InsertText returned false");
    }
    Ok(())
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
