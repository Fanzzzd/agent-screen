use super::routing::{Hit, hits_fresh, topmost_hit_in};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use objc2_core_graphics::{CGWindowLevelForKey, CGWindowLevelKey};
/// Reads the live on-screen window and remote-panel state under a drag
/// before each event, via [`hits_fresh`].
#[derive(Default)]
pub(crate) struct DragSight;

pub(super) type PanelKey = (WindowTarget, i64, Rect);

/// The windows under a drag at one moment, from `DragSight::look`.
pub(crate) struct DragScene {
    pub(super) hits: Vec<Hit>,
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
        DragScene {
            hits: hits_fresh(),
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
        self.hits
            .iter()
            .find(|hit| hit.host.window_id == window_id)
            .map(|hit| hit.bounds)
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
