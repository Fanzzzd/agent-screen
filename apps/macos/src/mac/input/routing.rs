use super::drag::{PanelKey, foreign_recorded_top_window_in};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::key_window::{Focus, Lost, keys_fallback};
use agent_screen_model::open_menu::{Framed, press_reaches};
use agent_screen_model::placement::Stacked;
use objc2_core_graphics::{CGWindowLevelForKey, CGWindowLevelKey};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) struct Hit {
    /// Where input goes: for a file panel, the process that draws it.
    pub(super) target: WindowTarget,
    /// The app's own window: for a file panel, the empty one in front.
    pub(super) host: WindowTarget,
    pub(super) bounds: Rect,
    pub(super) layer: i64,
    /// For a popover whose content another process draws (#306), that
    /// content's frame inside `bounds`. `target` draws only this part:
    /// a point outside it, such as on the arrow, goes to `host`. None for
    /// a file panel drawn at the host's frame, and for any other window.
    pub(super) content: Option<Rect>,
}

pub(super) fn topmost_hit_in(hits: &[Hit], at: (f64, f64)) -> Option<Hit> {
    hits.iter()
        .find(|h| h.bounds.contains(at))
        .map(|h| h.at(at))
}

impl Hit {
    fn stacked(self) -> Stacked {
        Stacked {
            window: self.host.window_id,
            pid: self.host.pid,
            bounds: self.bounds,
            system: of_system(self.host.pid),
            hosted: self.target != self.host,
        }
    }

    /// Where a point on this window goes: a point of a popover outside
    /// the content another process draws, such as on its arrow, goes to
    /// the app's window.
    pub(super) fn at(self, at: (f64, f64)) -> Self {
        match self.content {
            Some(content) if !content.contains(at) => Self {
                target: self.host,
                content: None,
                ..self
            },
            _ => self,
        }
    }

    /// The app's window and the one that takes the press, for
    /// `open_menu::press_reaches`.
    pub(super) fn windows(self) -> [Framed; 2] {
        [
            (self.host.window_id, self.bounds),
            (self.target.window_id, self.content.unwrap_or(self.bounds)),
        ]
    }

    /// Whether keys need a click on this window first: a file panel drawn
    /// at the app's window's frame takes keys only once clicked. A popover
    /// another process draws gets none: the click would land on its
    /// controls before the key.
    pub(super) fn needs_wake(&self, pressed_panels: &[u32]) -> bool {
        self.target != self.host
            && self.content.is_none()
            && !pressed_panels.contains(&self.target.window_id)
    }

    /// The point AppKit routes a scroll by: relative to the frame
    /// WindowServer reports for the target, else to the content or window
    /// frame hit-tested.
    pub(super) fn scroll_location(&self, at: (f64, f64), routed: Option<Rect>) -> (f64, f64) {
        super::stamping::local_point(at, routed.or(self.content).or(Some(self.bounds)))
    }
}

pub(crate) fn foreign_window_at(
    display: crate::model::DisplayId,
    at: (f64, f64),
) -> Option<(WindowTarget, crate::model::DisplayId)> {
    // Only inspects `top.host` and `top.layer`, which `mark_panels` never
    // changes, so no `remote_panels` (`OptionAll`) scan is needed.
    let owners = crate::mac::windows::recorded_owners_snapshot();
    foreign_recorded_top_window_in(&hits_on_screen(), display, at, &owners)
}

/// Combined foreign-window guard and top-window lookup for an agent click
/// at `at` on `display`, using a single hit list. Returns `Err((host, owner))`
/// when a foreign recorded window is topmost at `at`, else `Ok(window_at)`.
pub(crate) fn click_check_at(
    display: crate::model::DisplayId,
    at: (f64, f64),
) -> Result<Option<(WindowTarget, Rect)>, (WindowTarget, crate::model::DisplayId)> {
    let list = hits();
    let owners = crate::mac::windows::recorded_owners_snapshot();
    click_check_in(&list, display, at, &owners)
}

