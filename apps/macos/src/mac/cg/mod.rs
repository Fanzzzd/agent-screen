//! CoreGraphics lookups: displays and the on-screen window list.

mod above;
mod cf;
mod tags;
mod windows;

pub(crate) use above::{WindowProbe, above};
pub(crate) use windows::is_remote_view_service;
#[cfg(test)]
pub(super) use windows::{ALL_BUT_DESKTOP, remote_panels_in, window_bounds_using, windows_listed};
pub(crate) use windows::{
    WindowInfo, all_ids, all_windows, all_windows_in_frames, any_normal_window, frames_of, listed,
    listed_for_pid, on_screen_frames, on_screen_frames_with_desktop, on_screen_hit_candidates,
    on_screen_hit_listed, on_screen_ids, on_screen_ids_ordered, on_screen_ids_where,
    on_screen_listed, on_screen_where, on_screen_window_frame, on_screen_windows, own_ui_at,
    owner_names, remote_panels, retained_off_screen, routing_window_bounds, try_on_screen_listed,
    user_display_hit_at, window_ancestors, window_bounds, window_exists, window_frames,
    window_ids_of, window_owners, windows_of,
};

use crate::model::{DisplayId, DisplayRole, Rect};
use crate::num::{buffer_len_i32, millis, nonneg};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CGRect;
use objc2_core_graphics::{CGDisplayBounds, CGGetActiveDisplayList, CGMainDisplayID};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

