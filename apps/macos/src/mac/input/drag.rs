use super::routing::{Hit, mark_panels, reachable, topmost_hit_in};
use crate::mac::cg;
use crate::mac::windows::Grab;
use crate::model::{Rect, WindowTarget};
use objc2_core_graphics::{CGWindowLevelForKey, CGWindowLevelKey};
use std::thread;
use std::time::{Duration, Instant};

/// The window at a global point's display, held at that point. If `target` is
/// an attached modal sheet, watches its parent host window instead.
pub(super) fn held(target: WindowTarget, at: (f64, f64)) -> Option<Grab> {
    let host = crate::mac::ax::host_window_target(target);
    let watch = agent_screen_model::viewer_press::press_watch_target(target, host);
    let window = crate::mac::windows::find(watch.window_id)?;
    let display = cg::active_displays()
        .into_iter()
        .find(|&id| cg::display_bounds(id).contains(at))?;
    Grab::held(watch, window.bounds, at, display)
}

/// After the user's press and release in the Viewer: put the window back
/// on its display if the drag carried it off. An app that draws its own
/// title bar, as Electron apps do, has WindowServer move the window with
/// the real pointer, onto the user's screen, where their window manager
/// may then tile it. Posted drag events are processed asynchronously, so
/// any non-grabbed drag monitors `[0, 40, 150, 350, 700]` ms after release
/// even when the window has not left at `t = 0` ms yet.
pub(super) const VIEWER_DRAG_GUARD_TTL: Duration = Duration::from_secs(10);

static NEXT_VIEWER_DRAG_TOKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

type ActiveViewerDragMap = std::collections::HashMap<u32, Vec<(u64, Instant)>>;

static ACTIVE_VIEWER_DRAGS: std::sync::LazyLock<std::sync::Mutex<ActiveViewerDragMap>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// RAII token marking `window_id` as actively being dragged in the Viewer or
/// watched by `keep_on_display`, so `guard_placed` pauses only for that window
/// rather than for the whole Takeover (`L5`), with a 10 s auto-expiry if a
/// Viewer release never arrives (`L7`).
pub(crate) struct ViewerDragGuard {
    pub(super) window_id: u32,
    token: u64,
}

impl ViewerDragGuard {
    pub(crate) fn new(window_id: u32) -> Self {
        Self::new_at(window_id, Instant::now())
    }

    pub(super) fn new_at(window_id: u32, now: Instant) -> Self {
        let token = NEXT_VIEWER_DRAG_TOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut map) = ACTIVE_VIEWER_DRAGS.lock() {
            let entries = map.entry(window_id).or_default();
            entries.retain(|(_, started)| {
                now.saturating_duration_since(*started) < VIEWER_DRAG_GUARD_TTL
            });
            entries.push((token, now));
        }
        Self { window_id, token }
    }
}

impl Drop for ViewerDragGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = ACTIVE_VIEWER_DRAGS.lock()
            && let Some(entries) = map.get_mut(&self.window_id)
        {
            entries.retain(|(token, _)| *token != self.token);
            if entries.is_empty() {
                map.remove(&self.window_id);
            }
        }
    }
}

pub(crate) fn viewer_watching_window(window_id: u32) -> bool {
    viewer_watching_window_at(window_id, Instant::now())
}

pub(super) fn viewer_watching_window_at(window_id: u32, now: Instant) -> bool {
    let Ok(mut map) = ACTIVE_VIEWER_DRAGS.lock() else {
        return false;
    };
    let Some(entries) = map.get_mut(&window_id) else {
        return false;
    };
    entries.retain(|(_, started)| now.saturating_duration_since(*started) < VIEWER_DRAG_GUARD_TTL);
    if entries.is_empty() {
        map.remove(&window_id);
        false
    } else {
        true
    }
}

pub(super) fn keep_on_display(press: Grab, at: (f64, f64), drag_moved: bool) {
    let left_now = press.left_display();
    if !agent_screen_model::viewer_press::should_watch_after_release(
        drag_moved,
        press.from(),
        at,
        left_now,
    ) {
        return;
    }
    let _watch_guard = ViewerDragGuard::new(press.target.window_id);
    thread::spawn(move || {
        let _keep_guard = _watch_guard;
        for wait in [0, 40, 150, 350, 700] {
            if wait > 0 {
                thread::sleep(Duration::from_millis(wait));
            }
            if press.left_display() {
                log::info!(
                    "input: window {} left its display in a drag, put back",
                    press.target.window_id
                );
                press.restore_to(at);
            }
        }
    });
}

/// What a drag with the user's pointer reads before each event: the
/// windows input can reach, as `hits` lists them. The full window list,
/// where `remote_panels` looks, costs several times the on-screen one, so
/// the panels are read again only when an on-screen window appears, goes,
/// moves or changes level. A file panel moves and shows with the empty
/// window of its app's in front of it, so a change to a panel is a change
/// on screen too. A panel that closed while that window stayed reads as no
/// window, which refuses at the press and the release. The drag's own
/// image, which moves with the pointer, isn't a change.
#[derive(Default)]
pub(crate) struct DragSight;