pub(super) fn click_check_in(
    list: &[Hit],
    display: crate::model::DisplayId,
    at: (f64, f64),
    owners: &std::collections::BTreeMap<u32, crate::model::DisplayId>,
) -> Result<Option<(WindowTarget, Rect)>, (WindowTarget, crate::model::DisplayId)> {
    if let Some(foreign) = foreign_recorded_top_window_in(list, display, at, owners) {
        return Err(foreign);
    }
    // A popover's arrow or border is the app's window, as a press there
    // goes to it (`Hit::at`); its content is another process's view.
    let target = topmost_hit_in(list, at)
        .filter(|h| h.layer == 0 && h.target == h.host)
        .map(|h| (h.target, h.bounds));
    Ok(target)
}

/// Candidate Accessibility owner PIDs for an open `NSMenu` (`layer == 101`):
/// the menu's own target/host PIDs plus, when drawn by an out-of-process
/// `.xpc`/`.appex` view service, only the matching remote-panel host PID or
/// the single frontmost host window under/adjacent to `menu.bounds` (L7, #207).
pub(super) fn menu_pids_for(menu: &Hit, windows: &[Hit]) -> Vec<i32> {
    let on_display = cg::active_displays()
        .into_iter()
        .map(cg::display_bounds)
        .find(|b| b.intersects(&menu.bounds));
    resolve_menu_pids(menu, windows, on_display, cg::is_remote_view_service)
}

pub(super) fn resolve_menu_pids(
    menu: &Hit,
    windows: &[Hit],
    on_display: Option<Rect>,
    is_remote: impl Fn(i32) -> bool,
) -> Vec<i32> {
    let mut pids = vec![menu.target.pid];
    if menu.host.pid != menu.target.pid {
        pids.push(menu.host.pid);
        return pids;
    }
    if is_remote(menu.target.pid) {
        // First prefer an explicit remote-panel window backed by this `.appex`.
        for w in windows {
            if (0..=8).contains(&w.layer)
                && w.target.pid == menu.target.pid
                && w.host.pid != menu.target.pid
                && on_display.is_none_or(|d| w.bounds.intersects(&d))
            {
                if !pids.contains(&w.host.pid) {
                    pids.push(w.host.pid);
                }
                return pids;
            }
        }
        // Otherwise pick only the frontmost host window on that display whose
        // frame intersects or sits within 48 pt of the open menu (`windows` is
        // in front-to-back Z-order), never unrelated apps on the display (L7).
        for w in windows {
            if (0..=8).contains(&w.layer)
                && on_display.is_none_or(|d| w.bounds.intersects(&d))
                && w.bounds.inset(-48.0, -48.0).intersects(&menu.bounds)
                && !pids.contains(&w.host.pid)
            {
                pids.push(w.host.pid);
                break;
            }
        }
    }
    pids
}

/// What a press at `at` hits now, for `open_menu::press_reaches`. The look
/// every route of a press aimed at a pop-up takes just before it presses, by
/// the hit test of the posted press itself (`Worker::still_goes`).
pub(crate) fn press_hit_at(at: (f64, f64)) -> Option<[Framed; 2]> {
    topmost_hit_in(&hits(), at).map(Hit::windows)
}

/// Whether a press at `at` may go out: it is aimed at no pop-up, or at
/// pop-up `aim`, which it still hits (`press_hit_at`).
pub(crate) fn aimed_press_reaches(aim: Option<Framed>, at: (f64, f64)) -> bool {
    aim.is_none_or(|aim| press_reaches(aim, press_hit_at(at)))
}

/// The windows a press can reach, front to back, as
/// `agent_screen_model::open_menu` reads them: what a screenshot shows at a
/// point, and what is there now (`aimed_popup`, `aim_holds`).
pub(crate) fn reachable_listed() -> Option<Vec<agent_screen_model::open_menu::Listed>> {
    let menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::MainMenuWindowLevelKey,
    ));
    let status = i64::from(CGWindowLevelForKey(CGWindowLevelKey::StatusWindowLevelKey));
    cg::on_screen_hit_listed(menu, status)
}

