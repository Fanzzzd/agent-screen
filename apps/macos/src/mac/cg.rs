//! CoreGraphics lookups: displays and the on-screen window list.

use crate::model::{DisplayId, Rect, WindowTarget};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{
    CGDisplayBounds, CGGetActiveDisplayList, CGMainDisplayID, CGWindowLevelForKey,
    CGWindowLevelKey, CGWindowListCopyWindowInfo, CGWindowListCreate, CGWindowListOption,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

pub fn rect(r: CGRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

unsafe extern "C" {
    fn CGDisplayVendorNumber(display: u32) -> u32;
    fn CGDisplaySerialNumber(display: u32) -> u32;
    fn CGDisplayModelNumber(display: u32) -> u32;
    fn CGDisplayUnitNumber(display: u32) -> u32;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsInMirrorSet(display: u32) -> u32;
    fn CGDisplayMirrorsDisplay(display: u32) -> u32;
    fn CGDisplayRegisterReconfigurationCallback(
        callback: extern "C" fn(u32, u32, *mut std::ffi::c_void),
        user_info: *mut std::ffi::c_void,
    ) -> i32;
}

/// When a display last began or finished changing, in ms since `SINCE`.
static CHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Packed display reconfiguration state: bits `1..64` hold a monotonic
/// generation counter, and bit `0` holds whether `kCGDisplayBeginConfigurationFlag`
/// is active without a matching completion yet. Packed into one `AtomicU64` so
/// readers observe both fields as one atomic snapshot.
static DISPLAY_STATE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SINCE: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

/// `kCGDisplayBeginConfigurationFlag` from CoreGraphics.
const DISPLAY_BEGIN_CONFIGURATION_FLAG: u32 = 1 << 0;

/// Atomic snapshot of CoreGraphics display-reconfiguration progress.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DisplayChangeState {
    pub generation: u64,
    pub reconfiguring: bool,
}

fn pack_display_state(generation: u64, reconfiguring: bool) -> u64 {
    (generation << 1) | u64::from(reconfiguring)
}

fn unpack_display_state(raw: u64) -> DisplayChangeState {
    DisplayChangeState {
        generation: raw >> 1,
        reconfiguring: (raw & 1) != 0,
    }
}

extern "C" fn display_changed(_: u32, flags: u32, _: *mut std::ffi::c_void) {
    let now = SINCE.elapsed().as_millis() as u64;
    CHANGED.store(now.max(1), std::sync::atomic::Ordering::Relaxed);
    let begin = (flags & DISPLAY_BEGIN_CONFIGURATION_FLAG) != 0;
    let prev = DISPLAY_STATE
        .fetch_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |raw| Some(pack_display_state((raw >> 1).wrapping_add(1), begin)),
        )
        .unwrap_or(0);
    let next = DisplayChangeState {
        generation: (prev >> 1).wrapping_add(1),
        reconfiguring: begin,
    };
    super::cursor_guard::notify_displays_changed(next);
}

/// Atomic snapshot of the display-reconfiguration generation and active flag.
pub fn display_change_state() -> DisplayChangeState {
    unpack_display_state(DISPLAY_STATE.load(std::sync::atomic::Ordering::SeqCst))
}

/// Clear a stuck `reconfiguring` bit if CoreGraphics never delivered a
/// completion callback for `expected_generation`. Advances the generation and
/// clears the bit only if the packed state still matches
/// `(expected_generation, true)`, so a newer callback is never clobbered.
pub fn clear_stale_reconfiguring(expected_generation: u64) -> bool {
    let expected = pack_display_state(expected_generation, true);
    let next = pack_display_state(expected_generation.wrapping_add(1), false);
    DISPLAY_STATE
        .compare_exchange(
            expected,
            next,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_ok()
}

#[cfg(test)]
mod display_state_tests {
    use super::*;

    #[test]
    fn clear_stale_reconfiguring_only_advances_matching_stuck_generation() {
        let g = 100_u64;
        DISPLAY_STATE.store(
            pack_display_state(g, true),
            std::sync::atomic::Ordering::SeqCst,
        );
        // Mismatched generation does not clear the stuck bit.
        assert!(!clear_stale_reconfiguring(g - 1));
        assert_eq!(
            display_change_state(),
            DisplayChangeState {
                generation: g,
                reconfiguring: true
            }
        );
        // Matching generation clears reconfiguring and advances generation.
        assert!(clear_stale_reconfiguring(g));
        assert_eq!(
            display_change_state(),
            DisplayChangeState {
                generation: g + 1,
                reconfiguring: false
            }
        );
        // Already clear: second call is a no-op.
        assert!(!clear_stale_reconfiguring(g + 1));
    }
}

/// Start noting display changes, once. Call on the main thread, whose run
/// loop delivers them.
pub fn watch_display_changes() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = *SINCE;
        unsafe { CGDisplayRegisterReconfigurationCallback(display_changed, std::ptr::null_mut()) };
    });
}