pub(crate) fn rect(r: CGRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

// The `safe` functions take only integers and answer from WindowServer's
// tables: an unknown display id returns 0 or a sentinel value, never a fault.
unsafe extern "C" {
    safe fn CGDisplayVendorNumber(display: u32) -> u32;
    safe fn CGDisplaySerialNumber(display: u32) -> u32;
    safe fn CGDisplayModelNumber(display: u32) -> u32;
    safe fn CGDisplayUnitNumber(display: u32) -> u32;
    safe fn CGDisplayPixelsWide(display: u32) -> usize;
    safe fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    safe fn CGDisplayIsInMirrorSet(display: u32) -> u32;
    safe fn CGDisplayMirrorsDisplay(display: u32) -> u32;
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
pub(crate) struct DisplayChangeState {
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
    let begin = (flags & DISPLAY_BEGIN_CONFIGURATION_FLAG) != 0;
    let prev = DISPLAY_STATE
        .try_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |raw| Some(pack_display_state((raw >> 1).wrapping_add(1), begin)),
        )
        .unwrap_or(0);
    let next = unpack_display_state(pack_display_state((prev >> 1).wrapping_add(1), begin));
    if begin {
        super::windows::change_begins();
        super::viewer_input::portal::on_display_reconfiguring();
    }
    let now = millis(SINCE.elapsed());
    CHANGED.store(now.max(1), std::sync::atomic::Ordering::Relaxed);
    super::cursor_guard::notify_displays_changed(next);
    super::native::send(super::native::Native::DisplayChanging);
}

/// Atomic snapshot of the display-reconfiguration generation and active flag.
pub(crate) fn display_change_state() -> DisplayChangeState {
    unpack_display_state(DISPLAY_STATE.load(std::sync::atomic::Ordering::SeqCst))
}

/// Clear a stuck `reconfiguring` bit if CoreGraphics never delivered a
/// completion callback for `expected_generation`. Advances the generation and
/// clears the bit only if the packed state still matches
/// `(expected_generation, true)`, so a newer callback is never clobbered.
pub(crate) fn clear_stale_reconfiguring(expected_generation: u64) -> bool {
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

/// A display begins or finishes changing, as macOS would report it.
#[cfg(test)]
pub(crate) fn test_display_change(begins: bool) {
    let next = display_change_state().generation + 1;
    DISPLAY_STATE.store(
        pack_display_state(next, begins),
        std::sync::atomic::Ordering::SeqCst,
    );
}

#[cfg(test)]
mod display_state_tests {
    use super::*;

    #[test]
    fn clear_stale_reconfiguring_only_advances_matching_stuck_generation() {
        let _g = crate::mac::armed_hold::TEST_LOCK.lock();
        let state = || {
            let now = display_change_state();
            (now.generation, now.reconfiguring)
        };
        test_display_change(true);
        let (g, _) = state();
        // Mismatched generation does not clear the stuck bit.
        assert!(!clear_stale_reconfiguring(g - 1));
        assert_eq!(state(), (g, true));
        // Matching generation clears reconfiguring and advances generation.
        assert!(clear_stale_reconfiguring(g));
        assert_eq!(state(), (g + 1, false));
        // Already clear: second call is a no-op.
        assert!(!clear_stale_reconfiguring(g + 1));
    }

    #[test]
    fn mirror_set_from_raw_classifies_boolean_and_sentinel_values() {
        assert_eq!(MirrorSet::from_raw(0), MirrorSet::NotMirrored);
        assert_eq!(MirrorSet::from_raw(1), MirrorSet::Mirrored);
        assert_eq!(MirrorSet::from_raw(u32::MAX), MirrorSet::Unknown);
        assert_eq!(MirrorSet::from_raw(2), MirrorSet::Unknown);
    }
}

/// Start noting display changes, once, and say whether macOS will tell of
/// them. Call on the main thread, whose run loop delivers them.
pub(crate) fn watch_display_changes() -> bool {
    static WATCHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let _ = *SINCE;
    // SAFETY: `display_changed` has the signature CoreGraphics expects, is a static function and ignores `user_info`.
    *WATCHED.get_or_init(|| unsafe {
        CGDisplayRegisterReconfigurationCallback(display_changed, std::ptr::null_mut()) == 0
    })
}

/// Whether a display began or finished changing within `span`. Meanwhile
/// display bounds and the window list disagree: a display has moved and
/// its windows not yet, or the other way round.
pub(crate) fn displays_changed_within(span: std::time::Duration) -> bool {
    let at = CHANGED.load(std::sync::atomic::Ordering::Relaxed);
    at != 0 && millis(SINCE.elapsed()) <= at.saturating_add(millis(span))
}

/// When displays last began or finished changing: a stamp that differs
/// from an earlier one means a change came in between. 0 before any.
pub(crate) fn display_change_stamp() -> u64 {
    CHANGED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The display's unit number, which ScreenCaptureKit tells displays apart by.
pub(crate) fn unit_number(id: DisplayId) -> u32 {
    CGDisplayUnitNumber(id)
}

/// Another online display with the same unit number as `id`, the closet
/// included. ScreenCaptureKit tells displays apart by unit number: streams
/// and screenshots of either show the same one, maybe the other's.
/// WindowServer can hand a new virtual display a unit that AeroSpace's
/// closet already has.
pub(crate) fn unit_twin(id: DisplayId) -> Option<DisplayId> {
    let unit = CGDisplayUnitNumber(id);
    online()
        .into_iter()
        .find(|&other| other != id && CGDisplayUnitNumber(other) == unit)
}

/// Tri-state result of `CGDisplayIsInMirrorSet`: macOS returns `0` when not
/// mirrored, `1` when mirrored, and `-1` (`u32::MAX`) for invalid or destroyed
/// display IDs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MirrorSet {
    NotMirrored,
    Mirrored,
    Unknown,
}

impl MirrorSet {
    pub(crate) const fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::NotMirrored,
            1 => Self::Mirrored,
            _ => Self::Unknown,
        }
    }
}

pub(crate) fn mirror_set(id: DisplayId) -> MirrorSet {
    MirrorSet::from_raw(CGDisplayIsInMirrorSet(id))
}

/// The display `id` mirrors, None when it mirrors none (it may be the
/// master of a mirror set).
pub(crate) fn mirrors(id: DisplayId) -> Option<DisplayId> {
    let master = CGDisplayMirrorsDisplay(id);
    (master != 0).then_some(master)
}