/// Windows input can reach, front to back, without scanning off-screen
/// remote panels.
fn hits_on_screen() -> Vec<Hit> {
    let menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::MainMenuWindowLevelKey,
    ));
    let status = i64::from(CGWindowLevelForKey(CGWindowLevelKey::StatusWindowLevelKey));
    cg::on_screen_hit_candidates(menu, status)
        .into_iter()
        .map(|(target, layer, bounds)| Hit {
            host: target,
            target,
            bounds,
            layer,
            content: None,
        })
        .collect()
}

/// Short-lived cache of `cg::remote_panels()` keyed by the on-screen window
/// layout (`PanelKey`) with a 500 ms TTL so an out-of-process `.appex` swap
/// behind an unmoved host window refreshes too. Real-input checks bypass this
/// cache via [`hits_fresh`].
pub(super) const PANEL_CACHE_TTL: Duration = Duration::from_millis(500);

pub(super) type PanelCacheEntry = (Vec<PanelKey>, Instant, Vec<cg::WindowInfo>);

static PANEL_CACHE: parking_lot::Mutex<Option<PanelCacheEntry>> = parking_lot::Mutex::new(None);

pub(super) fn panel_keys(list: &[Hit]) -> Vec<PanelKey> {
    list.iter().map(|h| (h.host, h.layer, h.bounds)).collect()
}

pub(super) fn panel_cache_valid(entry: &PanelCacheEntry, key: &[PanelKey], now: Instant) -> bool {
    entry.0.as_slice() == key && now.saturating_duration_since(entry.1) < PANEL_CACHE_TTL
}

fn fresh_remote_panels(list: &[Hit]) -> Vec<cg::WindowInfo> {
    let key = panel_keys(list);
    let panels = cg::remote_panels();
    *PANEL_CACHE.lock() = Some((key, Instant::now(), panels.clone()));
    panels
}

fn cached_remote_panels(list: &[Hit]) -> Vec<cg::WindowInfo> {
    let key = panel_keys(list);
    let now = Instant::now();
    if let Some(entry) = PANEL_CACHE.lock().as_ref()
        && panel_cache_valid(entry, &key, now)
    {
        return entry.2.clone();
    }
    fresh_remote_panels(list)
}

/// Windows input can reach, front to back. The desktop is left out on
/// purpose: a click on Finder's desktop window counts as a wallpaper click,
/// and with "click wallpaper to reveal desktop" on (the default since macOS
/// 14) it slides every window on every display aside, the user's included.
pub(super) fn hits() -> Vec<Hit> {
    let mut list = hits_on_screen();
    let panels = cached_remote_panels(&list);
    let popup_menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::PopUpMenuWindowLevelKey,
    ));
    mark_panels(&mut list, &panels, popup_menu);
    list
}

#[cfg(test)]
pub(super) fn hit_list(
    on_screen: Vec<cg::WindowInfo>,
    panels: &[cg::WindowInfo],
    menu: i64,
    status: i64,
    popup_menu: i64,
    is_remote: impl Fn(i32) -> bool,
) -> Vec<Hit> {
    let mut list = reachable(on_screen, menu, status);
    mark_panels_using(&mut list, panels, popup_menu, is_remote);
    list
}

/// The on-screen windows a press can reach, front to back, each its own
/// target until `mark_panels`.
#[cfg(test)]
fn reachable(on_screen: Vec<cg::WindowInfo>, menu: i64, status: i64) -> Vec<Hit> {
    on_screen
        .into_iter()
        .filter(|w| {
            // From 1000 up are overlays that take no clicks, such as the
            // one screencapture spreads over every display while recording.
            (0..1000).contains(&w.layer)
                && w.layer != menu
                && w.layer != status
                && w.owner_name != "Window Server"
                && w.owner_name != "Dock"
        })
        .map(|w| Hit {
            host: w.target,
            target: w.target,
            bounds: w.bounds,
            layer: w.layer,
            content: None,
        })
        .collect()
}

