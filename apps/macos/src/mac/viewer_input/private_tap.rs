use super::events::handle_admitted;
use super::release::{release_lost_press_after_disable, release_lost_press_matching};
use super::{GESTURE, KEY_AT_PRESS, STATE};
use super::{State, window_at, window_number};
use agent_screen_model::viewer_gesture::{Admission, Picture, TapPoint};

use crate::mac::{
    cg,
    clock::{Capture, Stamp},
    cursor_guard::with_pointer_layout,
    native,
};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use parking_lot::Mutex;
use std::ptr::NonNull;

// AppKit can repost the dismissal with a new timestamp, then synthesize
// both clicks in the destination app if its first Down has clickCount 2.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum MenuClick {
    #[default]
    Normal,
    Dismissed,
    Skip(i64),
}

impl MenuClick {
    fn down(&mut self, count: i64) {
        *self = match *self {
            _ if count <= 1 => Self::Normal,
            Self::Dismissed => Self::Skip(count - 1),
            other => other,
        };
    }

    fn delivered(self, count: i64) -> i64 {
        match self {
            Self::Skip(n) if count > 1 => (count - n).max(1),
            _ => count,
        }
    }
}

static MENU_CLICKS: Mutex<[MenuClick; 32]> = Mutex::new([MenuClick::Normal; 32]);

pub(super) fn dismissed_menu(button: i64) -> bool {
    usize::try_from(button).is_ok_and(|b| MENU_CLICKS.lock().get(b) == Some(&MenuClick::Dismissed))
}

/// One event can pass from the portal to private click forwarding. Never
/// reuse a result for a different point, window, or subsequent event.
#[derive(Default)]
pub(super) struct HitTest {
    down_button: Option<usize>,
    window: u32,
    at: (f64, f64),
    result: Option<cg::WindowProbe>,
}

impl HitTest {
    fn route(
        &mut self,
        kind: objc2_core_graphics::CGEventType,
        cg: &objc2_core_graphics::CGEvent,
        capture: Capture,
    ) -> Option<bool> {
        use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
        let other = matches!(
            kind,
            CGEventType::OtherMouseDown | CGEventType::OtherMouseUp
        );
        let number = if other {
            CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber)
        } else {
            0
        };
        let Some((down, button)) = crate::mac::real_input::button_slot_change(kind, number) else {
            return super::portal::handle_hid_event(kind, cg, capture, self);
        };
        let count = CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventClickState);
        let delivered = {
            let mut clicks = MENU_CLICKS.lock();
            if down {
                clicks[button].down(count);
                self.down_button = Some(button);
            }
            clicks[button].delivered(count)
        };
        let swallow = super::portal::handle_hid_event(kind, cg, capture, self)?;
        if !swallow && delivered != count && super::portal::is_active() {
            tracing::debug!("viewer: menu adjusted click count {count} to {delivered}");
            CGEvent::set_integer_value_field(
                Some(cg),
                CGEventField::MouseEventClickState,
                delivered,
            );
        }
        Some(swallow)
    }

    fn above(&mut self, window: u32, at: (f64, f64)) -> Option<(crate::model::Rect, bool, bool)> {
        if window == 0 {
            return None;
        }
        if self.window != window || self.at != at {
            self.window = window;
            self.at = at;
            self.result = cg::above(window, at);
            if let Some(button) = self.down_button
                && self
                    .result
                    .as_ref()
                    .is_some_and(|p| p.menu && p.bounds.contains(at))
            {
                MENU_CLICKS.lock()[button] = MenuClick::Dismissed;
            }
        }
        self.result.as_ref().map(|p| (p.bounds, p.covered, p.menu))
    }

    pub(super) fn unobstructed(
        &mut self,
        window: u32,
        at: (f64, f64),
    ) -> Option<crate::model::Rect> {
        let (bounds, covered, menu) = self.above(window, at)?;
        (!covered && !menu).then_some(bounds)
    }

    pub(super) fn take(&mut self) -> Option<cg::WindowProbe> {
        self.result.take()
    }
}

/// Taken presses the main thread hasn't handled yet. Handling one makes the
/// Viewer key and Agent Screen the front process, so a key typed right
/// after it waits for that, as it did while the tap ran on the main thread.
static PRIVATE_PENDING: Mutex<u32> = Mutex::new(0);

static PRIVATE_DONE: parking_lot::Condvar = parking_lot::Condvar::new();

/// The longest a key waits for the presses before it.
const KEY_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The private press's tap, to enable it again after macOS disables it.
struct PrivateTap(objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>);

// SAFETY: a mach port is a kernel object; enabling the tap and asking whether it is enabled work from any thread.
unsafe impl Send for PrivateTap {}