/// Whether a display began or finished changing within `span`. Meanwhile
/// display bounds and the window list disagree: a display has moved and
/// its windows not yet, or the other way round.
pub fn displays_changed_within(span: std::time::Duration) -> bool {
    let at = CHANGED.load(std::sync::atomic::Ordering::Relaxed);
    at != 0 && SINCE.elapsed().as_millis() as u64 <= at + span.as_millis() as u64
}

/// When displays last began or finished changing: a stamp that differs
/// from an earlier one means a change came in between. 0 before any.
pub fn display_change_stamp() -> u64 {
    CHANGED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The display's unit number, which ScreenCaptureKit tells displays apart by.
pub fn unit_number(id: DisplayId) -> u32 {
    unsafe { CGDisplayUnitNumber(id) }
}

/// Another online display with the same unit number as `id`, the closet
/// included. ScreenCaptureKit tells displays apart by unit number: streams
/// and screenshots of either show the same one, maybe the other's.
/// WindowServer can hand a new virtual display a unit that AeroSpace's
/// closet already has.
pub fn unit_twin(id: DisplayId) -> Option<DisplayId> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    unsafe { CGGetOnlineDisplayList(32, ids.as_mut_ptr(), &mut count) };
    let unit = unsafe { CGDisplayUnitNumber(id) };
    ids[..count as usize]
        .iter()
        .copied()
        .find(|&other| other != id && unsafe { CGDisplayUnitNumber(other) } == unit)
}

/// Whether display `id` is in a mirror set: it mirrors another display,
/// or another mirrors it.
pub fn in_mirror_set(id: DisplayId) -> bool {
    unsafe { CGDisplayIsInMirrorSet(id) != 0 }
}

/// The display `id` mirrors, None when it mirrors none (it may be the
/// master of a mirror set).
pub fn mirrors(id: DisplayId) -> Option<DisplayId> {
    let master = unsafe { CGDisplayMirrorsDisplay(id) };
    (master != 0).then_some(master)
}

/// Whether `id` is among the online displays.
pub fn is_online(id: DisplayId) -> bool {
    online().contains(&id)
}

