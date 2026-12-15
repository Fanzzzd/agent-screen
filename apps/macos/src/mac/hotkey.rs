//! The Stop chord, ⌃⌥⌘. (ADR 0025): registered with `RegisterEventHotKey`
//! while the mode is Auto or YOLO, and unregistered in Ask so no other app
//! loses the chord. During an armed hold or a key hold that tap sees the
//! chord first (`armed_hold`, `key_hold`); each sends `Native::StopChord`.
//! Main thread.

use agent_screen_model::autonomy::{Mode, PERIOD_KEYCODE};
use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

type Handler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: u32,
        list: *const EventTypeSpec,
        user: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
}

/// 'keyb', kEventHotKeyPressed.
const CLASS_KEYBOARD: u32 = 0x6b65_7962;
const HOT_KEY_PRESSED: u32 = 5;
const SIGNATURE: u32 = 0x4153_7374;

bitflags::bitflags! {
    /// Carbon modifier bits (`cmdKey`, `optionKey`, `controlKey`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CarbonModifiers: u32 {
        const CMD = 1 << 8;
        const OPTION = 1 << 11;
        const CONTROL = 1 << 12;
    }
}

thread_local! {
    static HOTKEY: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
    static HANDLER: Cell<bool> = const { Cell::new(false) };
}

static REGISTERED: AtomicBool = AtomicBool::new(false);
static GRANT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the chord is registered, for `debugAutonomy`.
pub(crate) fn registered() -> bool {
    REGISTERED.load(Ordering::Acquire)
}

unsafe extern "C" fn pressed(_next: *mut c_void, _event: *mut c_void, _user: *mut c_void) -> i32 {
    tracing::info!("autonomy: the Stop chord");
    super::native::send(super::native::Native::StopChord);
    0
}

/// Register the chord while Auto/YOLO is active or while an Input Grant
/// runs in Ask mode; unregister it once Ask is idle so other apps keep it.
pub(crate) fn sync(mode: Mode) {
    sync_want(mode.acts() || GRANT_ACTIVE.load(Ordering::Acquire));
}

/// Track whether an Input Grant is currently running so Ask-mode grants
/// (including User Display direct input) also honor the Stop chord.
pub(crate) fn set_grant_active(active: bool) {
    GRANT_ACTIVE.store(active, Ordering::Release);
    sync(crate::autonomy::mode());
}

fn sync_want(want: bool) {
    if objc2::MainThreadMarker::new().is_none() {
        return;
    }
    let current = HOTKEY.with(Cell::get);
    if want != current.is_null() {
        return;
    }
    if !want {
        // SAFETY: `current` is non-null here (`want != current.is_null()` held with `want` false), so it is the
        // reference RegisterEventHotKey wrote to HOTKEY on this main thread, and it is cleared right after this call.
        let status = unsafe { UnregisterEventHotKey(current) };
        if status != 0 {
            tracing::warn!("autonomy: the Stop chord could not be unregistered: {status}");
        }
        HOTKEY.with(|h| h.set(std::ptr::null_mut()));
        REGISTERED.store(false, Ordering::Release);
        tracing::info!("autonomy: the Stop chord is unregistered");
        return;
    }
    // SAFETY: takes no arguments and only reads Carbon's process-wide event target; main thread only, as `sync_want` checked above.
    let target = unsafe { GetApplicationEventTarget() };
    if !HANDLER.with(Cell::get) {
        let spec = EventTypeSpec {
            class: CLASS_KEYBOARD,
            kind: HOT_KEY_PRESSED,
        };
        // SAFETY: `target` is the application event target just fetched. `pressed` has the `EventHandlerProcPtr`
        // signature. `&raw const spec` points to one live `EventTypeSpec`, matching the count of 1, and Carbon copies
        // it before returning. The user-data and out pointers are allowed to be null.
        let status = unsafe {
            InstallEventHandler(
                target,
                pressed,
                1,
                &raw const spec,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            tracing::warn!("autonomy: the Stop chord's handler failed: {status}");
            return;
        }
        HANDLER.with(|h| h.set(true));
    }
    let mut hotkey = std::ptr::null_mut();
    // SAFETY: `target` is the application event target. The id is passed by value, and `&raw mut hotkey` points to a
    // live local that Carbon fills with the registration reference before returning.
    let status = unsafe {
        RegisterEventHotKey(
            u32::from(PERIOD_KEYCODE),
            (CarbonModifiers::CMD | CarbonModifiers::OPTION | CarbonModifiers::CONTROL).bits(),
            EventHotKeyId {
                signature: SIGNATURE,
                id: 1,
            },
            target,
            0,
            &raw mut hotkey,
        )
    };
    if status != 0 || hotkey.is_null() {
        tracing::warn!("autonomy: the Stop chord could not be registered: {status}");
        return;
    }
    HOTKEY.with(|h| h.set(hotkey));
    REGISTERED.store(true, Ordering::Release);
    tracing::info!("autonomy: the Stop chord is registered");
}