// SAFETY: same as `Send`: the port is only enabled or queried, and the kernel serializes that.
unsafe impl Sync for PrivateTap {}

static PRIVATE_TAP: std::sync::OnceLock<PrivateTap> = std::sync::OnceLock::new();

/// Tell the private press's thread where the picture is now, optionally
/// bumping the epoch and clearing held buttons under the same lock acquisition
/// so the tap can never snapshot an old picture paired with a new epoch.
pub(super) fn publish_picture_and_bump(s: &State, bump: bool) {
    let picture = (s.window != 0 && !s.blocked)
        .then(|| {
            let window = window_at(s.window)?;
            let display = s.display.as_ref()?.0;
            Some(Picture {
                window: window_number(window),
                display,
                content: s.content?,
                height: window.contentView()?.frame().size.height,
                bounds: cg::display_bounds(display),
            })
        })
        .flatten();
    let changed = s.gesture.lock().layout(picture, bump);
    if changed {
        crate::mac::real_input::cancel_release();
    }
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
        tracing::info!("viewer: private press off (AGENTSCREEN_NO_PRIVATE_PRESS)");
        return;
    }
    let kinds = [
        CGEventType::MouseMoved,
        CGEventType::ScrollWheel,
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
            // SAFETY: This sets only the current event tap thread's QoS with
            // a valid class and relative priority. WindowServer waits on it.
            unsafe {
                libc::pthread_set_qos_class_self_np(
                    libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                    0,
                );
            }
            // SAFETY: `private_press_seen` matches the tap callback signature and takes no context, so the null context is never read.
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
                tracing::warn!(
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
            // SAFETY: `kCFRunLoopDefaultMode` is a constant CFString that CoreFoundation initializes before any code runs.
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            CGEvent::tap_enable(&tap, true);
            if PRIVATE_TAP.set(PrivateTap(tap)).is_err() {
                tracing::debug!("viewer: the private press tap was already set");
            }
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        tracing::warn!("viewer: private press unavailable: {error}");
    }
}

/// The Give menu opened or closed: a press on the picture closes it
/// meanwhile, and goes nowhere.
pub(crate) fn set_menu_open(open: bool) {
    GESTURE.lock().set_menu(open);
    if open {
        crate::mac::real_input::cancel_release();
    }
    super::refresh_portal_menu(open);
}

/// Whether the Viewer was key right before the latest press on it, once.
pub(crate) fn key_before_press() -> Option<bool> {
    KEY_AT_PRESS.take()
}

pub(super) fn event_button(event: &NSEvent) -> Option<i64> {
    match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged | NSEventType::LeftMouseUp => {
            Some(0)
        }
        NSEventType::RightMouseDown
        | NSEventType::RightMouseDragged
        | NSEventType::RightMouseUp => Some(1),
        NSEventType::OtherMouseDown
        | NSEventType::OtherMouseDragged
        | NSEventType::OtherMouseUp => Some(event.buttonNumber() as i64),
        _ => None,
    }
}

/// Whether the Give menu takes this mouse event: a press on the picture
/// while it is open, which closes it, and that press's drags and release.
pub(super) fn menu_takes(event: &NSEvent, inside: bool) -> bool {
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
    let take = GESTURE.lock().menu(phase, button, inside);
    if take == MenuTake::Close {
        native::send(native::Native::PressOutsideMenu);
    }
    take != MenuTake::Pass
}