/// An app's file panel is drawn by another process, behind an empty
/// window of the app's, and a popover's content (Finder's Share pop-up,
/// #306) inside the app's popover window: input sent to the app never
/// reaches it. Point each such hit at the process that draws it.
pub(super) fn mark_panels(list: &mut [Hit], panels: &[cg::WindowInfo], popup_menu: i64) {
    mark_panels_using(list, panels, popup_menu, cg::is_remote_view_service);
}

fn mark_panels_using(
    list: &mut [Hit],
    panels: &[cg::WindowInfo],
    popup_menu: i64,
    is_remote: impl Fn(i32) -> bool,
) {
    use agent_screen_model::remote_view::{self, Host};
    let remote: Vec<bool> = list.iter().map(|h| is_remote(h.target.pid)).collect();
    let hosts: Vec<Host> = list
        .iter()
        .map(|h| Host {
            frame: h.bounds,
            layer: h.layer,
            // An open menu keeps its own routing (#207).
            allow_inset: h.layer != popup_menu,
        })
        .collect();
    let views: Vec<(Rect, i64)> = panels.iter().map(|p| (p.bounds, p.layer)).collect();
    let fits = remote_view::assign(&hosts, &views, |h, v| {
        !remote[h] && panels[v].target.pid != list[h].target.pid
    });
    for (hit, fit) in list.iter_mut().zip(fits) {
        let Some((v, fit)) = fit else {
            continue;
        };
        let target = panels[v].target;
        if fit == remote_view::Fit::Inset {
            tracing::debug!(
                "input: popover {:?} drawn by remote view {target:?}",
                hit.host
            );
            hit.content = Some(views[v].0);
        }
        hit.target = target;
    }
}

/// Windows input can reach, front to back, reading `cg::remote_panels()` live
/// (bypassing `PANEL_CACHE`) for real-input planning and execution protection
/// checks so a replaced hosted view process can never slip past a cached PID.
pub(super) fn hits_fresh() -> Vec<Hit> {
    let mut list = hits_on_screen();
    let panels = cg::remote_panels();
    let popup_menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::PopUpMenuWindowLevelKey,
    ));
    mark_panels(&mut list, &panels, popup_menu);
    list
}

/// Whether an exact-fit remote-panel host candidate (`Fit::Exact`) is confirmed
/// NOT to be an AX-movable `AXWindow` in its host app's `AXWindows` (#694).
///
/// Fails open (`false`) when the AX probe timed out (`None`), missed an
/// element's window ID (`incomplete`), or read `QuickRole::Window` /
/// `QuickRole::Undescribed`, so a real document window whose frame and layer
/// coincide with an unrelated remote panel is never excluded.
fn is_unmovable_hosted_proxy(
    host_window_id: u32,
    quick: Option<&crate::mac::ax::QuickWindows>,
) -> bool {
    let Some(status) = quick else {
        return false;
    };
    if let Some(window) = status.windows.iter().find(|w| w.id == host_window_id) {
        return window.role == crate::mac::ax::QuickRole::Other;
    }
    !status.incomplete
}

/// On-screen host proxy window IDs backed by an exact-fit out-of-process
/// remote view (`Fit::Exact`, such as `NSOpenPanel` / `NSSavePanel` drawn by
/// `openAndSavePanelService.xpc`), whose host proxy Accessibility cannot move
/// (#694). Excludes `Fit::Inset` popovers/panes embedded in movable windows and
/// real `AXWindow` documents whose frame/layer coincide with a remote panel.
pub(crate) fn hosted_panel_host_ids() -> std::collections::HashSet<u32> {
    unmovable_hosts(
        hits()
            .into_iter()
            .filter(|h| h.target != h.host && h.content.is_none())
            .map(|h| h.host),
    )
}

