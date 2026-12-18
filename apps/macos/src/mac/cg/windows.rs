use super::{active_displays, cf, display_bounds, rect, window_display_role};
use crate::model::{Rect, WindowTarget};
use crate::num::{buffer_len_u32, nonneg, own_pid};
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{
    CGWindowLevelForKey, CGWindowLevelKey, CGWindowListCopyWindowInfo, CGWindowListCreate,
    CGWindowListOption,
};

pub(crate) fn window_ids_of(pid: i32) -> Vec<u32> {
    let mut ids = Vec::new();
    list_raw(CGWindowListOption::OptionAll, 0, |owner, id, _, _, _| {
        if owner == pid {
            ids.push(id);
        }
    });
    ids.sort_unstable();
    ids
}

/// Ids of every window, hidden, minimized and on other Spaces included,
/// so one that only comes back into view isn't taken for new.
pub(crate) fn all_ids() -> std::collections::HashSet<u32> {
    window_ids(CGWindowListOption::OptionAll)
}

/// Ids of the on-screen windows, without their descriptions: a fraction of
/// the cost of `on_screen_windows`, for telling new windows from old.
pub(crate) fn on_screen_ids() -> std::collections::HashSet<u32> {
    window_ids(CGWindowListOption::OptionOnScreenOnly)
}

fn window_ids(option: CGWindowListOption) -> std::collections::HashSet<u32> {
    ordered_ids(option).into_iter().collect()
}

fn ordered_ids(option: CGWindowListOption) -> Vec<u32> {
    let Some(list) = CGWindowListCreate(option, 0) else {
        return Vec::new();
    };
    // SAFETY: `list` is a live CFArray that this function holds.
    let count = unsafe { cf::CFArrayGetCount(&list) };
    (0..count)
        .filter_map(|i| {
            // SAFETY: `i` is below the array's count, so it is in range. The array holds the CGWindowIDs themselves as
            // pointer-sized values, not CFNumber objects, so the value is read as an integer and never dereferenced.
            let raw = unsafe { cf::CFArrayGetValueAtIndex(&list, i) } as usize;
            u32::try_from(raw).ok()
        })
        .collect()
}

/// One entry of WindowServer's on-screen window list.
#[derive(Clone, Debug)]
pub(crate) struct WindowInfo {
    pub target: WindowTarget,
    pub owner_name: String,
    pub title: String,
    /// Global bounds, top-left origin, points.
    pub bounds: Rect,
    pub layer: i64,
}

/// On-screen windows of other processes, front to back, desktop elements left out.
pub(crate) fn on_screen_windows() -> Vec<WindowInfo> {
    window_list(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements)
}

/// On-screen windows of other processes that `keep` takes by pid, layer
/// and bounds, front to back, desktop elements left out. Nothing else of
/// the others is read.
pub(crate) fn on_screen_where(keep: impl Fn(i32, i64, Rect) -> bool) -> Vec<WindowInfo> {
    window_list_where(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        keep,
    )
}

/// Ids of on-screen windows of other processes that `keep` takes by pid,
/// layer and bounds, desktop elements left out. Reads no strings or alpha.
pub(crate) fn on_screen_ids_where(keep: impl Fn(i32, i64, Rect) -> bool) -> Vec<u32> {
    let me = own_pid();
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window_id, layer, bounds, _| {
            if pid != me && keep(pid, layer, bounds) {
                out.push(window_id);
            }
        },
    );
    out
}

/// On-screen windows of other processes, front to back, with their owner,
/// level, alpha and bounds, desktop elements left out: what
/// `agent_screen_model::open_menu` and `popup_hold` tell pop-ups from.
pub(crate) fn on_screen_listed() -> Vec<agent_screen_model::open_menu::Listed> {
    let me = own_pid();
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if pid != me {
                let alpha = alpha_of(info);
                out.push(agent_screen_model::open_menu::Listed {
                    window,
                    pid,
                    layer,
                    alpha,
                    bounds,
                });
            }
        },
    );
    out
}