/// A mouse event the private press took, for the main thread.
#[derive(Clone, Copy)]
struct Taken {
    pub(super) kind: NSEventType,
    pub(super) button: i64,
    /// Global top-left points.
    pub(super) at: (f64, f64),
    clicks: i64,
    pub(super) flags: u64,
    /// Nanoseconds since startup.
    timestamp: Stamp,
    admission: Admission,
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
        tracing::warn!("viewer: private press tap disabled ({kind:?}); enabling it again");
        // Releases went by unseen meanwhile. A press still open never hears
        // its release: the main thread ends it, or the target keeps its
        // button down and every key waits behind a list's press (#287).
        MENU_CLICKS.lock().fill(MenuClick::Normal);
        let lost_epoch = GESTURE.lock().disable();
        crate::mac::real_input::cancel_release();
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
    // Input Agent Screen posts or replays is not the user's.
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    if crate::mac::real_input::is_agent_screen_tag(mark) {
        return event.as_ptr();
    }
    if matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) {
        if kind == CGEventType::KeyDown {
            super::portal::on_hid_key_down(cg);
        }
        wait_for_presses();
        return event.as_ptr();
    }
    let capture = Capture::read(cg);
    let mut probe = HitTest::default();
    if let Some(swallow) = probe.route(kind, cg, capture) {
        return if swallow {
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        };
    }
    let timestamp = capture.decoded.unwrap_or(Stamp(std::time::Duration::ZERO));
    let Some(point) = restore_before_input(kind, cg, timestamp) else {
        return std::ptr::null_mut();
    };
    let Some(press) = private_kind(kind, cg) else {
        return event.as_ptr();
    };
    let at = point.location();
    let number = press.button;
    let hit = if press.down {
        let snapshot = GESTURE.lock().snapshot();
        snapshot.and_then(|snapshot| {
            let (picture, _) = snapshot;
            point_on_picture(&mut probe, picture.window, picture.content, at)
                .map(|origin| (snapshot, origin))
        })
    } else {
        None
    };
    let (admission, at, move_cursor) = {
        let mut gesture = GESTURE.lock();
        let receipt = if press.down {
            gesture.capture(number, at, hit)
        } else {
            gesture.follow(number, is_release(press.kind))
        };
        let Some(admission) = receipt else {
            return event.as_ptr();
        };
        with_pointer_layout(|layout| {
            let move_cursor = kind == CGEventType::LeftMouseDragged
                && layout.users.iter().any(|screen| screen.contains(at));
            (
                admission,
                gesture.captured_point(admission, point, layout),
                move_cursor,
            )
        })
    };
    if capture.decoded.is_err() {
        crate::mac::real_input::stop_tracking(admission.token);
    }
    if matches!(kind, CGEventType::LeftMouseDown | CGEventType::LeftMouseUp) {
        crate::mac::real_input::release_log::hid(admission.token, press.down, capture);
    }
    // Inform `real_input` right here with the button number and HID timestamp
    // before swallowing, so stale drops never hide a release and older passed
    // events on the passive observer thread never clobber newer presses.
    // Keep the same ordering key as the passive observer.
    crate::mac::real_input::user_event_at(kind, press.button, capture.decoded.ok());
    let taken = Taken {
        kind: press.kind,
        button: press.button,
        at,
        clicks: CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventClickState),
        flags: CGEvent::flags(Some(cg)).0,
        timestamp,
        admission,
    };
    let hold = KeyHold::new();
    dispatch2::DispatchQueue::main().exec_async(move || {
        private_taken(taken);
        // A menu or modal can consume the down without starting a press.
        if is_release(taken.kind) {
            GESTURE.lock().take_early_up(taken.admission.token);
        }
        drop(hold);
    });
    // Dropping a drag at the HID tap also drops WindowServer's cursor
    // movement. Pass only motion, keeping both button edges private.
    if move_cursor {
        CGEvent::set_type(Some(cg), CGEventType::MouseMoved);
        return event.as_ptr();
    }
    std::ptr::null_mut()
}

fn restore_before_input(
    kind: objc2_core_graphics::CGEventType,
    event: &objc2_core_graphics::CGEvent,
    timestamp: Stamp,
) -> Option<TapPoint> {
    use agent_screen_model::viewer_gesture::PointerInput;
    use objc2_core_graphics::{CGEvent, CGEventField as F, CGEventType as T};
    let location = CGEvent::location(Some(event));
    let at = (location.x, location.y);
    let input = match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            let delta = (
                CGEvent::double_value_field(Some(event), F::MouseEventDeltaX),
                CGEvent::double_value_field(Some(event), F::MouseEventDeltaY),
            );
            if kind == T::LeftMouseDragged {
                PointerInput::LeftDrag(delta)
            } else if kind == T::MouseMoved {
                PointerInput::Hover(delta)
            } else {
                PointerInput::Motion(delta)
            }
        }
        T::LeftMouseDown | T::RightMouseDown | T::OtherMouseDown => PointerInput::Down,
        T::ScrollWheel => PointerInput::Scroll,
        T::LeftMouseUp => PointerInput::LeftUp,
        T::RightMouseUp | T::OtherMouseUp => PointerInput::Up,
        _ => return Some(TapPoint::Raw(at)),
    };
    let point = crate::mac::real_input::interrupt_viewer(input, timestamp, at)?;
    if let TapPoint::Remapped((x, y)) = point {
        CGEvent::set_location(Some(event), objc2_core_foundation::CGPoint::new(x, y));
    }
    Some(point)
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
        *PRIVATE_PENDING.lock() += 1;
        Self
    }
}

impl Drop for KeyHold {
    fn drop(&mut self) {
        let mut pending = PRIVATE_PENDING.lock();
        *pending = pending.saturating_sub(1);
        PRIVATE_DONE.notify_all();
    }
}