static REORDERED: parking_lot::Mutex<Option<Instant>> = parking_lot::Mutex::new(None);

/// Agent Screen raised windows: a list of them read before now has the old
/// order.
pub(crate) fn note_reordered() {
    *REORDERED.lock() = Some(Instant::now());
}

pub(super) fn reordered_since(read: Instant) -> bool {
    REORDERED.lock().is_some_and(|at| at >= read)
}

/// The normal windows whose middle is in `area`, front to back, each with
/// the app it belongs to: a file panel another process draws is the asking
/// app's.
pub(crate) fn stacked_on(area: Rect) -> Vec<Stacked> {
    hits()
        .into_iter()
        .filter(|h| h.layer == 0 && area.contains(h.bounds.mid()))
        .map(Hit::stacked)
        .collect()
}

/// The window a press would reach, and where it sits.
pub(crate) struct Landing {
    pub window: Stacked,
    pub level: i64,
    pub menu: bool,
}

/// Where a press at `at` would land, from one look at the windows.
pub(crate) fn landing_at(at: (f64, f64)) -> Option<Landing> {
    let menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::PopUpMenuWindowLevelKey,
    ));
    topmost_hit_in(&hits(), at).map(|h| Landing {
        window: h.stacked(),
        level: h.layer,
        menu: h.layer == menu,
    })
}

/// Whether a process's windows are macOS's own; one that is no app macOS
/// knows counts too.
fn of_system(pid: i32) -> bool {
    use crate::mac::app::{bundle_id, executable_name};
    match (bundle_id(pid), executable_name(pid)) {
        (None, None) => true,
        (id, name) => agent_screen_model::alerts::is_system_window(
            id.as_deref(),
            name.as_deref().unwrap_or_default(),
        ),
    }
}

/// The windows among `hosts`, each at the frame and layer of a remote view,
/// that Accessibility says are no movable `AXWindow` of their app
/// (`is_unmovable_hosted_proxy`). Blocking: one Accessibility read for each
/// app.
pub(crate) fn unmovable_hosts(
    hosts: impl IntoIterator<Item = WindowTarget>,
) -> std::collections::HashSet<u32> {
    let mut probed = std::collections::HashMap::<i32, Option<crate::mac::ax::QuickWindows>>::new();
    hosts
        .into_iter()
        .filter(|host| {
            let status = probed
                .entry(host.pid)
                .or_insert_with(|| crate::mac::ax::windows_quick_status(host.pid));
            is_unmovable_hosted_proxy(host.window_id, status.as_ref())
        })
        .map(|host| host.window_id)
        .collect()
}

/// Every remote view window `(remote_id, host_id, bounds)` owned by `pid`:
/// paired host frames first, plus any unpaired off-screen remote panel windows
/// of `pid` (such as a Go-to-Folder sub-sheet, #696).
pub(super) fn remote_views_for(pid: i32, fresh: bool) -> Vec<(u32, u32, Rect)> {
    let mut list = hits_on_screen();
    let panels = if fresh {
        fresh_remote_panels(&list)
    } else {
        cached_remote_panels(&list)
    };
    let popup_menu = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::PopUpMenuWindowLevelKey,
    ));
    mark_panels(&mut list, &panels, popup_menu);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for hit in &list {
        if hit.target != hit.host && hit.target.pid == pid && seen.insert(hit.target.window_id) {
            out.push((hit.target.window_id, hit.host.window_id, hit.bounds));
        }
    }
    for panel in &panels {
        if panel.target.pid == pid && seen.insert(panel.target.window_id) {
            out.push((panel.target.window_id, panel.target.window_id, panel.bounds));
        }
    }
    out
}