/// Ids of the windows `on_screen_listed` reads, front to back, and those of
/// Agent Screen's own among them, without their descriptions: a fraction
/// of its cost, for looking often (`popups`).
pub(crate) fn on_screen_ids_ordered() -> Vec<u32> {
    ordered_ids(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements)
}

/// Window `window` alone, as `on_screen_listed` reads one, on screen or
/// not, Agent Screen's own included. None when WindowServer's lookup by
/// id has no such window, as a closed one.
pub(crate) fn listed(window: u32) -> Option<agent_screen_model::open_menu::Listed> {
    let mut out = None;
    list_raw(
        CGWindowListOption::OptionIncludingWindow,
        window,
        |pid, id, layer, bounds, info| {
            if id == window {
                let alpha = alpha_of(info);
                out = Some(agent_screen_model::open_menu::Listed {
                    window,
                    pid,
                    layer,
                    alpha,
                    bounds,
                });
            }
        },
    );
    out
}

/// On-screen windows input can reach, front to back, without reading window
/// titles. Filters by layer, alpha and owner before allocating anything.
pub(crate) fn on_screen_hit_candidates(menu: i64, status: i64) -> Vec<(WindowTarget, i64, Rect)> {
    on_screen_hit_listed(menu, status)
        .into_iter()
        .map(|w| {
            let target = WindowTarget {
                pid: w.pid,
                window_id: w.window,
            };
            (target, w.layer, w.bounds)
        })
        .collect()
}

/// The same windows, the ones a press can reach, front to back, with their
/// alpha: what a screenshot shows at a point, for
/// `agent_screen_model::open_menu::aimed_popup`.
pub(crate) fn on_screen_hit_listed(
    menu: i64,
    status: i64,
) -> Vec<agent_screen_model::open_menu::Listed> {
    let me = own_pid();
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if pid == me || !(0..1000).contains(&layer) || layer == menu || layer == status {
                return;
            }
            let alpha = alpha_of(info);
            if alpha <= 0.0 {
                return;
            }
            let owner = owner_of(info);
            if owner == "Window Server" || owner == "Dock" {
                return;
            }
            out.push(agent_screen_model::open_menu::Listed {
                window,
                pid,
                layer,
                alpha,
                bounds,
            });
        },
    );
    out
}

/// Result of hit-testing a point on a physical User Display, including
/// Agent Screen's own interactive windows, menu bar status items (layer 25),
/// Dock, and Window Server's menu bar strip so direct input can never click
/// through protected items or Agent Screen's own authorization UI.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UserDisplayHit {
    pub target: WindowTarget,
    pub is_self_ui: bool,
    /// `false` when the topmost hit is system chrome (such as Window Server's
    /// layer 24/25 menu bar strip) whose receiving app cannot be verified from
    /// `CGWindowList` alone.
    pub owner_known: bool,
}

/// Topmost on-screen interactive window at global point `at` on a physical
/// User Display. Includes normal windows, popups, panels, Dock, and status
/// items (`0..1000`) as well as Agent Screen's own interactive windows
/// (excluding the click-through Red Glow at `BORDER_LEVEL` and the 1×1
/// transparent anchor).
pub(crate) fn user_display_hit_at(at: (f64, f64)) -> Option<UserDisplayHit> {
    hit_at(at, false)
}

/// Whether one of Agent Screen's own interactive windows is on top at
/// `at`, as `user_display_hit_at` finds it, except that another app's
/// window at the dragging level doesn't hide it: a drag image passes
/// clicks through, as `DragSight` reads it, so one floating over Settings
/// or a Help Card mustn't make the point look like the app's own.
pub(crate) fn own_ui_at(at: (f64, f64)) -> bool {
    hit_at(at, true).is_some_and(|hit| hit.is_self_ui)
}