/// The online displays, the closet included.
pub fn online() -> Vec<DisplayId> {
    let mut ids = [0u32; 64];
    let mut count = 0u32;
    unsafe { CGGetOnlineDisplayList(64, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize].to_vec()
}

/// Whether a display is one of Agent Screen's, from this app or another.
pub fn is_agent_screen(id: DisplayId) -> bool {
    unsafe { CGDisplayVendorNumber(id) == 0x5353 }
}

/// Ownership classification only. Layout, capture and the independent e2e
/// watcher keep using the actual hardware identity.
pub fn window_display_role(id: DisplayId) -> crate::model::DisplayRole {
    #[cfg(debug_assertions)]
    let simulated_user = DEBUG_USER_STAGE
        .lock()
        .unwrap()
        .is_some_and(|(stage, _)| stage == id);
    #[cfg(not(debug_assertions))]
    let simulated_user = false;
    unsafe {
        crate::model::DisplayRole::from_hardware(
            CGDisplayVendorNumber(id),
            CGDisplayModelNumber(id),
            simulated_user,
        )
    }
}

#[cfg(debug_assertions)]
static DEBUG_USER_STAGE: std::sync::Mutex<Option<(DisplayId, u64)>> = std::sync::Mutex::new(None);

#[cfg(debug_assertions)]
pub fn debug_user_stage(id: DisplayId, connection: u64) {
    *DEBUG_USER_STAGE.lock().unwrap() = Some((id, connection));
}

/// The user stand-in stage scripts set with `userStage`, if any.
#[cfg(debug_assertions)]
pub fn user_stage() -> Option<DisplayId> {
    DEBUG_USER_STAGE.lock().unwrap().map(|(id, _)| id)
}

#[cfg(debug_assertions)]
pub fn clear_user_stage(id: DisplayId) {
    let mut stage = DEBUG_USER_STAGE.lock().unwrap();
    if stage.is_some_and(|(held, _)| held == id) {
        *stage = None;
    }
}

#[cfg(debug_assertions)]
pub fn clear_user_stage_connection(connection: u64) {
    let mut stage = DEBUG_USER_STAGE.lock().unwrap();
    if stage.is_some_and(|(_, owner)| owner == connection) {
        *stage = None;
    }
}

/// Whether a display is AeroSpace's closet, where it keeps the windows of
/// invisible workspaces. Nobody looks at it: Agent Screen treats it as if it
/// weren't there.
/// A display's serial number: Agent Screen numbers its own in the order it
/// makes them.
pub fn serial(id: DisplayId) -> u32 {
    unsafe { CGDisplaySerialNumber(id) }
}

/// A display's vendor and model numbers, as its EDID or virtual display
/// descriptor gives them.
pub fn vendor_model(id: DisplayId) -> (u32, u32) {
    unsafe { (CGDisplayVendorNumber(id), CGDisplayModelNumber(id)) }
}

/// Whether a display is the Mac's own built-in panel.
pub fn is_builtin(id: DisplayId) -> bool {
    objc2_core_graphics::CGDisplayIsBuiltin(id)
}

pub fn is_closet(id: DisplayId) -> bool {
    unsafe { CGDisplayVendorNumber(id) == 0x4145 && CGDisplayModelNumber(id) == 1 }
}

/// A display's size in pixels, None when it isn't online.
pub fn pixel_size(id: DisplayId) -> Option<(u32, u32)> {
    let size = unsafe { (CGDisplayPixelsWide(id), CGDisplayPixelsHigh(id)) };
    (size.0 > 0 && size.1 > 0).then_some((size.0 as u32, size.1 as u32))
}

pub fn display_bounds(id: DisplayId) -> Rect {
    rect(CGDisplayBounds(id))
}

pub fn main_display() -> DisplayId {
    CGMainDisplayID()
}

/// Whether one of the user's own displays is awake. While all of them
/// sleep, macOS lists them online but not active, so nothing can tell
/// where a display of ours is out of their way (#286).
pub fn users_awake() -> bool {
    active_displays().into_iter().any(|id| !is_agent_screen(id))
}

pub fn active_displays() -> Vec<DisplayId> {
    let mut ids = [0u32; 32];
    let mut count = 0u32;
    unsafe { CGGetActiveDisplayList(32, ids.as_mut_ptr(), &mut count) };
    ids[..count as usize]
        .iter()
        .copied()
        .filter(|&id| !is_closet(id))
        .collect()
}

/// Active physical displays owned by the user (main and external screens,
/// excluding virtual Agent Displays and AeroSpace's closet).
pub fn physical_displays() -> Vec<DisplayId> {
    active_displays()
        .into_iter()
        .filter(|&id| !is_agent_screen(id))
        .collect()
}

/// Ids of every window, hidden, minimized and on other Spaces included,
/// so one that only comes back into view isn't taken for new.
pub fn all_ids() -> std::collections::HashSet<u32> {
    window_ids(CGWindowListOption::OptionAll)
}

unsafe extern "C" {
    /// SLSCopySpacesForWindows, through the shim.
    fn SSWindowSpaceCount(window: u32) -> i32;
    /// SLSCopySpacesForWindows and SLSCopyManagedDisplaySpaces, through
    /// the shim.
    fn SSWindowSpaces(window: u32, unshown: *mut i32) -> i32;
}

/// How many Spaces hold a window, -1 when SkyLight can't say: none for one
/// its app ordered out, as a closed main window it keeps (#221).
pub fn space_count(window: u32) -> i32 {
    unsafe { SSWindowSpaceCount(window) }
}

/// How many Spaces hold a window, and how many of those no display shows
/// now; each -1 when SkyLight can't say. A window its app closed but keeps
/// can stay on the Space it was on, which a display still shows: only a
/// window on a Space no display shows is on another Space.
pub fn spaces(window: u32) -> (i32, i32) {
    let mut unshown = -1;
    let held = unsafe { SSWindowSpaces(window, &mut unshown) };
    (held, unshown)
}

unsafe extern "C" {
    fn SSDisplaySpaces(out: *mut std::ffi::c_char, size: i32) -> i32;
    fn SSWindowSpaceIDs(window: u32, out: *mut u64, capacity: i32) -> i32;
    fn SSMoveWindowToSpace(window: u32, space: u64) -> bool;
}

/// The display's UUID, as the window server's Spaces list names it.
pub fn display_uuid(id: DisplayId) -> Option<String> {
    super::colorsync::uuid_of(id)
}

/// Each display's Spaces, as the window server lists them; None when
/// SkyLight can't say or a complete list couldn't be read without
/// truncation. Reads only, about 0.1 ms.
pub fn display_spaces() -> Option<Vec<agent_screen_model::spaces::DisplaySpaces>> {
    const INITIAL: usize = 16 * 1024;
    const MAX: usize = 2 * 1024 * 1024;
    let mut buffer = vec![0 as std::ffi::c_char; INITIAL];
    let mut needed = unsafe { SSDisplaySpaces(buffer.as_mut_ptr(), buffer.len() as i32) };
    if needed <= 0 {
        return None;
    }
    if (needed as usize) > buffer.len() {
        if (needed as usize) > MAX {
            return None;
        }
        buffer.resize(needed as usize, 0);
        needed = unsafe { SSDisplaySpaces(buffer.as_mut_ptr(), buffer.len() as i32) };
        if needed <= 0 || (needed as usize) > buffer.len() {
            return None;
        }
    }
    let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    let mut out = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split('\t');
        let uuid = fields.next()?.to_string();
        let current = fields.next()?.parse().ok()?;
        let user_field = fields.next()?;
        if fields.next().is_some() {
            return None;
        }
        let mut user_spaces = Vec::new();
        if !user_field.is_empty() {
            for part in user_field.split(',') {
                user_spaces.push(part.parse().ok()?);
            }
        }
        out.push(agent_screen_model::spaces::DisplaySpaces {
            uuid,
            current,
            user_spaces,
        });
    }
    Some(out)
}