/// Global bounds of an off-screen remote view window `window_id`, when known.
/// Refreshes the panel cache once if `window_id` is absent from the cached set.
pub(super) fn remote_view_bounds(window_id: u32) -> Option<Rect> {
    let list = hits_on_screen();
    let find = |panels: Vec<cg::WindowInfo>| {
        panels
            .into_iter()
            .find(|p| p.target.window_id == window_id)
            .map(|p| p.bounds)
    };
    find(cached_remote_panels(&list)).or_else(|| find(fresh_remote_panels(&list)))
}

pub(super) fn keys_on_display(
    list: &[Hit],
    within: Rect,
    focused: &Focus,
    known: Option<&[u32]>,
) -> Result<Option<Hit>, Lost> {
    choose_for_keys(list, within, focused, known, |host| {
        crate::mac::windows::recorded_owner(host.window_id)
            .is_some_and(|id| !within.intersects(&cg::display_bounds(id)))
            || cg::routing_window_bounds(host).is_some_and(|f| !within.intersects(&f))
    })
}

pub(super) fn choose_for_keys(
    list: &[Hit],
    within: Rect,
    focused: &Focus,
    known: Option<&[u32]>,
    off_display: impl FnOnce(WindowTarget) -> bool,
) -> Result<Option<Hit>, Lost> {
    let on = list
        .iter()
        .copied()
        .filter(|h| h.layer == 0 && within.contains(h.bounds.mid()));
    let cached = focused_hit(list, focused.target())
        .filter(|h| matches!(focused, Focus::Window(w) if h.host.pid == w.host.pid));
    let current = cached.filter(|h| within.intersects(&h.bounds));
    let opened = current.and_then(|c| {
        on.clone().find(|h| {
            h.host.pid == c.host.pid
                && known.is_some_and(|known| !known.contains(&h.host.window_id))
        })
    });
    let elsewhere = current.is_none()
        && (cached.is_some() || matches!(focused, Focus::Window(w) if off_display(w.host)));
    keys_fallback(
        focused,
        opened.or(current),
        elsewhere,
        on.map(|h| (h.host.pid, h)),
    )
}

pub(super) fn focused_hit(hits: &[Hit], focused: Option<WindowTarget>) -> Option<Hit> {
    let focused = focused?;
    let hit = hits
        .iter()
        .find(|h| h.host == focused || h.target == focused)?;
    Some(match hit.content {
        Some(_) if hit.target != focused => Hit {
            target: hit.host,
            content: None,
            ..*hit
        },
        _ => *hit,
    })
}

#[cfg(test)]
mod hosted_proxy_tests {
    use super::is_unmovable_hosted_proxy;
    use crate::mac::ax::{QuickRole, QuickWindow, QuickWindows};

    fn quick_window(id: u32, role: QuickRole) -> QuickWindow {
        QuickWindow {
            id,
            frame: None,
            described: role == QuickRole::Window,
            role,
        }
    }

    #[test]
    fn excludes_confirmed_absent_or_non_window_host_proxies_and_preserves_real_documents() {
        let complete_without_proxy = QuickWindows {
            windows: vec![quick_window(10, QuickRole::Window)],
            incomplete: false,
        };
        assert!(is_unmovable_hosted_proxy(99, Some(&complete_without_proxy)));
        assert!(!is_unmovable_hosted_proxy(
            10,
            Some(&complete_without_proxy)
        ));

        let non_window_sheet = QuickWindows {
            windows: vec![quick_window(99, QuickRole::Other)],
            incomplete: false,
        };
        assert!(is_unmovable_hosted_proxy(99, Some(&non_window_sheet)));

        let undescribed = QuickWindows {
            windows: vec![quick_window(99, QuickRole::Undescribed)],
            incomplete: false,
        };
        assert!(!is_unmovable_hosted_proxy(99, Some(&undescribed)));

        let incomplete = QuickWindows {
            windows: vec![quick_window(10, QuickRole::Window)],
            incomplete: true,
        };
        assert!(!is_unmovable_hosted_proxy(99, Some(&incomplete)));
        assert!(!is_unmovable_hosted_proxy(99, None));
    }
}