fn hit_at(at: (f64, f64), skip_drag_images: bool) -> Option<UserDisplayHit> {
    let me = own_pid();
    let border = crate::mac::native::BORDER_LEVEL as i64;
    let dragging = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::DraggingWindowLevelKey,
    ));
    let mut hit = None;
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if hit.is_some() || !bounds.contains(at) {
                return;
            }
            let alpha = alpha_of(info);
            if alpha <= 0.0 {
                return;
            }
            if skip_drag_images && pid != me && layer == dragging {
                return;
            }
            if pid == me {
                if layer < 0 || layer == border || (bounds.width <= 1.0 && bounds.height <= 1.0) {
                    return;
                }
                hit = Some(UserDisplayHit {
                    target: WindowTarget {
                        pid,
                        window_id: window,
                    },
                    is_self_ui: true,
                    owner_known: true,
                });
                return;
            }
            if !(0..1000).contains(&layer) {
                return;
            }
            let owner = owner_of(info);
            if owner == "Window Server" {
                // Window Server owns the interactive menu bar strip (layer 24+)
                // whose actual receiving app cannot be inferred from the window
                // list alone. Ignore lower compositing surfaces (< 24).
                if layer < 24 {
                    return;
                }
                hit = Some(UserDisplayHit {
                    target: WindowTarget {
                        pid,
                        window_id: window,
                    },
                    is_self_ui: false,
                    owner_known: false,
                });
                return;
            }
            hit = Some(UserDisplayHit {
                target: WindowTarget {
                    pid,
                    window_id: window,
                },
                is_self_ui: false,
                owner_known: true,
            });
        },
    );
    hit
}

/// Every normal window of other processes, hidden, minimized and on other
/// Spaces included.
pub(crate) fn all_windows() -> Vec<WindowInfo> {
    // Each app also owns a 30-point menu bar strip on every display.
    window_list_where(ALL_BUT_DESKTOP, 0, |_, layer, b| {
        layer == 0 && b.width > 40.0 && b.height > 40.0
    })
}

/// Every window of `pid`, at any level and any size, on screen or not.
pub(crate) fn windows_of(pid: i32) -> Vec<WindowInfo> {
    window_list_where(CGWindowListOption::OptionAll, 0, |p, _, _| p == pid)
}

/// Every window, on screen or not, desktop elements left out. WindowServer
/// keeps a "Display N Backstop" window at desktop level for every display
/// connected since login, Agent Displays included, so on a Mac that made
/// many displays they are half the full list. An app's windows sit at level
/// 0 and up, and none of them is a desktop element.
pub(in crate::mac) const ALL_BUT_DESKTOP: CGWindowListOption = CGWindowListOption(
    CGWindowListOption::OptionAll.0 | CGWindowListOption::ExcludeDesktopElements.0,
);

/// Windows that draw another app's panel out of process, as the file Open
/// and Save panels do. The app owns an empty window in front; WindowServer
/// sends input to this one, which it lists as off screen, at the same
/// place.
pub(crate) fn remote_panels() -> Vec<WindowInfo> {
    remote_panels_in(ALL_BUT_DESKTOP)
}

/// `remote_panels` from the list `options` asks for.
pub(in crate::mac) fn remote_panels_in(options: CGWindowListOption) -> Vec<WindowInfo> {
    // The full list runs to a couple of thousand windows: the pid, layer and
    // size sort out all but a few before anything else is read.
    window_list_where(options, 0, |pid, layer, b| {
        // Normal windows, and modal panels at their own level, as Firefox's.
        (0..1000).contains(&layer)
            && b.width > 100.0
            && b.height > 100.0
            && is_remote_view_service(pid)
    })
}

fn is_remote_service_path(path: &str) -> bool {
    path.contains(".xpc/Contents/MacOS/") || path.contains(".appex/Contents/MacOS/")
}

