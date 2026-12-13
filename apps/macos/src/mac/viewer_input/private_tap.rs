use super::events::{handle, pressed_viewer};

use super::release::{release_lost_press_after_disable, release_lost_press_matching};
use super::{KEY_AT_PRESS, MENU, STATE, TAKEN_EPOCH};
use super::{PressedButton, State, window_at, window_number};

use crate::mac::{cg, native};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use std::cell::Cell;
use std::ptr::NonNull;

/// Reset private-tap menu tracking after a synthetic mouse release.
pub(super) fn clear_menu_press_matching(only_button: Option<PressedButton>) {
    MENU.with(|m| {
        let mut menu = m.get();
        menu.lost_release(only_button.map(|b| b.number));
        m.set(menu);
    });
}

// MARK: Private press

/// The Viewer's window number and its picture, in points from the window's
/// top-left corner, for the private press's thread. None while the Viewer
/// shows no display or the sheet covers it.
/// Shared private-tap picture, held-button mask, and generation epoch so
/// switching displays, closing the Viewer, blocking with a modal sheet, or
/// ending Takeover invalidates in-flight private-tap presses and late releases
/// atomically without holding any lock across WindowServer calls.
pub(super) struct PrivateTapGate {
    pub(super) epoch: u64,
    picture: Option<(u32, [f64; 4])>,
    pub(super) held: u8,
    button_epoch: [u64; 3],
}

impl PrivateTapGate {
    pub(super) const fn new() -> Self {
        Self {
            epoch: 1,
            picture: None,
            held: 0,
            button_epoch: [0; 3],
        }
    }

    pub(super) fn publish(&mut self, picture: Option<(u32, [f64; 4])>, bump: bool) {
        if bump {
            self.bump_and_clear_held();
        }
        self.picture = picture;
    }

    fn bump_and_clear_held(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        self.held = 0;
        self.button_epoch = [0; 3];
        self.epoch
    }

    fn clear_button(&mut self, slot: usize, bit: u8) {
        self.held &= !bit;
        self.button_epoch[slot] = 0;
    }

    pub(super) fn on_tap_down(&mut self, slot: usize, bit: u8, expected_epoch: u64) -> Option<u64> {
        self.clear_button(slot, bit);
        if self.epoch != expected_epoch || self.picture.is_none() {
            return None;
        }
        self.held |= bit;
        self.button_epoch[slot] = self.epoch;
        Some(self.epoch)
    }

    pub(super) fn on_tap_follow(&mut self, slot: usize, bit: u8, is_up: bool) -> Option<u64> {
        if self.held & bit == 0 {
            return None;
        }
        let ep = self.button_epoch[slot];
        if is_up {
            self.clear_button(slot, bit);
        }
        if ep != self.epoch {
            self.clear_button(slot, bit);
            return None;
        }
        Some(ep)
    }

    pub(super) fn on_tap_disabled(&mut self) -> Option<u64> {
        if self.held == 0 {
            return None;
        }
        Some(self.bump_and_clear_held())
    }

    pub(super) fn accept_taken(&self, taken_epoch: u64) -> bool {
        taken_epoch == self.epoch
    }
}

pub(super) static PRIVATE_GATE: std::sync::Mutex<PrivateTapGate> =
    std::sync::Mutex::new(PrivateTapGate::new());

pub(super) fn bump_private_tap() -> u64 {
    PRIVATE_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .bump_and_clear_held()
}

/// Taken presses the main thread hasn't handled yet. Handling one makes the
/// Viewer key and Agent Screen the front process, so a key typed right
/// after it waits for that, as it did while the tap ran on the main thread.
#[expect(
    clippy::mutex_integer,
    reason = "the count pairs with PRIVATE_DONE's condvar, which waits on a Mutex"
)]
static PRIVATE_PENDING: std::sync::Mutex<u32> = std::sync::Mutex::new(0);

