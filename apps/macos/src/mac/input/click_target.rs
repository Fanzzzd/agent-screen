use super::RealClickHit;
use super::routing::{Hit, hits, hits_fresh, topmost_hit_in};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::open_menu::{AIM_GONE, Framed, Listed, Menu, press_reaches};
use agent_screen_model::popup_hold::visible;
use objc2_core_graphics::{CGWindowLevelForKey, CGWindowLevelKey};

/// The window at `at` by the window that hosts it, and the frame of what is
/// there: the window a press at `at` goes to belongs to it. The rule for a
/// click bound to an element's windows (`bound_click_reaches`).
pub(crate) fn host_at(at: (f64, f64)) -> Option<(WindowTarget, Rect)> {
    topmost_hit_in(&hits(), at).map(|h| (h.host, h.bounds))
}

/// The app window at a global point, as a press there would hit it, and
/// its frame. None for a menu, a pop-up, or a panel another process draws.
pub(crate) fn window_at(at: (f64, f64)) -> Option<(WindowTarget, Rect)> {
    topmost_hit_in(&hits(), at)
        .filter(|h| h.layer == 0 && h.target == h.host)
        .map(|h| (h.target, h.bounds))
}

/// The window `id` while it is on screen with some of it in `area`.
pub(crate) fn window_in(id: u32, area: Rect) -> Option<WindowTarget> {
    hits()
        .into_iter()
        .find(|h| h.host.window_id == id && h.bounds.intersects(&area))
        .map(|h| h.host)
}

/// The window of an app other than `pid` that a press at `at` would reach: a
/// document, a floating panel or a dialog. None for what sits higher, such
/// as a menu, a completion list or an input method's candidates, which may
/// be another process's.
pub(crate) fn other_app_at(at: (f64, f64), pid: i32) -> Option<u32> {
    topmost_hit_in(&hits(), at)
        .filter(|h| (0..=8).contains(&h.layer) && h.host.pid != pid)
        .map(|h| h.host.window_id)
}

/// The window under a `real_input` drag's start or end: includes sheets and
/// panels (levels 0..=8) by their host window (#205), plus the live receiving
/// process (`hit.target.pid`, resolved at `at` via `Hit::at`) so protected
/// hosted views inside an unprotected host ask for approval at submission time.
pub(crate) fn real_drag_window_at(at: (f64, f64)) -> Option<(WindowTarget, Rect, i32)> {
    topmost_hit_in(&hits_fresh(), at)
        .filter(|h| (0..=8).contains(&h.layer))
        .map(|h| (h.host, h.bounds, h.target.pid))
}

/// If a remote view panel owned by another process draws inside `host` at `at`
/// (e.g. a hosted file panel or popover inside an unprotected host window),
/// return that remote process's PID using live `cg::remote_panels()`.
pub(crate) fn remote_panel_pid_at(at: (f64, f64), host: WindowTarget) -> Option<i32> {
    hits_fresh()
        .into_iter()
        .find(|h| h.host == host && h.bounds.contains(at))
        .and_then(|h| {
            let resolved = h.at(at);
            (resolved.target.pid != host.pid).then_some(resolved.target.pid)
        })
}

pub(crate) fn real_click_at(
    at: (f64, f64),
    display_windows: &[WindowTarget],
) -> Option<RealClickHit> {
    let popup_menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::PopUpMenuWindowLevelKey,
    ));
    resolve_real_click(
        &hits_fresh(),
        display_windows,
        popup_menu,
        cg::is_remote_view_service,
        at,
    )
}

/// Whether `at` is still directly over `expected` (`menu` when clicking an
/// open pop-up menu, else `window`), returning the live point-resolved
/// receiving PID (`topmost_hit_in(&hits_fresh(), at).target.pid`) so hosted
/// view replacements cannot bypass containment while popover arrows/borders
/// stay aligned with `resolve_real_click`.
pub(crate) fn real_click_hit_pid(
    at: (f64, f64),
    window: WindowTarget,
    menu: Option<WindowTarget>,
    aim: Option<Framed>,
    right_release: Option<(&[Listed], Rect)>,
) -> Result<i32, &'static str> {
    checked_click_hit(&hits_fresh(), at, window, menu, aim, right_release)
}

/// Classify the covering window against the same live list that will
/// verify the original hit. The hit list already excludes zero alpha.
fn is_popup(top: Hit, behind: &[Hit]) -> bool {
    let listed = |hit: &Hit| Listed {
        window: hit.host.window_id,
        pid: hit.host.pid,
        layer: hit.layer,
        alpha: 1.0,
        bounds: hit.bounds,
    };
    let under: Vec<_> = behind.iter().map(listed).collect();
    Menu::of(&listed(&top), &under).is_some()
}

pub(super) fn checked_click_hit(
    hits: &[Hit],
    at: (f64, f64),
    window: WindowTarget,
    menu: Option<WindowTarget>,
    aim: Option<Framed>,
    right_release: Option<(&[Listed], Rect)>,
) -> Result<i32, &'static str> {
    let (mut hit, behind) = hits
        .iter()
        .position(|h| h.bounds.contains(at))
        .map_or((None, &hits[..0]), |i| {
            (Some(hits[i].at(at)), &hits[i + 1..])
        });
    // Only a new, local menu of the clicked app can cover the right
    // button's release. Check the original hit immediately beneath it in
    // the same fresh window list, including its hosted view and aim.
    if let (Some(top), Some((before, area))) = (hit, right_release)
        && top.target == top.host
        && top.host.pid == window.pid
        && top.bounds.kept_inside(&area) == top.bounds
        && before
            .iter()
            .any(|w| w.window == window.window_id && w.pid == window.pid)
        && !visible(before, top.host.window_id)
        && is_popup(top, behind)
    {
        hit = topmost_hit_in(behind, at);
    }
    if let Some(aim) = aim
        && !press_reaches(aim, hit.map(Hit::windows))
    {
        return Err(AIM_GONE);
    }
    let hit = hit.ok_or("no window was found at the click point")?;
    agent_screen_model::real_click::check_host(menu.unwrap_or(window), hit.host)?;
    let level_ok = if menu.is_some() {
        hit.layer
            == i64::from(CGWindowLevelForKey(
                CGWindowLevelKey::PopUpMenuWindowLevelKey,
            ))
    } else {
        (0..=8).contains(&hit.layer)
    };
    level_ok
        .then_some(hit.target.pid)
        .ok_or("the target window level changed")
}

pub(super) fn resolve_real_click(
    hits: &[Hit],
    display_windows: &[WindowTarget],
    popup_menu: i64,
    is_remote: impl Fn(i32) -> bool,
    at: (f64, f64),
) -> Option<RealClickHit> {
    // Resolved at the point: a popover's arrow or border is the app's, so
    // Accessibility reads the app there and the remote view on its content.
    let hit = topmost_hit_in(hits, at)?;
    if (0..=8).contains(&hit.layer) && display_windows.contains(&hit.host) {
        return Some(RealClickHit {
            window: hit.host,
            window_frame: hit.bounds,
            menu: None,
            ax_pid: hit.target.pid,
        });
    }
    if hit.layer == popup_menu {
        let owner = hits.iter().find(|w| {
            (0..=8).contains(&w.layer)
                && display_windows.contains(&w.host)
                && (w.host.pid == hit.host.pid || is_remote(hit.host.pid))
        })?;
        return Some(RealClickHit {
            window: owner.host,
            window_frame: owner.bounds,
            menu: Some((hit.host, hit.bounds)),
            ax_pid: hit.target.pid,
        });
    }
    None
}