/// Whether a process runs from an XPC or `ExtensionKit` (`.appex`) remote view
/// bundle, such as `openAndSavePanelService.xpc` or System Settings panes like
/// `TimeMachineSettings.appex` (#205, #207). A process's path stays for its
/// life, so each answer is kept while the pid lives on.
pub(crate) fn is_remote_view_service(pid: i32) -> bool {
    use parking_lot::Mutex;
    use std::collections::HashMap;
    static KNOWN: Mutex<Option<HashMap<i32, bool>>> = Mutex::new(None);
    let mut known = KNOWN.lock();
    let known = known.get_or_insert_with(HashMap::new);
    if let Some(&remote) = known.get(&pid) {
        return remote;
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `path` is writable for the `buffersize` bytes passed; the call writes at most that many and returns how many, or 0 or less on failure.
    let n =
        unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), buffer_len_u32(path.len())) };
    let Some(n) = nonneg(n).filter(|&n| n > 0) else {
        // Gone, or not ours to read: ask again next time.
        return false;
    };
    let remote = is_remote_service_path(&String::from_utf8_lossy(&path[..n]));
    // A reused pid is a new process: forget the lot now and then.
    if known.len() > 4096 {
        known.clear();
    }
    known.insert(pid, remote);
    remote
}

/// The owner pid and global bounds of those of `ids` that exist, on screen
/// or not, from one read of the window list.
pub(crate) fn window_frames(ids: &[u32]) -> std::collections::HashMap<u32, (i32, Rect)> {
    let mut frames = std::collections::HashMap::new();
    list_raw(ALL_BUT_DESKTOP, 0, |pid, window_id, _, bounds, _| {
        // An entry without readable bounds is no frame (`usable_frame`).
        if ids.contains(&window_id)
            && let Some(bounds) = agent_screen_model::stranding::usable_frame(bounds)
        {
            frames.insert(window_id, (pid, bounds));
        }
    });
    frames
}

/// A window's global bounds, while it exists.
pub(crate) fn window_bounds(window_id: u32) -> Option<Rect> {
    window_bounds_using(window_id, None, |options, relative| {
        window_list_where(options, relative, |_, _, _| true)
    })
}

/// Bounds for stamping input. A remote panel may be absent from a targeted
/// lookup while the full window list still has its current frame. Check
/// both owner and id; never substitute the host's frame or a cached frame.
pub(crate) fn routing_window_bounds(target: WindowTarget) -> Option<Rect> {
    window_bounds_using(target.window_id, Some(target.pid), |options, relative| {
        window_list_where(options, relative, |pid, _, _| pid == target.pid)
    })
}

/// `pid`'s windows in the list `options` asks for, as
/// `routing_window_bounds` reads them, for the scan benchmark.
#[cfg(test)]
pub(in crate::mac) fn windows_listed(
    options: CGWindowListOption,
    relative: u32,
    pid: i32,
) -> Vec<WindowInfo> {
    window_list_where(options, relative, |p, _, _| p == pid)
}

pub(in crate::mac) fn window_bounds_using(
    window_id: u32,
    owner: Option<i32>,
    mut query: impl FnMut(CGWindowListOption, u32) -> Vec<WindowInfo>,
) -> Option<Rect> {
    let matches = |w: &WindowInfo| {
        w.target.window_id == window_id && owner.is_none_or(|pid| pid == w.target.pid)
    };
    query(CGWindowListOption::OptionIncludingWindow, window_id)
        .into_iter()
        .find(matches)
        .map(|w| w.bounds)
        .or_else(|| {
            owner?;
            query(ALL_BUT_DESKTOP, 0)
                .into_iter()
                .find(matches)
                .map(|w| w.bounds)
        })
}

struct AboveScan<'a> {
    window: u32,
    at: (f64, f64),
    me: i32,
    border_level: i64,
    popup_level: i64,
    agent_screens: &'a [Rect],
    bounds: Option<Rect>,
    covered: bool,
    menu: bool,
    occluders: Vec<Rect>,
}

impl<'a> AboveScan<'a> {
    fn new(window: u32, at: (f64, f64), me: i32, agent_screens: &'a [Rect]) -> Self {
        Self {
            window,
            at,
            me,
            border_level: crate::mac::native::BORDER_LEVEL as i64,
            popup_level: crate::mac::native::LEVEL_POP_UP_MENU as i64,
            agent_screens,
            bounds: None,
            covered: false,
            menu: false,
            occluders: Vec::new(),
        }
    }