static PRIVATE_DONE: std::sync::Condvar = std::sync::Condvar::new();

/// The longest a key waits for the presses before it.
const KEY_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The private press's tap, to enable it again after macOS disables it.
struct PrivateTap(objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>);

// SAFETY: a mach port is a kernel object; enabling the tap and asking whether
// it is enabled work from any thread.
unsafe impl Send for PrivateTap {}

// SAFETY: same as `Send`: the port is only enabled or queried, and the kernel
// serializes that.
unsafe impl Sync for PrivateTap {}

static PRIVATE_TAP: std::sync::OnceLock<PrivateTap> = std::sync::OnceLock::new();

/// Tell the private press's thread where the picture is now, optionally
/// bumping the epoch and clearing held buttons under the same lock acquisition
/// so the tap can never snapshot an old picture paired with a new epoch.
pub(super) fn publish_picture_and_bump(s: &State, bump: bool) {
    let picture = (s.window != 0 && !s.blocked && s.display.is_some())
        .then_some(s.content)
        .flatten()
        .and_then(|content| {
            let window = window_at(s.window)?;
            Some((window_number(window), content))
        });
    PRIVATE_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .publish(picture, bump);
}

/// Whether the private press's tap is installed and enabled.
pub(crate) fn private_press() -> bool {
    PRIVATE_TAP
        .get()
        .is_some_and(|tap| objc2_core_graphics::CGEvent::tap_is_enabled(&tap.0))
}

/// Take the user's presses on the Viewer's picture before WindowServer
/// routes them, and hand them to the Viewer's handler. A press routed to
/// Agent Screen also reaches every other app's global event monitor as a
/// click outside it, and a Qt pop-up, such as WeCom's search results,
/// closes on one: the press then hit the window under the closed list.
/// Taken here, no other app sees the press (ADR 0014).
///
/// The tap runs on its own thread and decides from the published picture
/// and one window list call, so no mouse event on the Mac waits for Agent
/// Screen's main thread. A press passes where another window covers the
/// picture and while a menu is open, which the press then closes. Installed
/// after `real_input::watch`, so this tap runs first; it tells that observer
/// about each press it swallows right on the tap thread so stale main-thread
/// drops can never hide a release from `real_input`.
pub(crate) fn install_private_press() {
    use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_core_graphics::{
        CGEvent, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    };
    // To tell a problem the tap causes from one it fixes.
    if std::env::var("AGENTSCREEN_NO_PRIVATE_PRESS").as_deref() == Ok("1") {
        log::info!("viewer: private press off (AGENTSCREEN_NO_PRIVATE_PRESS)");
        return;
    }
    let kinds = [
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ];
    let keys = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    let mask = kinds
        .iter()
        .chain(&keys)
        .fold(0, |mask, kind| mask | (1_u64 << kind.0));
    let spawned = std::thread::Builder::new()
        .name("private-press".into())
        .spawn(move || {
            // SAFETY: `private_press_seen` matches the tap callback signature and
            // takes no context, so the null context is never read.
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(private_press_seen),
                    std::ptr::null_mut(),
                )
            }) else {
                log::warn!(
                    "viewer: private press unavailable; other apps see presses in the Viewer"
                );
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                return;
            };
            // SAFETY: `kCFRunLoopDefaultMode` is a constant CFString that CoreFoundation
            // initializes before any code runs.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            CGEvent::tap_enable(&tap, true);
            if PRIVATE_TAP.set(PrivateTap(tap)).is_err() {
                log::debug!("viewer: the private press tap was already set");
            }
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        log::warn!("viewer: private press unavailable: {error}");
    }
}

/// The Give menu opened or closed: a press on the picture closes it
/// meanwhile, and goes nowhere.
pub(crate) fn set_menu_open(open: bool) {
    MENU.with(|m| {
        let mut menu = m.get();
        menu.set_open(open);
        m.set(menu);
    });
}