/// Whether `id` is among the online displays.
pub(crate) fn is_online(id: DisplayId) -> bool {
    online().contains(&id)
}

/// The online displays, the closet included, or `None` when CoreGraphics fails.
pub(crate) fn try_online() -> Option<Vec<DisplayId>> {
    // SAFETY: `read_ids` passes room for `max` ids and a live count.
    read_ids(|max, ids, count| unsafe { CGGetOnlineDisplayList(max, ids, count) } == 0)
}

/// `try_online` for the active displays: those macOS draws on.
pub(crate) fn try_active() -> Option<Vec<DisplayId>> {
    // SAFETY: as in `try_online`.
    read_ids(|max, ids, count| unsafe { CGGetActiveDisplayList(max, ids, count) }.0 == 0)
}

/// `list` answers whether it wrote at most `max` ids and their number. A
/// full buffer may be cut short, so it reads as a failure.
fn read_ids(list: impl FnOnce(u32, *mut u32, *mut u32) -> bool) -> Option<Vec<DisplayId>> {
    let (mut ids, mut count) = ([0u32; 64], 0u32);
    let read = list(64, ids.as_mut_ptr(), &raw mut count) && count < 64;
    read.then(|| ids[..count as usize].to_vec())
}

/// The online displays, the closet included.
pub(crate) fn online() -> Vec<DisplayId> {
    try_online().unwrap_or_default()
}

fn hardware_role(id: DisplayId) -> DisplayRole {
    agent_screen_model::inventory::hardware_role(CGDisplayVendorNumber(id), || {
        CGDisplayModelNumber(id)
    })
}

/// Whether a display matches Agent Screen's descriptor, from this app or another.
pub(crate) fn is_agent_screen(id: DisplayId) -> bool {
    hardware_role(id) == DisplayRole::Agent
}

/// Ownership classification only. Layout, capture and the independent e2e
/// watcher keep using the actual hardware identity.
pub(crate) fn window_display_role(id: DisplayId) -> DisplayRole {
    #[cfg(debug_assertions)]
    let simulated_user = debug_user_stage_slot().is_some_and(|(stage, _)| stage == id);
    #[cfg(not(debug_assertions))]
    let simulated_user = false;
    DisplayRole::from_hardware(
        CGDisplayVendorNumber(id),
        CGDisplayModelNumber(id),
        simulated_user,
    )
}

#[cfg(debug_assertions)]
static DEBUG_USER_STAGE: parking_lot::Mutex<Option<(DisplayId, u64)>> =
    parking_lot::Mutex::new(None);

#[cfg(debug_assertions)]
fn debug_user_stage_slot() -> parking_lot::MutexGuard<'static, Option<(DisplayId, u64)>> {
    DEBUG_USER_STAGE.lock()
}

#[cfg(debug_assertions)]
pub(crate) fn debug_user_stage(id: DisplayId, connection: u64) {
    *debug_user_stage_slot() = Some((id, connection));
}

/// The user stand-in stage scripts set with `userStage`, if any.
#[cfg(debug_assertions)]
pub(crate) fn user_stage() -> Option<DisplayId> {
    debug_user_stage_slot().map(|(id, _)| id)
}

#[cfg(debug_assertions)]
pub(crate) fn clear_user_stage(id: DisplayId) {
    let mut stage = debug_user_stage_slot();
    if stage.is_some_and(|(held, _)| held == id) {
        *stage = None;
    }
}

#[cfg(debug_assertions)]
pub(crate) fn clear_user_stage_connection(connection: u64) {
    let mut stage = debug_user_stage_slot();
    if stage.is_some_and(|(_, owner)| owner == connection) {
        *stage = None;
    }
}

