use super::KEY_AT_PRESS;
use crate::mac::{
    cg,
    clock::{Capture, Stamp},
    native,
};
use agent_screen_model::viewer_press::MenuPress;
use objc2_app_kit::{NSEvent, NSEventType};
thread_local! { static MENU: std::cell::RefCell<MenuPress> = std::cell::RefCell::default(); }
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

pub(super) fn dismissed_menu(button: usize) -> bool {
    MENU_CLICKS.lock().get(button) == Some(&MenuClick::Dismissed)
}
#[derive(Default)]
pub(super) struct HitTest {
    down_button: Option<usize>,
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

    pub(super) fn unobstructed(
        &mut self,
        window: u32,
        at: (f64, f64),
    ) -> Option<crate::model::Rect> {
        self.result = cg::above(window, at);
        let probe = self.result.as_ref()?;
        if let Some(button) = self.down_button
            && probe.menu
            && probe.bounds.contains(at)
        {
            MENU_CLICKS.lock()[button] = MenuClick::Dismissed;
        }
        (!probe.covered && !probe.menu).then_some(probe.bounds)
    }

    pub(super) fn take(&mut self) -> Option<cg::WindowProbe> {
        self.result.take()
    }
}
/// The Portal's tap, to enable it again after macOS disables it.
struct PortalTap(objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>);

// SAFETY: a mach port is a kernel object; enabling the tap and asking whether it is enabled work from any thread.
unsafe impl Send for PortalTap {}

// SAFETY: same as `Send`: the port is only enabled or queried, and the kernel serializes that.
unsafe impl Sync for PortalTap {}

static PORTAL_TAP: std::sync::OnceLock<PortalTap> = std::sync::OnceLock::new();

/// Whether the Portal's tap is installed and enabled.
pub(crate) fn portal_tap_active() -> bool {
    PORTAL_TAP
        .get()
        .is_some_and(|tap| objc2_core_graphics::CGEvent::tap_is_enabled(&tap.0))
}

pub(crate) fn install_portal_tap() {
    use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_core_graphics::{
        CGEvent, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    };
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
        .name("viewer-portal".into())
        .spawn(move || {
            // SAFETY: This sets only the current event tap thread's QoS with
            // a valid class and relative priority. WindowServer waits on it.
            unsafe {
                libc::pthread_set_qos_class_self_np(
                    libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE,
                    0,
                );
            }
            // SAFETY: `portal_event` matches the tap callback signature and takes no context, so the null context is never read.
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(portal_event),
                    std::ptr::null_mut(),
                )
            }) else {
                tracing::warn!("viewer: Portal unavailable; pointer routing is unavailable");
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
            if PORTAL_TAP.set(PortalTap(tap)).is_err() {
                tracing::debug!("viewer: the Portal tap was already set");
            }
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        tracing::warn!("viewer: Portal unavailable: {error}");
    }
}

/// The Give menu opened or closed: a press on the picture closes it
/// meanwhile, and goes nowhere.
pub(crate) fn set_menu_open(open: bool) {
    MENU.with_borrow_mut(|menu| menu.set_open(open));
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
    let take = MENU.with_borrow_mut(|menu| menu.take(phase, button, || inside));
    if take == MenuTake::Close {
        native::send(native::Native::PressOutsideMenu);
    }
    take != MenuTake::Pass
}

unsafe extern "C-unwind" fn portal_event(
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
        tracing::warn!("viewer: Portal tap disabled ({kind:?}); enabling it again");
        MENU_CLICKS.lock().fill(MenuClick::Normal);
        super::portal::force_exit("tap disabled");
        if let Some(tap) = PORTAL_TAP.get() {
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
    restore_before_input(kind, cg, timestamp);
    event.as_ptr()
}
fn restore_before_input(
    kind: objc2_core_graphics::CGEventType,
    event: &objc2_core_graphics::CGEvent,
    timestamp: Stamp,
) {
    use agent_screen_model::pointer_turn::PointerInput;
    use objc2_core_graphics::{CGEvent, CGEventField as F, CGEventType as T};
    let location = CGEvent::location(Some(event));
    let at = (location.x, location.y);
    let input = match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            let delta = (
                CGEvent::double_value_field(Some(event), F::MouseEventDeltaX),
                CGEvent::double_value_field(Some(event), F::MouseEventDeltaY),
            );
            if kind == T::MouseMoved {
                PointerInput::Hover(delta)
            } else {
                PointerInput::Motion(delta)
            }
        }
        _ => PointerInput::Other,
    };
    if let Some((x, y)) = crate::mac::real_input::remap_after_exit(input, timestamp, at) {
        CGEvent::set_location(Some(event), objc2_core_foundation::CGPoint::new(x, y));
    }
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