/// The Spaces that hold a window, None when SkyLight can't say or a
/// complete list couldn't be read without truncation. Empty for one its
/// app ordered out.
pub fn window_spaces(window: u32) -> Option<Vec<u64>> {
    const INITIAL: usize = 32;
    const MAX: usize = 4096;
    let mut spaces = vec![0u64; INITIAL];
    let mut count = unsafe { SSWindowSpaceIDs(window, spaces.as_mut_ptr(), spaces.len() as i32) };
    if count < 0 {
        return None;
    }
    if (count as usize) > spaces.len() {
        if (count as usize) > MAX {
            return None;
        }
        spaces.resize(count as usize, 0);
        count = unsafe { SSWindowSpaceIDs(window, spaces.as_mut_ptr(), spaces.len() as i32) };
        if count < 0 || (count as usize) > spaces.len() {
            return None;
        }
    }
    spaces.truncate(count as usize);
    Some(spaces)
}

/// Ask the window server to move another app's window to a Space, never
/// focusing, raising or switching anything. Asynchronous: the window is
/// there by a later look, if macOS lets it move. False when this macOS
/// lacks the operation.
pub fn move_window_to_space(window: u32, space: u64) -> bool {
    unsafe { SSMoveWindowToSpace(window, space) }
}

/// Ids of the on-screen windows, without their descriptions: a fraction of
/// the cost of `on_screen_windows`, for telling new windows from old.
pub fn on_screen_ids() -> std::collections::HashSet<u32> {
    window_ids(CGWindowListOption::OptionOnScreenOnly)
}

fn window_ids(option: CGWindowListOption) -> std::collections::HashSet<u32> {
    let Some(list) = CGWindowListCreate(option, 0) else {
        return Default::default();
    };
    // The array holds the CGWindowIDs themselves, not CFNumbers.
    let count = unsafe { cf::CFArrayGetCount(&list) };
    (0..count)
        .map(|i| unsafe { cf::CFArrayGetValueAtIndex(&list, i) } as usize as u32)
        .collect()
}

/// One entry of WindowServer's on-screen window list.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    pub target: WindowTarget,
    pub owner_name: String,
    pub title: String,
    /// Global bounds, top-left origin, points.
    pub bounds: Rect,
    pub layer: i64,
    pub alpha: f64,
}

/// On-screen windows of other processes, front to back, desktop elements left out.
pub fn on_screen_windows() -> Vec<WindowInfo> {
    window_list(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements)
}

/// On-screen windows of other processes that `keep` takes by pid, layer
/// and bounds, front to back, desktop elements left out. Nothing else of
/// the others is read.
pub fn on_screen_where(keep: impl Fn(i32, i64, Rect) -> bool) -> Vec<WindowInfo> {
    window_list_where(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        keep,
    )
}