/// Whether the Viewer was key right before the latest press on it, once.
pub(crate) fn key_before_press() -> Option<bool> {
    KEY_AT_PRESS.take()
}

pub(super) fn event_button(event: &NSEvent) -> Option<PressedButton> {
    match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged | NSEventType::LeftMouseUp => {
            Some(PressedButton::LEFT)
        }
        NSEventType::RightMouseDown
        | NSEventType::RightMouseDragged
        | NSEventType::RightMouseUp => Some(PressedButton::RIGHT),
        NSEventType::OtherMouseDown
        | NSEventType::OtherMouseDragged
        | NSEventType::OtherMouseUp => Some(PressedButton::other(event.buttonNumber() as i64)),
        _ => None,
    }
}

/// Whether the Give menu takes this mouse event: a press on the picture
/// while it is open, which closes it, and that press's drags and release.
pub(super) fn menu_takes(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    use agent_screen_model::viewer_press::{MenuTake, Phase};
    let Some(button) = event_button(event) else {
        return false;
    };
    let phase = match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            Phase::Down
        }
        NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => Phase::Drag,
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            Phase::Up
        }
        _ => return false,
    };
    let mut menu = MENU.with(Cell::get);
    let take = menu.take(phase, button.number, || {
        pressed_viewer(event, mtm).is_some()
    });
    MENU.with(|m| m.set(menu));
    if take == MenuTake::Close {
        native::send(native::Native::PressOutsideMenu);
    }
    take != MenuTake::Pass
}

/// A mouse event the private press took, for the main thread.
#[derive(Clone, Copy)]
struct Taken {
    pub(super) kind: NSEventType,
    pub(super) button: PressedButton,
    /// Global top-left points.
    pub(super) at: (f64, f64),
    clicks: i64,
    pub(super) flags: u64,
    /// Nanoseconds since startup.
    timestamp: u64,
    /// Private-tap epoch when the tap accepted this event.
    pub(super) epoch: u64,
}

// SAFETY: plain values with no pointers or thread-bound state.
unsafe impl Send for Taken {}

/// Runs on the private press's thread.
unsafe extern "C-unwind" fn private_press_seen(
    _proxy: objc2_core_graphics::CGEventTapProxy,
    kind: objc2_core_graphics::CGEventType,
    event: NonNull<objc2_core_graphics::CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut objc2_core_graphics::CGEvent {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        log::warn!("viewer: private press tap disabled ({kind:?}); enabling it again");
        // Releases went by unseen meanwhile. A press still open never hears
        // its release: the main thread ends it, or the target keeps its
        // button down and every key waits behind a list's press (#287).
        let lost_epoch = PRIVATE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_tap_disabled();
        if let Some(epoch) = lost_epoch {
            dispatch2::DispatchQueue::main()
                .exec_async(move || release_lost_press_after_disable(epoch));
        }
        if let Some(tap) = PRIVATE_TAP.get() {
            CGEvent::tap_enable(&tap.0, true);
        }
        return event.as_ptr();
    }
    // SAFETY: the tap passes a non-null, live event that outlives this callback.
    let cg = unsafe { event.as_ref() };
    // Input Agent Screen posts for an Input Loan is not the user's.
    if CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData)
        == crate::mac::real_input::TAG
    {
        return event.as_ptr();
    }
    if matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) {
        wait_for_presses();
        return event.as_ptr();
    }
    let Some(press) = private_kind(kind, cg) else {
        return event.as_ptr();
    };
    let location = CGEvent::location(Some(cg));
    let at = (location.x, location.y);
    let epoch = if press.down {
        let snapshot = {
            let g = PRIVATE_GATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.picture.map(|(w, c)| (w, c, g.epoch))
        };
        let Some((pic_window, pic_content, pic_epoch)) = snapshot else {
            PRIVATE_GATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_button(press.slot, press.bit);
            return event.as_ptr();
        };
        if !point_on_picture(pic_window, pic_content, at) {
            PRIVATE_GATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear_button(press.slot, press.bit);
            return event.as_ptr();
        }
        let Some(ep) = PRIVATE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_tap_down(press.slot, press.bit, pic_epoch)
        else {
            return event.as_ptr();
        };
        ep
    } else {
        let Some(ep) = PRIVATE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_tap_follow(press.slot, press.bit, is_release(press.kind))
        else {
            return event.as_ptr();
        };
        ep
    };
    let timestamp = CGEvent::timestamp(Some(cg));
    // Inform `real_input` right here with the button number and HID timestamp
    // before swallowing, so stale drops never hide a release and older passed
    // events on the passive observer thread never clobber newer presses.
    crate::mac::real_input::user_event_at(kind, press.button.number, timestamp);
    let taken = Taken {
        kind: press.kind,
        button: press.button,
        at,
        clicks: CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventClickState),
        flags: CGEvent::flags(Some(cg)).0,
        timestamp,
        epoch,
    };
    let hold = KeyHold::new();
    dispatch2::DispatchQueue::main().exec_async(move || {
        private_taken(taken);
        drop(hold);
    });
    std::ptr::null_mut()
}