    fn visit(&mut self, pid: i32, id: u32, layer: i64, b: Rect, alpha: impl FnOnce() -> f64) {
        if id == self.window {
            self.bounds = Some(b);
            return;
        }
        // Desktop elements sit below normal windows; Agent Screen's Red Glow
        // lets every click through, and the Input Bar just above it is no
        // window of the user's.
        if layer < 0 || (pid == self.me && layer >= self.border_level) {
            return;
        }
        if alpha() <= 0.0 {
            return;
        }
        let on_agent = self.agent_screens.iter().any(|s| s.contains(b.mid()));
        if layer == self.popup_level && !on_agent {
            self.menu = true;
        }
        self.covered |= b.contains(self.at);
        if !on_agent && b.width > 0.0 && b.height > 0.0 {
            self.occluders.push(b);
        }
    }

    fn finish(mut self) -> Option<(Rect, bool, bool, Vec<Rect>)> {
        let bounds = self.bounds?;
        self.occluders.retain(|r| r.intersects(&bounds));
        Some((bounds, self.covered, self.menu, self.occluders))
    }
}

/// What a press at `at`, in global top-left points, meets on `window`, plus
/// the rects of visible windows above `window` on the user's screens that
/// intersect `window`'s bounds: None when `window` is not on screen, else
/// `(viewer_bounds, covered_at_point, menu_open_on_user_screen, occluders)`.
/// Excludes desktop elements, Red Glow / `BORDER_LEVEL`, transparent windows,
/// and windows on Agent Displays. Any thread; one window list call.
pub(crate) fn above_with_occluders(
    window: u32,
    at: (f64, f64),
) -> Option<(Rect, bool, bool, Vec<Rect>)> {
    let agent_screens: Vec<Rect> = active_displays()
        .into_iter()
        .filter(|&id| window_display_role(id) == crate::model::DisplayRole::Agent)
        .map(display_bounds)
        .collect();
    let mut scan = AboveScan::new(window, at, own_pid(), &agent_screens);
    list_raw(
        CGWindowListOption::OptionOnScreenAboveWindow | CGWindowListOption::OptionIncludingWindow,
        window,
        |pid, id, layer, b, info| scan.visit(pid, id, layer, b, || alpha_of(info)),
    );
    scan.finish()
}

/// What a press at `at`, in global top-left points, meets on `window`:
/// None when the window is not on screen, else its bounds, whether a
/// visible window above it covers the point, and whether a menu is open
/// above it on the user's screens. A menu on an Agent Display, which the
/// window may show, doesn't count. Any thread; one window list call.
pub(crate) fn above(window: u32, at: (f64, f64)) -> Option<(Rect, bool, bool)> {
    let (bounds, covered, menu, _) = above_with_occluders(window, at)?;
    Some((bounds, covered, menu))
}

fn window_list(options: CGWindowListOption) -> Vec<WindowInfo> {
    window_list_where(options, 0, |_, _, _| true)
}

/// Id, layer and bounds of every on-screen window, this app's included.
pub(crate) fn on_screen_frames() -> Vec<(u32, i64, Rect)> {
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |_, window_id, layer, bounds, _| out.push((window_id, layer, bounds)),
    );
    out
}

/// Id, layer and bounds of every on-screen window, including desktop elements
/// (wallpaper) and this app's windows. Matches `on_screen_ids()`'s window set
/// in a single WindowServer call.
pub(crate) fn on_screen_frames_with_desktop() -> Vec<(u32, i64, Rect)> {
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly,
        0,
        |_, window_id, layer, bounds, _| out.push((window_id, layer, bounds)),
    );
    out
}

/// Pid, layer and bounds of a single on-screen window (`OptionOnScreenOnly`),
/// without allocating a vector or reading owner/title strings.
pub(crate) fn on_screen_window_frame(target_id: u32) -> Option<(i32, i64, Rect)> {
    let mut found = None;
    list_raw(
        CGWindowListOption::OptionOnScreenOnly,
        0,
        |pid, window_id, layer, bounds, _| {
            if found.is_none() && window_id == target_id {
                found = Some((pid, layer, bounds));
            }
        },
    );
    found
}

