//! CoreGraphics lookups: displays and the on-screen window list.

mod cf;
mod windows;

pub(crate) use windows::is_remote_view_service;
#[cfg(test)]
pub(super) use windows::windows_listed;
pub(super) use windows::{ALL_BUT_DESKTOP, remote_panels_in, window_bounds_using};
pub use windows::{
    UserDisplayHit, WindowInfo, above, all_ids, all_windows, listed, on_screen_frames,
    on_screen_frames_with_desktop, on_screen_hit_candidates, on_screen_hit_listed, on_screen_ids,
    on_screen_ids_ordered, on_screen_ids_where, on_screen_listed, on_screen_where,
    on_screen_window_frame, on_screen_windows, own_ui_at, remote_panels, routing_window_bounds,
    user_display_hit_at, window_bounds, windows_of,
};

use crate::model::{DisplayId, Rect};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{CGDisplayBounds, CGGetActiveDisplayList, CGMainDisplayID};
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
    fn notify_state_reads_lock_shield_key_cleanly() {
        let _ = notify_state(c"com.apple.sessionagent.shieldWindowIsShowing");
        let _ = lock_shield_state();
    }
}