/// Ids of on-screen windows of other processes that `keep` takes by pid,
/// layer and bounds, desktop elements left out. Reads no strings or alpha.
pub fn on_screen_ids_where(keep: impl Fn(i32, i64, Rect) -> bool) -> Vec<u32> {
    let me = std::process::id() as i32;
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
pub fn on_screen_listed() -> Vec<agent_screen_model::open_menu::Listed> {
    let me = std::process::id() as i32;
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if pid != me {
                let alpha = unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0);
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
pub fn on_screen_ids_ordered() -> Vec<u32> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let Some(list) = CGWindowListCreate(options, 0) else {
        return Vec::new();
    };
    // The array holds the CGWindowIDs themselves, not CFNumbers.
    let count = unsafe { cf::CFArrayGetCount(&list) };
    (0..count)
        .map(|i| unsafe { cf::CFArrayGetValueAtIndex(&list, i) } as usize as u32)
        .collect()
}

/// Window `window` alone, as `on_screen_listed` reads one, on screen or
/// not, Agent Screen's own included. None when WindowServer's lookup by
/// id has no such window, as a closed one.
pub fn listed(window: u32) -> Option<agent_screen_model::open_menu::Listed> {
    let mut out = None;
    list_raw(
        CGWindowListOption::OptionIncludingWindow,
        window,
        |pid, id, layer, bounds, info| {
            if id == window {
                let alpha = unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0);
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
pub fn on_screen_hit_candidates(menu: i64, status: i64) -> Vec<(WindowTarget, i64, Rect)> {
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
pub fn on_screen_hit_listed(menu: i64, status: i64) -> Vec<agent_screen_model::open_menu::Listed> {
    let me = std::process::id() as i32;
    let mut out = Vec::new();
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if pid == me || !(0..1000).contains(&layer) || layer == menu || layer == status {
                return;
            }
            let alpha = unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0);
            if alpha <= 0.0 {
                return;
            }
            let owner = unsafe { cf::string(info, cf::kCGWindowOwnerName) };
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
pub struct UserDisplayHit {
    pub target: WindowTarget,
    pub is_self_ui: bool,
    /// `false` when the topmost hit is system chrome (such as Window Server's
    /// layer 24/25 menu bar strip) whose receiving app cannot be verified from
    /// CGWindowList alone.
    pub owner_known: bool,
}

/// Topmost on-screen interactive window at global point `at` on a physical
/// User Display. Includes normal windows, popups, panels, Dock, and status
/// items (`0..1000`) as well as Agent Screen's own interactive windows
/// (excluding the click-through Red Glow at `BORDER_LEVEL` and the 1×1
/// transparent anchor).
pub fn user_display_hit_at(at: (f64, f64)) -> Option<UserDisplayHit> {
    hit_at(at, false)
}

/// Whether one of Agent Screen's own interactive windows is on top at
/// `at`, as `user_display_hit_at` finds it, except that another app's
/// window at the dragging level doesn't hide it: a drag image passes
/// clicks through, as `DragSight` reads it, so one floating over Settings
/// or a Help Card mustn't make the point look like the app's own.
pub fn own_ui_at(at: (f64, f64)) -> bool {
    hit_at(at, true).is_some_and(|hit| hit.is_self_ui)
}

fn hit_at(at: (f64, f64), skip_drag_images: bool) -> Option<UserDisplayHit> {
    let me = std::process::id() as i32;
    let border = super::native::BORDER_LEVEL as i64;
    let dragging = CGWindowLevelForKey(CGWindowLevelKey::DraggingWindowLevelKey) as i64;
    let mut hit = None;
    list_raw(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
        |pid, window, layer, bounds, info| {
            if hit.is_some() || !bounds.contains(at) {
                return;
            }
            let alpha = unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0);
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
            let owner = unsafe { cf::string(info, cf::kCGWindowOwnerName) };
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
pub fn all_windows() -> Vec<WindowInfo> {
    // Each app also owns a 30-point menu bar strip on every display.
    window_list_where(ALL_BUT_DESKTOP, 0, |_, layer, b| {
        layer == 0 && b.width > 40.0 && b.height > 40.0
    })
}

/// Every window of `pid`, at any level and any size, on screen or not.
pub fn windows_of(pid: i32) -> Vec<WindowInfo> {
    window_list_where(CGWindowListOption::OptionAll, 0, |p, _, _| p == pid)
}

/// Every window, on screen or not, desktop elements left out. WindowServer
/// keeps a "Display N Backstop" window at desktop level for every display
/// connected since login, Agent Displays included, so on a Mac that made
/// many displays they are half the full list. An app's windows sit at level
/// 0 and up, and none of them is a desktop element.
pub(super) const ALL_BUT_DESKTOP: CGWindowListOption = CGWindowListOption(
    CGWindowListOption::OptionAll.0 | CGWindowListOption::ExcludeDesktopElements.0,
);

/// Windows that draw another app's panel out of process, as the file Open
/// and Save panels do. The app owns an empty window in front; WindowServer
/// sends input to this one, which it lists as off screen, at the same
/// place.
pub fn remote_panels() -> Vec<WindowInfo> {
    remote_panels_in(ALL_BUT_DESKTOP)
}

/// `remote_panels` from the list `options` asks for.
pub(super) fn remote_panels_in(options: CGWindowListOption) -> Vec<WindowInfo> {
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

/// Whether a process runs from an XPC or ExtensionKit (`.appex`) remote view
/// bundle, such as `openAndSavePanelService.xpc` or System Settings panes like
/// `TimeMachineSettings.appex` (#205, #207). A process's path stays for its
/// life, so each answer is kept while the pid lives on.
pub(crate) fn is_remote_view_service(pid: i32) -> bool {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static KNOWN: Mutex<Option<HashMap<i32, bool>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_with(HashMap::new);
    if let Some(&remote) = known.get(&pid) {
        return remote;
    }
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        // Gone, or not ours to read: ask again next time.
        return false;
    }
    let remote = is_remote_service_path(&String::from_utf8_lossy(&path[..n as usize]));
    // A reused pid is a new process: forget the lot now and then.
    if known.len() > 4096 {
        known.clear();
    }
    known.insert(pid, remote);
    remote
}

/// A window's global bounds, while it exists.
pub fn window_bounds(window_id: u32) -> Option<Rect> {
    window_bounds_using(window_id, None, |options, relative| {
        window_list_where(options, relative, |_, _, _| true)
    })
}

/// Bounds for stamping input. A remote panel may be absent from a targeted
/// lookup while the full window list still has its current frame. Check
/// both owner and id; never substitute the host's frame or a cached frame.
pub fn routing_window_bounds(target: WindowTarget) -> Option<Rect> {
    window_bounds_using(target.window_id, Some(target.pid), |options, relative| {
        window_list_where(options, relative, |pid, _, _| pid == target.pid)
    })
}

/// `pid`'s windows in the list `options` asks for, as
/// `routing_window_bounds` reads them, for the scan benchmark.
#[cfg(test)]
pub(super) fn windows_listed(
    options: CGWindowListOption,
    relative: u32,
    pid: i32,
) -> Vec<WindowInfo> {
    window_list_where(options, relative, |p, _, _| p == pid)
}

pub(super) fn window_bounds_using(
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

/// What a press at `at`, in global top-left points, meets on `window`:
/// None when the window is not on screen, else its bounds, whether a
/// visible window above it covers the point, and whether a menu is open
/// above it on the user's screens. A menu on an Agent Display, which the
/// window may show, doesn't count. Any thread; one window list call.
pub fn above(window: u32, at: (f64, f64)) -> Option<(Rect, bool, bool)> {
    let me = std::process::id() as i32;
    let agent_screens: Vec<Rect> = active_displays()
        .into_iter()
        .filter(|&id| window_display_role(id) == crate::model::DisplayRole::Agent)
        .map(display_bounds)
        .collect();
    let mut bounds = None;
    let (mut covered, mut menu) = (false, false);
    list_raw(
        CGWindowListOption::OptionOnScreenAboveWindow | CGWindowListOption::OptionIncludingWindow,
        window,
        |pid, id, layer, b, info| {
            if id == window {
                bounds = Some(b);
                return;
            }
            // Agent Screen's Red Glow lets every click through, and the
            // Input Bar just above it is no window of the user's.
            if pid == me && layer >= super::native::BORDER_LEVEL as i64 {
                return;
            }
            let alpha = unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0);
            if alpha <= 0.0 {
                return;
            }
            menu |= layer == super::native::LEVEL_POP_UP_MENU as i64
                && !agent_screens.iter().any(|s| s.contains(b.mid()));
            covered |= b.contains(at);
        },
    );
    bounds.map(|b| (b, covered, menu))
}

fn window_list(options: CGWindowListOption) -> Vec<WindowInfo> {
    window_list_where(options, 0, |_, _, _| true)
}

/// Id, layer and bounds of every on-screen window, this app's included.
pub fn on_screen_frames() -> Vec<(u32, i64, Rect)> {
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
pub fn on_screen_frames_with_desktop() -> Vec<(u32, i64, Rect)> {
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
pub fn on_screen_window_frame(target_id: u32) -> Option<(i32, i64, Rect)> {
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

mod cf {
    use std::ffi::c_void;
    pub type Ref = *const c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFArrayGetCount(array: &objc2_core_foundation::CFArray) -> isize;
        pub fn CFArrayGetValueAtIndex(array: &objc2_core_foundation::CFArray, index: isize) -> Ref;
        pub fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
        pub fn CFNumberGetValue(number: Ref, kind: isize, out: *mut c_void) -> bool;
        pub fn CFStringGetCStringPtr(string: Ref, encoding: u32) -> *const std::ffi::c_char;
        pub fn CFStringGetCString(
            string: Ref,
            buffer: *mut std::ffi::c_char,
            size: isize,
            encoding: u32,
        ) -> bool;
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        pub static kCGWindowNumber: Ref;
        pub static kCGWindowOwnerPID: Ref;
        pub static kCGWindowOwnerName: Ref;
        pub static kCGWindowName: Ref;
        pub static kCGWindowBounds: Ref;
        pub static kCGWindowLayer: Ref;
        pub static kCGWindowAlpha: Ref;
        pub fn CGRectMakeWithDictionaryRepresentation(
            dict: Ref,
            rect: *mut objc2_core_foundation::CGRect,
        ) -> bool;
    }
    const SINT64: isize = 4;
    const FLOAT64: isize = 6;
    const UTF8: u32 = 0x0800_0100;

    pub unsafe fn int(dict: Ref, key: Ref) -> Option<i64> {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        let mut out = 0i64;
        (!value.is_null() && unsafe { CFNumberGetValue(value, SINT64, (&raw mut out).cast()) })
            .then_some(out)
    }

    pub unsafe fn float(dict: Ref, key: Ref) -> Option<f64> {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        let mut out = 0f64;
        (!value.is_null() && unsafe { CFNumberGetValue(value, FLOAT64, (&raw mut out).cast()) })
            .then_some(out)
    }

    pub unsafe fn string(dict: Ref, key: Ref) -> String {
        let value = unsafe { CFDictionaryGetValue(dict, key) };
        if value.is_null() {
            return String::new();
        }
        let fast = unsafe { CFStringGetCStringPtr(value, UTF8) };
        if !fast.is_null() {
            return unsafe { std::ffi::CStr::from_ptr(fast) }
                .to_string_lossy()
                .into_owned();
        }
        let mut buffer = [0 as std::ffi::c_char; 1024];
        if unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) } {
            unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        } else {
            String::new()
        }
    }
}

/// The window list, read straight from CoreFoundation with the framework's
/// own keys: nothing is allocated for a window `keep` turns down, given its
/// pid, layer and bounds. This app's own windows are left out.
fn window_list_where(
    options: CGWindowListOption,
    relative: u32,
    keep: impl Fn(i32, i64, Rect) -> bool,
) -> Vec<WindowInfo> {
    let me = std::process::id() as i32;
    let mut out = Vec::new();
    list_raw(options, relative, |pid, window_id, layer, bounds, info| {
        if pid == me || !keep(pid, layer, bounds) {
            return;
        }
        out.push(WindowInfo {
            target: WindowTarget { pid, window_id },
            owner_name: unsafe { cf::string(info, cf::kCGWindowOwnerName) },
            title: unsafe { cf::string(info, cf::kCGWindowName) },
            bounds,
            layer,
            alpha: unsafe { cf::float(info, cf::kCGWindowAlpha) }.unwrap_or(1.0),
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
    let count = unsafe { cf::CFArrayGetCount(&list) };
    for i in 0..count {
        unsafe {
            let info = cf::CFArrayGetValueAtIndex(&list, i);
            let Some(pid) = cf::int(info, cf::kCGWindowOwnerPID).map(|p| p as i32) else {
                continue;
            };
            let Some(window_id) = cf::int(info, cf::kCGWindowNumber).map(|n| n as u32) else {
                continue;
            };
            let layer = cf::int(info, cf::kCGWindowLayer).unwrap_or(0);
            let mut r = CGRect::default();
            let dict = cf::CFDictionaryGetValue(info, cf::kCGWindowBounds);
            if !dict.is_null() {
                cf::CGRectMakeWithDictionaryRepresentation(dict, &mut r);
            }
            each(pid, window_id, layer, rect(r), info);
        }
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut AnyObject;
}

/// CoreGraphics' unique id of this login session; a logout or restart
/// gives the next session another. Empty when it has none.
pub fn session_uuid() -> String {
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    let Some(session) = (unsafe { Retained::from_raw(raw) }) else {
        return String::new();
    };
    let session: Retained<NSDictionary<NSString, AnyObject>> =
        unsafe { Retained::cast_unchecked(session) };
    session
        .objectForKey(&NSString::from_str("CGSSessionUniqueSessionUUID"))
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// This boot's session id, `kern.bootsessionuuid`: fixed for a boot,
/// whatever NTP or sleep do to the clock. Empty when macOS won't say.
pub fn boot_session() -> String {
    let name = c"kern.bootsessionuuid";
    let mut buf = [0u8; 64];
    let mut size = buf.len();
    // SAFETY: sysctlbyname writes at most `size` bytes into `buf`.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return String::new();
    }
    let bytes = &buf[..size.min(buf.len())];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// Whether this login session is the one on the console: false while
/// fast user switching has another user's session in front, and when
/// CoreGraphics won't say.
pub fn on_console_session() -> bool {
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    let Some(session) = (unsafe { Retained::from_raw(raw) }) else {
        return false;
    };
    let session: Retained<NSDictionary<NSString, AnyObject>> =
        unsafe { Retained::cast_unchecked(session) };
    // kCGSessionOnConsoleKey.
    session
        .objectForKey(&NSString::from_str("kCGSSessionOnConsoleKey"))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.boolValue())
}

/// Whether the user's session shows the lock screen. macOS then blocks
/// input to apps and lists no windows, so nothing on a display works.
pub fn screen_locked() -> bool {
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    let Some(session) = (unsafe { Retained::from_raw(raw) }) else {
        return false;
    };
    let session: Retained<NSDictionary<NSString, AnyObject>> =
        unsafe { Retained::cast_unchecked(session) };
    session
        .objectForKey(&NSString::from_str("CGSSessionScreenIsLocked"))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.boolValue())
}

const NOTIFY_STATUS_OK: u32 = 0;

unsafe extern "C" {
    fn notify_register_check(name: *const std::ffi::c_char, out_token: *mut i32) -> u32;
    fn notify_get_state(token: i32, state64: *mut u64) -> u32;
    fn notify_cancel(token: i32) -> u32;
}

/// Read a Darwin `notifyd` 64-bit state key without leaking a token.
fn notify_state(name: &std::ffi::CStr) -> Option<u64> {
    let mut token: i32 = 0;
    if unsafe { notify_register_check(name.as_ptr(), &mut token) } != NOTIFY_STATUS_OK {
        return None;
    }
    let mut state: u64 = 0;
    let status = unsafe { notify_get_state(token, &mut state) };
    unsafe {
        notify_cancel(token);
    }
    (status == NOTIFY_STATUS_OK).then_some(state)
}

const STUCK_SHIELD_CONFIRM_STEP: std::time::Duration = std::time::Duration::from_millis(150);
const STUCK_SHIELD_CONFIRM_SAMPLES: usize = 3;

fn sample_lock_shield() -> agent_screen_model::diagnostics::LockShieldSample {
    let locked_before = screen_locked();
    if locked_before {
        return agent_screen_model::diagnostics::LockShieldSample {
            locked_before: true,
            shield_showing: 0,
            lock_ui_showing: 0,
            locked_after: true,
        };
    }
    let shield_showing = notify_state(c"com.apple.sessionagent.shieldWindowIsShowing").unwrap_or(0);
    let lock_ui_showing =
        notify_state(c"com.apple.sessionagent.screenLockUIIsShowing").unwrap_or(0);
    // Recheck `screen_locked()` unconditionally so a lock starting mid-sample
    // is never misreported as `Clear` or `StuckShield` (#423).
    let locked_after = screen_locked();
    agent_screen_model::diagnostics::LockShieldSample {
        locked_before,
        shield_showing,
        lock_ui_showing,
        locked_after,
    }
}

/// Detect whether the session is locked or macOS's `notifyd` lock-shield flags
/// remain stuck non-zero while unlocked (#423). Safe to call off the main
/// thread. Normal `Clear` and `ScreenLocked` states return immediately; an
/// initial unlocked+nonzero mismatch is re-sampled across 300 ms so ordinary
/// lock/unlock transitions are not misreported as a stuck shield.
pub fn lock_shield_state() -> agent_screen_model::diagnostics::LockShieldState {
    use agent_screen_model::diagnostics::{LockShieldState, confirm_lock_shield};

    let first = sample_lock_shield();
    match first.classify() {
        state @ (LockShieldState::Clear | LockShieldState::ScreenLocked) => return state,
        LockShieldState::StuckShield { .. } => {}
    }

    let mut samples = Vec::with_capacity(STUCK_SHIELD_CONFIRM_SAMPLES);
    samples.push(first);
    for _ in 1..STUCK_SHIELD_CONFIRM_SAMPLES {
        std::thread::sleep(STUCK_SHIELD_CONFIRM_STEP);
        let next = sample_lock_shield();
        match next.classify() {
            state @ (LockShieldState::Clear | LockShieldState::ScreenLocked) => return state,
            LockShieldState::StuckShield { .. } => samples.push(next),
        }
    }
    confirm_lock_shield(&samples)
}

#[cfg(all(test, debug_assertions))]
mod stage_tests {
    use super::*;

    #[test]
    fn the_user_stage_role_ends_with_its_display_or_connection() {
        debug_user_stage(7, 11);
        clear_user_stage(8);
        clear_user_stage_connection(12);
        assert_eq!(*DEBUG_USER_STAGE.lock().unwrap(), Some((7, 11)));
        clear_user_stage(7);
        assert_eq!(*DEBUG_USER_STAGE.lock().unwrap(), None);
        debug_user_stage(7, 11);
        clear_user_stage_connection(11);
        assert_eq!(*DEBUG_USER_STAGE.lock().unwrap(), None);
    }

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

    #[test]
    fn notify_state_reads_lock_shield_key_cleanly() {
        let _ = notify_state(c"com.apple.sessionagent.shieldWindowIsShowing");
        let _ = lock_shield_state();
    }
}