pub(super) type PanelKey = (WindowTarget, i64, Rect);

/// The windows under a drag at one moment, from `DragSight::look`.
pub(crate) struct DragScene {
    pub(super) hits: Vec<Hit>,
    frames: Vec<(u32, Rect)>,
    pub(super) source: WindowTarget,
    pub(super) drop: WindowTarget,
    pub(super) area: Rect,
}

impl DragSight {
    /// The windows now, read once for every point a check looks at. `source`
    /// and `drop` are the windows the drag starts and ends in on `area`.
    /// Always reads `cg::remote_panels()` live so a hosted view swapped behind
    /// an unmoved host window can never bypass live Protected App checks.
    #[expect(
        clippy::unused_self,
        reason = "callers hold a DragSight to read scenes through; the reads keep no state"
    )]
    pub(crate) fn look(&self, source: WindowTarget, drop: WindowTarget, area: Rect) -> DragScene {
        let menu = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::MainMenuWindowLevelKey,
        ));
        let status = i64::from(CGWindowLevelForKey(CGWindowLevelKey::StatusWindowLevelKey));
        // Only windows a press can reach are read in full: the menu bar
        // strips and status items, most of the list, are sorted out first.
        let on_screen = cg::on_screen_where(|_, layer, _| {
            (0..1000).contains(&layer) && layer != menu && layer != status
        });
        let frames = on_screen
            .iter()
            .map(|w| (w.target.window_id, w.bounds))
            .collect();
        let mut hits = reachable(on_screen, menu, status);
        let panels = cg::remote_panels();
        let popup_menu = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::PopUpMenuWindowLevelKey,
        ));
        mark_panels(&mut hits, &panels, popup_menu);
        DragScene {
            hits,
            frames,
            source,
            drop,
            area,
        }
    }
}

impl DragScene {
    /// A window's frame, None when it isn't on screen as a window a press
    /// can reach.
    pub(crate) fn frame(&self, window_id: u32) -> Option<Rect> {
        self.frames
            .iter()
            .find(|(id, _)| *id == window_id)
            .map(|(_, frame)| *frame)
    }

    /// The app window under a point of the drag: as `window_at`, but the
    /// drag's own image doesn't cover it, sheets and panels (levels 0..=8)
    /// count by their host window, and a pop-up menu the drag itself opened
    /// on `area` counts as `drop` (#205).
    pub(crate) fn under(&self, at: (f64, f64)) -> Option<WindowTarget> {
        let dragging = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::DraggingWindowLevelKey,
        ));
        let popup_menu = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::PopUpMenuWindowLevelKey,
        ));
        resolve_drag_under(
            &self.hits,
            (self.source, self.drop),
            self.area,
            (dragging, popup_menu),
            cg::is_remote_view_service,
            at,
        )
    }

    /// Raw `(target_pid, host_pid)` of the topmost non-drag-image window under
    /// `at` (resolved at the exact point via `Hit::at` so popover arrows and
    /// borders map to their host while remote-view content maps to its hosted
    /// process), so execution can reject paths or endpoints over Protected Apps.
    pub(crate) fn raw_hit_pids(&self, at: (f64, f64)) -> Option<(i32, i32)> {
        let dragging = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::DraggingWindowLevelKey,
        ));
        self.hits
            .iter()
            .filter(|h| !(h.layer == dragging && h.target.pid == self.source.pid))
            .find(|h| h.bounds.contains(at))
            .map(|h| {
                let resolved = h.at(at);
                (resolved.target.pid, resolved.host.pid)
            })
    }
}

pub(super) fn resolve_drag_under(
    hits: &[Hit],
    (source, drop): (WindowTarget, WindowTarget),
    area: Rect,
    (dragging, popup_menu): (i64, i64),
    is_remote: impl Fn(i32) -> bool,
    at: (f64, f64),
) -> Option<WindowTarget> {
    let hit = hits
        .iter()
        .filter(|h| !(h.layer == dragging && h.target.pid == source.pid))
        .find(|h| h.bounds.contains(at))?;
    if (0..=8).contains(&hit.layer) {
        Some(hit.host)
    } else if hit.layer == popup_menu
        && area.contains(at)
        && (hit.host.pid == source.pid || is_remote(hit.host.pid))
    {
        Some(drop)
    } else {
        None
    }
}

/// Pure check returning `(host_window, owner_display)` when the topmost
/// reachable window at `at` is a document/panel (`layer 0..=8`) recorded on a
/// display other than `display` (`M2`). Agent pointer tools refuse instead of
/// operating that foreign window or clicking through it to a hidden window below.
pub(super) fn foreign_recorded_top_window_in(
    hits: &[Hit],
    display: crate::model::DisplayId,
    at: (f64, f64),
    recorded_owners: &std::collections::BTreeMap<u32, crate::model::DisplayId>,
) -> Option<(WindowTarget, crate::model::DisplayId)> {
    let top = topmost_hit_in(hits, at)?;
    if !(0..=8).contains(&top.layer) {
        return None;
    }
    let owner = recorded_owners.get(&top.host.window_id).copied()?;
    (owner != display).then_some((top.host, owner))
}