pub(super) fn is_release(kind: NSEventType) -> bool {
    matches!(
        kind,
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp
    )
}

/// Keys wait, as behind a press not handled yet, while this lives.
pub(super) struct KeyHold;

impl KeyHold {
    pub(super) fn new() -> Self {
        *PRIVATE_PENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for KeyHold {
    fn drop(&mut self) {
        let mut pending = PRIVATE_PENDING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *pending = pending.saturating_sub(1);
        PRIVATE_DONE.notify_all();
    }
}

/// Hold a key on the tap's thread until the main thread has handled the
/// presses taken before it, for at most `KEY_WAIT`.
fn wait_for_presses() {
    let pending = PRIVATE_PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *pending == 0 {
        return;
    }
    let (pending, waited) = PRIVATE_DONE
        .wait_timeout_while(pending, KEY_WAIT, |p| *p > 0)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if waited.timed_out() {
        log::debug!(
            "viewer: a key went on with {} press(es) not handled yet",
            *pending
        );
    }
}

/// Whether a press at `at`, in global top-left points, lands on the
/// Viewer's picture with nothing over it, and no menu is open: an open menu
/// closes on a press anywhere and takes it.
fn point_on_picture(window: u32, [cx, cy, cw, ch]: [f64; 4], at: (f64, f64)) -> bool {
    let Some((bounds, covered, menu)) = cg::above(window, at) else {
        return false;
    };
    let picture = crate::model::Rect {
        x: bounds.x + cx,
        y: bounds.y + cy,
        width: cw,
        height: ch,
    };
    if !picture.contains(at) {
        return false;
    }
    // On the picture but passed on: say why, as other apps see this press.
    if menu || covered {
        log::debug!(
            "viewer: a press on the picture passes: {}",
            if menu {
                "a menu is open"
            } else {
                "a window covers it"
            }
        );
        return false;
    }
    true
}

/// The main thread's half: the press goes to the Viewer's handler, or to
/// the Viewer's window as AppKit would have sent it when the handler lets
/// it go. Stale events from an older display/sheet/takeover epoch are dropped.
fn private_taken(taken: Taken) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if !PRIVATE_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .accept_taken(taken.epoch)
    {
        return;
    }
    // AppKit drops a press outside a modal window, and so does this. A
    // release dropped here still releases a matching held button and list hold.
    let modal = objc2_app_kit::NSApplication::sharedApplication(mtm)
        .modalWindow()
        .is_some();
    let Some((window, ns)) = (!modal).then(|| viewer_event(&taken)).flatten() else {
        if is_release(taken.kind) {
            release_lost_press_matching(taken.epoch, Some(taken.button));
        }
        return;
    };
    native::report_mouse(&ns);
    TAKEN_EPOCH.with(|e| e.set(Some(taken.epoch)));
    let handled = handle(&ns, mtm);
    TAKEN_EPOCH.with(|e| e.set(None));
    if !handled {
        window.sendEvent(&ns);
    }
}

/// One mouse event the private press may take.
struct PrivateKind {
    pub(super) kind: NSEventType,
    pub(super) button: PressedButton,
    slot: usize,
    bit: u8,
    pub(super) down: bool,
}

fn private_kind(
    kind: objc2_core_graphics::CGEventType,
    cg: &objc2_core_graphics::CGEvent,
) -> Option<PrivateKind> {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventType as T};
    let (kind, button, down) = match kind {
        T::LeftMouseDown => (NSEventType::LeftMouseDown, PressedButton::LEFT, true),
        T::LeftMouseDragged => (NSEventType::LeftMouseDragged, PressedButton::LEFT, false),
        T::LeftMouseUp => (NSEventType::LeftMouseUp, PressedButton::LEFT, false),
        T::RightMouseDown => (NSEventType::RightMouseDown, PressedButton::RIGHT, true),
        T::RightMouseDragged => (NSEventType::RightMouseDragged, PressedButton::RIGHT, false),
        T::RightMouseUp => (NSEventType::RightMouseUp, PressedButton::RIGHT, false),
        T::OtherMouseDown | T::OtherMouseDragged | T::OtherMouseUp => {
            // Only swallow middle button (number 2): `NSEvent::mouseEventWithType:...`
            // always reconstructs `OtherMouse*` with `buttonNumber == 2`, so auxiliary
            // buttons (4/5, number >= 3) pass through to AppKit unmodified and keep
            // their exact `buttonNumber` on both Viewer and fallback paths.
            if CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber) != 2 {
                return None;
            }
            let (ns, down) = match kind {
                T::OtherMouseDown => (NSEventType::OtherMouseDown, true),
                T::OtherMouseDragged => (NSEventType::OtherMouseDragged, false),
                _ => (NSEventType::OtherMouseUp, false),
            };
            (ns, PressedButton::other(2), down)
        }
        _ => return None,
    };
    let slot = usize::try_from(button.number).unwrap_or(0);
    Some(PrivateKind {
        kind,
        button,
        slot,
        bit: 1u8 << slot,
        down,
    })
}