/// Whether a display is AeroSpace's closet, where it keeps the windows of
/// invisible workspaces. Nobody looks at it: Agent Screen treats it as if it
/// weren't there.
/// A display's serial number: Agent Screen numbers its own in the order it
/// makes them.
pub(crate) fn serial(id: DisplayId) -> u32 {
    CGDisplaySerialNumber(id)
}

/// A display's vendor and model numbers, as its EDID or virtual display
/// descriptor gives them.
pub(crate) fn vendor_model(id: DisplayId) -> (u32, u32) {
    (CGDisplayVendorNumber(id), CGDisplayModelNumber(id))
}

/// Whether a display is the Mac's own built-in panel.
pub(crate) fn is_builtin(id: DisplayId) -> bool {
    objc2_core_graphics::CGDisplayIsBuiltin(id)
}

pub(crate) fn is_closet(id: DisplayId) -> bool {
    hardware_role(id) == DisplayRole::Closet
}

/// A display's size in pixels, None when it isn't online.
pub(crate) fn pixel_size(id: DisplayId) -> Option<(u32, u32)> {
    let width = u32::try_from(CGDisplayPixelsWide(id)).ok()?;
    let height = u32::try_from(CGDisplayPixelsHigh(id)).ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

pub(crate) fn display_bounds(id: DisplayId) -> Rect {
    rect(CGDisplayBounds(id))
}

pub(crate) fn main_display() -> DisplayId {
    CGMainDisplayID()
}

/// The active displays by their hardware role, and AeroSpace's closet as
/// a region that is no user's screen (`DisplayRole::Closet`). Blocking.
pub(crate) fn screens() -> Vec<agent_screen_model::stranding::Screen> {
    let closets = online().into_iter().filter(|&id| is_closet(id));
    active_displays()
        .into_iter()
        .chain(closets)
        .map(|id| agent_screen_model::stranding::Screen {
            id,
            serial: serial(id),
            bounds: display_bounds(id),
            role: hardware_role(id),
        })
        .collect()
}

/// Where a window going back to the user goes, laid by `placement`
/// (`stranding::return_to`). Every return asks here and sets the frame it
/// answers as given. Blocking.
pub(crate) fn return_to(
    placement: agent_screen_model::stranding::Placement,
) -> agent_screen_model::stranding::Return {
    agent_screen_model::stranding::return_to(placement, main_display(), &screens())
}

/// Whether window `window` is back with the user now, by its frame in the
/// window list (`stranding::landed`). Blocking.
pub(crate) fn landed(window: u32) -> bool {
    agent_screen_model::stranding::landed(window_bounds(window), &screens())
}

/// [`landed`], asked again every 50 ms for up to 0.5 s, as a claim's
/// release waits for a move to settle (`claims::is_off`). On the main
/// thread it asks once and never waits: only a quit's dismissal returns
/// windows there, and the quit drops the claim file right after. Blocking.
pub(crate) fn landed_settled(window: u32) -> bool {
    let budget = if objc2::MainThreadMarker::new().is_some() {
        std::time::Duration::ZERO
    } else {
        std::time::Duration::from_millis(500)
    };
    let deadline = std::time::Instant::now() + budget;
    agent_screen_model::stranding::landed_within(
        || landed(window),
        std::time::Instant::now,
        deadline,
        || std::thread::sleep(std::time::Duration::from_millis(50)),
    )
}

/// Whether `frame`'s middle is still the user's alone, on the displays now:
/// rechecked just before a return writes it. Blocking.
pub(crate) fn still_clear(frame: Rect) -> bool {
    agent_screen_model::stranding::users_only_at(frame.mid(), &screens())
}

/// Whether one of the user's own displays is awake. While all of them
/// sleep, macOS lists them online but not active, so nothing can tell
/// where a display of ours is out of their way (#286).
pub(crate) fn users_awake() -> bool {
    active_displays().into_iter().any(|id| !is_agent_screen(id))
}

pub(crate) fn active_displays() -> Vec<DisplayId> {
    try_active()
        .unwrap_or_default()
        .into_iter()
        .filter(|&id| !is_closet(id))
        .collect()
}

/// Active physical displays owned by the user (main and external screens,
/// excluding virtual Agent Displays and AeroSpace's closet).
pub(crate) fn physical_displays() -> Vec<DisplayId> {
    active_displays()
        .into_iter()
        .filter(|&id| !is_agent_screen(id))
        .collect()
}

unsafe extern "C" {
    /// `SLSCopySpacesForWindows`, through the shim.
    safe fn SSWindowSpaceCount(window: u32) -> i32;
    /// `SLSCopySpacesForWindows` and `SLSCopyManagedDisplaySpaces`, through
    /// the shim.
    fn SSWindowSpaces(window: u32, unshown: *mut i32) -> i32;
}

/// How many Spaces hold a window, -1 when SkyLight can't say: none for one
/// its app ordered out, as a closed main window it keeps (#221).
pub(crate) fn space_count(window: u32) -> i32 {
    SSWindowSpaceCount(window)
}

/// How many Spaces hold a window, and how many of those no display shows
/// now; each -1 when SkyLight can't say. A window its app closed but keeps
/// can stay on the Space it was on, which a display still shows: only a
/// window on a Space no display shows is on another Space.
pub(crate) fn spaces(window: u32) -> (i32, i32) {
    let mut unshown = -1;
    // SAFETY: `unshown` is a live `i32` the shim writes through for the duration of the call; `window` is a plain id.
    let held = unsafe { SSWindowSpaces(window, &raw mut unshown) };
    (held, unshown)
}

unsafe extern "C" {
    fn SSDisplaySpaces(out: *mut std::ffi::c_char, size: i32) -> i32;
    fn SSWindowSpaceIDs(window: u32, out: *mut u64, capacity: i32) -> i32;
    safe fn SSMoveWindowToSpace(window: u32, space: u64) -> bool;
}

/// The display's UUID, as the window server's Spaces list names it.
pub(crate) fn display_uuid(id: DisplayId) -> Option<String> {
    super::colorsync::uuid_of(id)
}

fn display_spaces_into(buffer: &mut [std::ffi::c_char]) -> Option<usize> {
    // SAFETY: `buffer` is writable for the `size` bytes passed, and the shim writes no more than that (it reports the size it needs instead).
    let needed = unsafe { SSDisplaySpaces(buffer.as_mut_ptr(), buffer_len_i32(buffer.len())) };
    nonneg(needed).filter(|&n| n > 0)
}

/// Each display's Spaces, as the window server lists them; None when
/// SkyLight can't say or a complete list couldn't be read without
/// truncation. Reads only, about 0.1 ms.
pub(crate) fn display_spaces() -> Option<Vec<agent_screen_model::spaces::DisplaySpaces>> {
    const INITIAL: usize = 16 * 1024;
    const MAX: usize = 2 * 1024 * 1024;
    let mut buffer = vec![0 as std::ffi::c_char; INITIAL];
    let mut needed = display_spaces_into(&mut buffer)?;
    if needed > buffer.len() {
        if needed > MAX {
            return None;
        }
        buffer.resize(needed, 0);
        needed = display_spaces_into(&mut buffer)?;
        if needed > buffer.len() {
            return None;
        }
    }
    // SAFETY: SkyLight NUL-terminates what it writes when `needed` fits the buffer, which both paths above checked;
    // `buffer` is initialised and outlives the borrowed `text`.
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

fn window_space_ids_into(window: u32, spaces: &mut [u64]) -> Option<usize> {
    // SAFETY: `spaces` is writable for the `capacity` entries passed, and the shim writes no more than that (it reports the full count instead).
    let held =
        unsafe { SSWindowSpaceIDs(window, spaces.as_mut_ptr(), buffer_len_i32(spaces.len())) };
    nonneg(held)
}

/// The Spaces that hold a window, None when SkyLight can't say or a
/// complete list couldn't be read without truncation. Empty for one its
/// app ordered out.
pub(crate) fn window_spaces(window: u32) -> Option<Vec<u64>> {
    const INITIAL: usize = 32;
    const MAX: usize = 4096;
    let mut spaces = vec![0u64; INITIAL];
    let mut held = window_space_ids_into(window, &mut spaces)?;
    if held > spaces.len() {
        if held > MAX {
            return None;
        }
        spaces.resize(held, 0);
        held = window_space_ids_into(window, &mut spaces)?;
        if held > spaces.len() {
            return None;
        }
    }
    spaces.truncate(held);
    Some(spaces)
}

/// Ask the window server to move another app's window to a Space, never
/// focusing, raising or switching anything. Asynchronous: the window is
/// there by a later look, if macOS lets it move. False when this macOS
/// lacks the operation.
pub(crate) fn move_window_to_space(window: u32, space: u64) -> bool {
    SSMoveWindowToSpace(window, space)
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *mut AnyObject;
}

fn session_dictionary() -> Option<Retained<NSDictionary<NSString, AnyObject>>> {
    // SAFETY: the call takes no arguments; "Copy" in the name means the caller owns the returned dictionary (+1), or gets null.
    let raw = unsafe { CGSessionCopyCurrentDictionary() };
    // SAFETY: `raw` is null or an owned CFDictionary, which is toll-free bridged with `NSDictionary`; `from_raw` takes
    // over that +1 retain count and maps null to None.
    let session = unsafe { Retained::from_raw(raw) }?;
    // SAFETY: session dictionaries map CFString keys to CF property-list values, so the key and value types are `NSString` and `AnyObject`.
    Some(unsafe { Retained::cast_unchecked(session) })
}

/// CoreGraphics' unique id of this login session; a logout or restart
/// gives the next session another. Empty when it has none.
pub(crate) fn session_uuid() -> String {
    let Some(session) = session_dictionary() else {
        return String::new();
    };
    session
        .objectForKey(&NSString::from_str("CGSSessionUniqueSessionUUID"))
        .and_then(|v| v.downcast::<NSString>().ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn session_flag(session: &NSDictionary<NSString, AnyObject>, key: &str) -> bool {
    session
        .objectForKey(&NSString::from_str(key))
        .and_then(|v| v.downcast::<NSNumber>().ok())
        .is_some_and(|n| n.boolValue())
}

/// Read both input gates from one live snapshot. Missing console ownership
/// blocks input, including during fast user switching.
pub(crate) fn session_input_flags() -> (bool, bool) {
    session_dictionary().map_or((false, false), |session| {
        (
            session_flag(&session, "CGSSessionScreenIsLocked"),
            session_flag(&session, "kCGSSessionOnConsoleKey"),
        )
    })
}

/// Whether the user's session shows the lock screen. macOS then blocks
/// input to apps and lists no windows, so nothing on a display works.
pub(crate) fn screen_locked() -> bool {
    session_dictionary().is_some_and(|s| session_flag(&s, "CGSSessionScreenIsLocked"))
}

const NOTIFY_STATUS_OK: u32 = 0;

unsafe extern "C" {
    fn notify_register_check(name: *const std::ffi::c_char, out_token: *mut i32) -> u32;
    fn notify_get_state(token: i32, state64: *mut u64) -> u32;
    safe fn notify_cancel(token: i32) -> u32;
}

/// Read a Darwin `notifyd` 64-bit state key without leaking a token.
fn notify_state(name: &std::ffi::CStr) -> Option<u64> {
    let mut token: i32 = 0;
    // SAFETY: `name` is a NUL-terminated C string that outlives the call and `token` is a live `i32` the call writes the new token into.
    if unsafe { notify_register_check(name.as_ptr(), &raw mut token) } != NOTIFY_STATUS_OK {
        return None;
    }
    let mut state: u64 = 0;
    // SAFETY: `token` was just registered (the check above passed) and `state` is a live `u64` the call writes through.
    let status = unsafe { notify_get_state(token, &raw mut state) };
    // Best effort: the token is ours and a failed cancel only leaks it.
    notify_cancel(token);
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
pub(crate) fn lock_shield_state() -> agent_screen_model::diagnostics::LockShieldState {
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

/// Topmost window receiving pointer input at global top-left point `at`
/// according to WindowServer (`SLSFindWindowAndOwner`), skipping click-through
/// overlays such as the Dock's transparent layer-20 surface, macOS Screenshot
/// HUD, and notch overlays. Returns `None` only when SkyLight's symbol cannot
/// be loaded or returns an error; returns `Some(0)` when no window accepts
/// input at `at`. Any thread.
pub(crate) fn hit_window_at(at: (f64, f64)) -> Option<u32> {
    use std::ffi::c_void;
    type MainConn = unsafe extern "C" fn() -> i32;
    type FindWin = unsafe extern "C" fn(
        i32,
        i32,
        i32,
        i32,
        *const objc2_core_foundation::CGPoint,
        *mut objc2_core_foundation::CGPoint,
        *mut u32,
        *mut i32,
    ) -> i32;
    struct HitCalls {
        main_connection: MainConn,
        find: FindWin,
    }
    static CALLS: std::sync::OnceLock<Option<HitCalls>> = std::sync::OnceLock::new();
    let calls = CALLS
        .get_or_init(|| {
            let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
            // SAFETY: `path` is a NUL-terminated C string literal.
            let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
            if lib.is_null() {
                return None;
            }
            let find = |name: &std::ffi::CStr| {
                // SAFETY: `lib` is a live dlopen handle kept for process life and `name` is NUL-terminated.
                let sym = unsafe { libc::dlsym(lib, name.as_ptr()) };
                (!sym.is_null()).then_some(sym)
            };
            // SAFETY: `SLSMainConnectionID` and `SLSFindWindowAndOwner` match the documented SkyLight C ABI;
            // failed lookups return early so no null pointer is transmuted.
            unsafe {
                Some(HitCalls {
                    main_connection: std::mem::transmute::<*mut c_void, MainConn>(find(
                        c"SLSMainConnectionID",
                    )?),
                    find: std::mem::transmute::<*mut c_void, FindWin>(find(
                        c"SLSFindWindowAndOwner",
                    )?),
                })
            }
        })
        .as_ref()?;
    let pt = objc2_core_foundation::CGPoint::new(at.0, at.1);
    let mut out_pt = objc2_core_foundation::CGPoint::default();
    let mut wid: u32 = 0;
    let mut owner_cid: i32 = 0;
    // SAFETY: `calls` holds valid SkyLight function pointers and every out pointer references a live stack local.
    let err = unsafe {
        let cid = (calls.main_connection)();
        (calls.find)(
            cid,
            0,
            1,
            0,
            &raw const pt,
            &raw mut out_pt,
            &raw mut wid,
            &raw mut owner_cid,
        )
    };
    (err == 0).then_some(wid)
}

#[cfg(all(test, debug_assertions))]
mod stage_tests {
    use super::*;

    #[test]
    fn the_user_stage_role_ends_with_its_display_or_connection() {
        debug_user_stage(7, 11);
        clear_user_stage(8);
        clear_user_stage_connection(12);
        assert_eq!(*DEBUG_USER_STAGE.lock(), Some((7, 11)));
        clear_user_stage(7);
        assert_eq!(*DEBUG_USER_STAGE.lock(), None);
        debug_user_stage(7, 11);
        clear_user_stage_connection(11);
        assert_eq!(*DEBUG_USER_STAGE.lock(), None);
    }

    #[test]
    fn notify_state_reads_lock_shield_key_cleanly() {
        let _ = notify_state(c"com.apple.sessionagent.shieldWindowIsShowing");
        let _ = lock_shield_state();
    }
}