/// Hold a key on the tap's thread until the main thread has handled the
/// presses taken before it, for at most `KEY_WAIT`.
fn wait_for_presses() {
    let mut pending = PRIVATE_PENDING.lock();
    if *pending == 0 {
        return;
    }
    let waited = PRIVATE_DONE.wait_while_for(&mut pending, |p| *p > 0, KEY_WAIT);
    if waited.timed_out() {
        tracing::debug!(
            "viewer: a key went on with {} press(es) not handled yet",
            *pending
        );
    }
}

/// Whether a press at `at`, in global top-left points, lands on the
/// Viewer's picture with nothing over it, and no menu is open: an open menu
/// closes on a press anywhere and takes it.
fn point_on_picture(
    probe: &mut HitTest,
    window: u32,
    [cx, cy, cw, ch]: [f64; 4],
    at: (f64, f64),
) -> Option<(f64, f64)> {
    let (bounds, covered, menu) = probe.above(window, at)?;
    let picture = crate::model::Rect {
        x: bounds.x + cx,
        y: bounds.y + cy,
        width: cw,
        height: ch,
    };
    if !picture.contains(at) {
        return None;
    }
    // On the picture but passed on: say why, as other apps see this press.
    if menu || covered {
        tracing::debug!(
            "viewer: a press on the picture passes: {}",
            if menu {
                "a menu is open"
            } else {
                "a window covers it"
            }
        );
        return None;
    }
    Some((bounds.x, bounds.y))
}

/// The main thread's half: the press goes to the Viewer's handler, or to
/// the Viewer's window as AppKit would have sent it when the handler lets
/// it go. Stale events from an older display/sheet/takeover epoch are dropped.
fn private_taken(taken: Taken) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let epoch = GESTURE.lock().epoch();
    if !GESTURE.lock().current(taken.admission.token) {
        return;
    }
    // AppKit drops a press outside a modal window, and so does this. A
    // release dropped here still releases a matching held button and list hold.
    let modal = objc2_app_kit::NSApplication::sharedApplication(mtm)
        .modalWindow()
        .is_some();
    let Some((window, ns)) = (!modal).then(|| viewer_event(&taken)).flatten() else {
        if modal || is_release(taken.kind) {
            release_lost_press_matching(epoch, if modal { None } else { Some(taken.button) });
        }
        return;
    };
    native::report_mouse(&ns);
    let handled = handle_admitted(&ns, mtm, Some(taken.admission));
    if !handled {
        window.sendEvent(&ns);
    }
}

/// One mouse event the private press may take.
struct PrivateKind {
    pub(super) kind: NSEventType,
    pub(super) button: i64,
    pub(super) down: bool,
}

fn private_kind(
    kind: objc2_core_graphics::CGEventType,
    cg: &objc2_core_graphics::CGEvent,
) -> Option<PrivateKind> {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventType as T};
    let (kind, button, down) = match kind {
        T::LeftMouseDown => (NSEventType::LeftMouseDown, 0, true),
        T::LeftMouseDragged => (NSEventType::LeftMouseDragged, 0, false),
        T::LeftMouseUp => (NSEventType::LeftMouseUp, 0, false),
        T::RightMouseDown => (NSEventType::RightMouseDown, 1, true),
        T::RightMouseDragged => (NSEventType::RightMouseDragged, 1, false),
        T::RightMouseUp => (NSEventType::RightMouseUp, 1, false),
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
            (ns, 2, down)
        }
        _ => return None,
    };
    Some(PrivateKind { kind, button, down })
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
    if window_number(&window) != taken.admission.picture.window {
        return None;
    }
    let (x, y) = taken.admission.local(taken.at);
    let at = objc2_foundation::NSPoint::new(x, y);
    let flags = NSEventModifierFlags::from_bits_retain(usize::try_from(taken.flags).unwrap_or(0));
    let pressure = if is_release(taken.kind) { 0.0 } else { 1.0 };
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        taken.kind,
        at,
        flags,
        taken.timestamp.0.as_secs_f64(),
        window.windowNumber(),
        None,
        0,
        isize::try_from(taken.clicks).unwrap_or(1),
        pressure,
    )?;
    Some((window, event))
}

#[test]
fn native_menu_reposts_do_not_reach_the_viewer_or_consume_the_next_press() {
    let mut click = MenuClick::Dismissed;
    click.down(2);
    assert_eq!(click.delivered(2), 1);
    click.down(3);
    assert_eq!(click.delivered(3), 2);
    click.down(1);
    assert_eq!(click, MenuClick::Normal);
    click.down(2);
    assert_eq!(click.delivered(2), 2);
}