/// The window list, read straight from CoreFoundation with the framework's
/// own keys: nothing is allocated for a window `keep` turns down, given its
/// pid, layer and bounds. This app's own windows are left out.
fn window_list_where(
    options: CGWindowListOption,
    relative: u32,
    keep: impl Fn(i32, i64, Rect) -> bool,
) -> Vec<WindowInfo> {
    let me = own_pid();
    let mut out = Vec::new();
    list_raw(options, relative, |pid, window_id, layer, bounds, info| {
        if pid == me || !keep(pid, layer, bounds) {
            return;
        }
        out.push(WindowInfo {
            target: WindowTarget { pid, window_id },
            owner_name: owner_of(info),
            title: title_of(info),
            bounds,
            layer,
        });
    });
    out
}

/// Each window's pid, id, layer and bounds, and its description for more.
fn list_raw(
    options: CGWindowListOption,
    relative: u32,
    mut each: impl FnMut(i32, u32, i64, Rect, cf::Ref),
) {
    let Some(list) = CGWindowListCopyWindowInfo(options, relative) else {
        return;
    };
    // SAFETY: `list` is a live CFArray that this function holds.
    let count = unsafe { cf::CFArrayGetCount(&list) };
    for i in 0..count {
        // SAFETY: `i` is below the array's count, so it is in range. Each entry is a CFDictionary borrowed from `list`,
        // which this function keeps alive past every use of `info` in the iteration.
        let info = unsafe { cf::CFArrayGetValueAtIndex(&list, i) };
        let Some((pid, window_id, layer, bounds)) = entry(info) else {
            continue;
        };
        each(pid, window_id, layer, bounds, info);
    }
}

fn entry(info: cf::Ref) -> Option<(i32, u32, i64, Rect)> {
    // SAFETY: `info` is a live window-info CFDictionary, as `list_raw` lends it, and the keys are CoreGraphics constants.
    let (pid, window_id, layer, dict) = unsafe {
        (
            cf::int(info, cf::kCGWindowOwnerPID),
            cf::int(info, cf::kCGWindowNumber),
            cf::int(info, cf::kCGWindowLayer).unwrap_or(0),
            cf::CFDictionaryGetValue(info, cf::kCGWindowBounds),
        )
    };
    let pid = i32::try_from(pid?).ok()?;
    let window_id = u32::try_from(window_id?).ok()?;
    let mut r = CGRect::default();
    if !dict.is_null() {
        // SAFETY: `dict` is non-null and borrowed from `info`; `r` is a live `CGRect` the call fills in, and stays zeroed if `dict` is no rect.
        unsafe { cf::CGRectMakeWithDictionaryRepresentation(dict, &raw mut r) };
    }
    Some((pid, window_id, layer, rect(r)))
}

fn alpha_of(info: cf::Ref) -> f64 {
    // SAFETY: only called with a window-info dictionary `list_raw` lends its callback, which stays alive for the call; the key is a CG constant.
    unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0)
}

fn owner_of(info: cf::Ref) -> String {
    // SAFETY: only called with a window-info dictionary `list_raw` lends its callback, which stays alive for the call; the key is a CG constant.
    unsafe { cf::string(info, cf::kCGWindowOwnerName) }
}