/// Nanoseconds as the seconds `NSEvent` timestamps use.
#[expect(
    clippy::cast_precision_loss,
    reason = "an event timestamp in ns since startup stays far below 2^53"
)]
fn nanos_to_secs(nanos: u64) -> f64 {
    nanos as f64 / 1e9
}

/// The taken event as the `NSEvent` AppKit would have made of it for the
/// Viewer's window, with that window. None once the Viewer shows no display.
fn viewer_event(taken: &Taken) -> Option<(Retained<NSWindow>, Retained<NSEvent>)> {
    let viewer = STATE.with(|s| {
        s.try_borrow()
            .ok()
            .filter(|s| s.window != 0 && s.display.is_some())
            .map(|s| s.window)
    })?;
    let window: Retained<NSWindow> = window_at(viewer)?.retain();
    let top = cg::display_bounds(cg::main_display()).height;
    let cocoa = objc2_foundation::NSPoint::new(taken.at.0, top - taken.at.1);
    let frame = window.frame();
    let at = objc2_foundation::NSPoint::new(cocoa.x - frame.origin.x, cocoa.y - frame.origin.y);
    let flags = NSEventModifierFlags::from_bits_retain(usize::try_from(taken.flags).unwrap_or(0));
    let pressure = if is_release(taken.kind) { 0.0 } else { 1.0 };
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        taken.kind,
        at,
        flags,
        nanos_to_secs(taken.timestamp),
        window.windowNumber(),
        None,
        0,
        isize::try_from(taken.clicks).unwrap_or(1),
        pressure,
    )?;
    Some((window, event))
}