fn title_of(info: cf::Ref) -> String {
    // SAFETY: only called with a window-info dictionary `list_raw` lends its callback, which stays alive for the call; the key is a CG constant.
    unsafe { cf::string(info, cf::kCGWindowName) }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn remote_service_paths_cover_xpc_and_extensionkit_bundles() {
    assert!(is_remote_service_path(
        "/System/Library/Frameworks/AppKit.framework/Versions/C/XPCServices/openAndSavePanelService.xpc/Contents/MacOS/openAndSavePanelService"
    ));
    assert!(is_remote_service_path(
        "/System/Library/ExtensionKit/Extensions/TimeMachineSettings.appex/Contents/MacOS/TimeMachineSettings"
    ));
    assert!(!is_remote_service_path(
        "/System/Applications/System Settings.app/Contents/MacOS/System Settings"
    ));
}

#[cfg(test)]
mod above_tests {
    use super::*;

    #[test]
    fn above_scan_collects_intersecting_user_occluders_and_excludes_noise() {
        let viewer_id = 77;
        let viewer = Rect::new(100.0, 100.0, 400.0, 300.0);
        let agent_screen = Rect::new(2000.0, 0.0, 1280.0, 800.0);
        let me = 500;
        let border = crate::mac::native::BORDER_LEVEL as i64;
        let popup = crate::mac::native::LEVEL_POP_UP_MENU as i64;

        let overlapping = Rect::new(250.0, 150.0, 200.0, 120.0);
        let disjoint = Rect::new(600.0, 100.0, 150.0, 150.0);
        let on_agent = Rect::new(2100.0, 100.0, 300.0, 200.0);
        let menu_on_user = Rect::new(120.0, 120.0, 100.0, 80.0);
        let menu_on_agent = Rect::new(2200.0, 100.0, 100.0, 80.0);

        let agent_screens = [agent_screen];
        let mut scan = AboveScan::new(viewer_id, (260.0, 160.0), me, &agent_screens);
        // Front-to-back: all windows above `viewer_id` arrive before `viewer_id`.
        scan.visit(me, 1, border, viewer, || 1.0); // Red Glow: ignored
        scan.visit(me, 2, border + 1, viewer, || 1.0); // Input Bar: ignored
        scan.visit(10, 3, -2_147_483_623, viewer, || 1.0); // Desktop: ignored
        scan.visit(10, 4, 0, overlapping, || 0.0); // Transparent: ignored
        scan.visit(11, 5, 0, on_agent, || 1.0); // Agent Display window: ignored
        scan.visit(11, 6, popup, menu_on_agent, || 1.0); // Agent Display menu: ignored
        scan.visit(12, 7, 0, disjoint, || 1.0); // User window off Viewer: filtered out
        scan.visit(13, 8, 0, overlapping, || 1.0); // Visible occluder covering `at`
        scan.visit(14, 9, popup, menu_on_user, || 1.0); // User screen popup menu
        scan.visit(me, viewer_id, 3, viewer, || 1.0); // Viewer itself

        let (bounds, covered, menu, occluders) = scan.finish().unwrap();
        assert_eq!(bounds, viewer);
        assert!(covered);
        assert!(menu);
        assert_eq!(occluders, vec![overlapping, menu_on_user]);
    }

    #[test]
    fn above_scan_returns_none_when_viewer_is_not_on_screen() {
        let mut scan = AboveScan::new(77, (150.0, 150.0), 500, &[]);
        scan.visit(10, 1, 0, Rect::new(0.0, 0.0, 500.0, 500.0), || 1.0);
        assert!(scan.finish().is_none());
    }

    #[test]
    fn above_scan_ignores_agent_display_popup_for_menu_flag() {
        let viewer_id = 77;
        let viewer = Rect::new(100.0, 100.0, 400.0, 300.0);
        let agent_screen = Rect::new(2000.0, 0.0, 1280.0, 800.0);
        let popup = crate::mac::native::LEVEL_POP_UP_MENU as i64;

        let agent_screens = [agent_screen];
        let mut scan = AboveScan::new(viewer_id, (150.0, 150.0), 500, &agent_screens);
        scan.visit(11, 6, popup, Rect::new(2100.0, 50.0, 120.0, 80.0), || 1.0);
        scan.visit(500, viewer_id, 3, viewer, || 1.0);

        let (bounds, covered, menu, occluders) = scan.finish().unwrap();
        assert_eq!(bounds, viewer);
        assert!(!covered);
        assert!(!menu);
        assert!(occluders.is_empty());
    }
}
