use super::glow::forget_glow_screens;
use super::{Native, forget_menu_bars, keep, send};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSEvent, NSEventMask, NSEventType, NSRunningApplication, NSWindow};
use objc2_foundation::{NSPoint, NSRect, NSString};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

// MARK: Mouse monitors

fn report_user_mouse(kind: NSEventType) -> Option<NSPoint> {
    use NSEventType as T;
    match kind {
        T::LeftMouseDown | T::RightMouseDown => {
            let at @ NSPoint { x, y } = NSEvent::mouseLocation();
            send(Native::MouseDown { x, y });
            if kind == T::LeftMouseDown {
                send(Native::LeftDown { x, y });
            }
            return Some(at);
        }
        T::LeftMouseDragged if !crate::mac::viewer_input::portal::is_active() => {
            let NSPoint { x, y } = NSEvent::mouseLocation();
            send(Native::LeftDragged { x, y });
        }
        T::LeftMouseUp => {
            let NSPoint { x, y } = NSEvent::mouseLocation();
            send(Native::LeftUp { x, y });
        }
        _ => {}
    }
    None
}

fn clicked_owner(event: &NSEvent, window: Option<u32>) -> Option<i32> {
    use objc2_core_graphics::{CGEvent, CGEventField};
    // The annotated event carries the clicked process, even for a background window.
    event
        .CGEvent()
        .and_then(|cg| {
            i32::try_from(CGEvent::integer_value_field(
                Some(&cg),
                CGEventField::EventTargetUnixProcessID,
            ))
            .ok()
            .filter(|&pid| pid > 0)
        })
        .or_else(|| crate::mac::cg::listed(window.filter(|&id| id != 0)?).map(|w| w.pid))
}

fn handle_global_user_event(event: &NSEvent) {
    use crate::mac::catch::Towards;
    if crate::mac::real_input::is_ours(event) {
        return;
    }
    let kind = event.r#type();
    if kind == NSEventType::KeyDown {
        // Tab and Command shortcuts such as Command-L or Command-F move
        // the focus, to a text field maybe (`launch_front`).
        if event.keyCode() == 48
            || event
                .modifierFlags()
                .contains(objc2_app_kit::NSEventModifierFlags::Command)
        {
            if !crate::mac::activation_hold::is_replay_event(event) {
                crate::mac::activation_hold::user_acted();
            }
            crate::mac::catch::user_pressed_focus_key();
        }
        crate::mac::catch::user_pressed_key();
        return;
    }
    let scroll = kind == NSEventType::ScrollWheel;
    let down = report_user_mouse(kind);
    if !scroll && down.is_none() {
        return;
    }
    if let Some(display) = crate::mac::viewer_input::portal::active_display() {
        crate::mac::catch::agent_acted(display);
        return;
    }
    if scroll && !crate::mac::activity::running() {
        return;
    }
    let at = down.unwrap_or_else(NSEvent::mouseLocation);
    if kind == NSEventType::LeftMouseDown {
        send(Native::UserClicked {
            x: at.x,
            y: primary_height() - at.y,
        });
    }
    let mtm = MainThreadMarker::new().expect("monitors run on the main thread");
    let window = u32::try_from(NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(
        at, 0, mtm,
    ))
    .ok();
    if let Some(id) = window {
        crate::mac::activity::pressed(id);
    }
    if scroll {
        return;
    }
    let front = crate::mac::input::front();
    let owner = clicked_owner(event, window);
    if (owner.is_none() || owner != front) && !crate::mac::activation_hold::is_replay_event(event) {
        crate::mac::activation_hold::user_acted();
    }
    crate::mac::catch::user_acted(window.map_or(Towards::Unknown, |n| Towards::Window(n, front)));
}

/// Report every mouse down anywhere, and left-button drags, for Peek's
/// outside clicks and for window Handover by drag. Note the user's presses
/// for the catches.
pub(crate) fn watch_mouse() {
    let mask = NSEventMask::LeftMouseDown
        | NSEventMask::RightMouseDown
        | NSEventMask::LeftMouseDragged
        | NSEventMask::LeftMouseUp;
    let user = RcBlock::new(|event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes the handler a non-null pointer to an `NSEvent` that outlives the call.
        handle_global_user_event(unsafe { event.as_ref() });
    });
    let presses = mask | NSEventMask::KeyDown | NSEventMask::ScrollWheel;
    if let Some(monitor) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(presses, &user) {
        keep(monitor);
    }
    let local = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes the handler a non-null pointer to an `NSEvent` that outlives the call.
        let ev = unsafe { event.as_ref() };
        if crate::mac::real_input::is_ours(ev) || crate::mac::activation_hold::is_replay_event(ev) {
            return std::ptr::null_mut();
        }
        report_user_mouse(ev.r#type());
        event.as_ptr()
    });
    let self_block_mask = presses
        | NSEventMask::RightMouseUp
        | NSEventMask::RightMouseDragged
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseUp
        | NSEventMask::OtherMouseDragged
        | NSEventMask::KeyUp
        | NSEventMask::FlagsChanged;
    if let Some(monitor) =
        // SAFETY: AppKit retains the handler, which returns the original event or null.
        unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(self_block_mask, &local)
        }
    {
        keep(monitor);
    }
}

/// The pointer, in Cocoa screen coordinates.
pub(crate) fn mouse_location() -> (f64, f64) {
    let at = NSEvent::mouseLocation();
    (at.x, at.y)
}

/// Height of the primary screen: the pivot between Cocoa (bottom-left) and
/// CoreGraphics (top-left) global coordinates.
pub(crate) fn primary_height() -> f64 {
    let mtm = MainThreadMarker::new().expect("main thread");
    let stamp = crate::mac::cg::display_change_stamp();
    if let Some((generation, height)) = PRIMARY_HEIGHT.get()
        && generation == stamp
    {
        return height;
    }
    let Some(screen) = objc2_app_kit::NSScreen::screens(mtm).firstObject() else {
        return 0.;
    };
    let height = screen.frame().size.height;
    PRIMARY_HEIGHT.set(Some((stamp, height)));
    height
}
type ScreenEntry = (u32, NSRect, NSRect);
type ScreensCache = Option<(u64, Vec<ScreenEntry>)>;

thread_local! {
    static PRIMARY_HEIGHT: Cell<Option<(u64, f64)>> = const { Cell::new(None) };
    /// Cached `NSScreen::screens` result keyed by `cg::display_change_stamp()`,
    /// cleared on `NSApplicationDidChangeScreenParametersNotification`.
    static SCREENS_CACHE: RefCell<ScreensCache> = const { RefCell::new(None) };
}

pub(crate) fn forget_screens() {
    PRIMARY_HEIGHT.set(None);
    SCREENS_CACHE.with(|c| *c.borrow_mut() = None);
}

/// Every screen: display id, frame and visible frame, Cocoa coordinates.
pub(super) fn screen_number(screen: &objc2_app_kit::NSScreen) -> Option<u32> {
    let number = screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))?;
    Some(
        number
            .downcast::<objc2_foundation::NSNumber>()
            .ok()?
            .unsignedIntValue(),
    )
}

pub(crate) fn screens() -> Vec<(u32, NSRect, NSRect)> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let stamp = crate::mac::cg::display_change_stamp();
    if let Some(cached) = SCREENS_CACHE.with(|c| {
        c.borrow()
            .as_ref()
            .filter(|(s, _)| *s == stamp)
            .map(|(_, list)| list.clone())
    }) {
        return cached;
    }
    let list: Vec<(u32, NSRect, NSRect)> = objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| {
            let id = screen_number(&screen)?;
            if crate::mac::cg::is_closet(id) {
                return None;
            }
            Some((id, screen.frame(), screen.visibleFrame()))
        })
        .collect();
    SCREENS_CACHE.with(|c| *c.borrow_mut() = Some((stamp, list.clone())));
    list
}

pub(crate) fn watch_screens() {
    let center = objc2_foundation::NSNotificationCenter::defaultCenter();
    let block = RcBlock::new(|_: NonNull<objc2_foundation::NSNotification>| {
        forget_menu_bars();
        forget_screens();
        forget_glow_screens();
        crate::mac::app::forget_screen_names();
        send(Native::ScreensChanged);
    });
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSApplicationDidChangeScreenParametersNotification),
            None,
            Some(&objc2_foundation::NSOperationQueue::mainQueue()),
            &block,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
    // Unlocking and waking the screens can leave streams showing another
    // display with no screen parameter change after it: look again then.
    let again = RcBlock::new(|_: NonNull<objc2_foundation::NSNotification>| {
        tracing::info!("the screens woke or unlocked; streams are checked");
        forget_screens();
        crate::mac::app::forget_screen_names();
        send(Native::ScreensChanged);
    });
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        workspace.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSWorkspaceScreensDidWakeNotification),
            None,
            Some(&objc2_foundation::NSOperationQueue::mainQueue()),
            &again,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
    let space =
        RcBlock::new(|_: NonNull<objc2_foundation::NSNotification>| send(Native::SpaceChanged));
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        workspace.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSWorkspaceActiveSpaceDidChangeNotification),
            None,
            Some(&objc2_foundation::NSOperationQueue::mainQueue()),
            &space,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
    let distributed = objc2_foundation::NSDistributedNotificationCenter::defaultCenter();
    let unlocked = NSString::from_str("com.apple.screenIsUnlocked");
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        distributed.addObserverForName_object_queue_usingBlock(
            Some(&unlocked),
            None,
            Some(&objc2_foundation::NSOperationQueue::mainQueue()),
            &again,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
}

static REOPEN_PID_ACTIVATED: std::sync::OnceLock<fn(i32)> = std::sync::OnceLock::new();

pub(crate) fn set_reopen_pid_activated_hook(hook: fn(i32)) {
    REOPEN_PID_ACTIVATED.get_or_init(|| hook);
}

/// Count the system's front app changing, even for a moment, as when an
/// app starts: each change takes key status from the windows Agent Screen
/// focused in background apps, so input forwarders focus them again.
pub(crate) fn watch_activations() {
    let center = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
    crate::mac::input::note_activation(crate::mac::app::frontmost_pid());
    // The notification names the app, so no question goes to WindowServer;
    // frontmostApplication asks it synchronously and can wait seconds.
    let block = RcBlock::new(|note: NonNull<objc2_foundation::NSNotification>| {
        // SAFETY: AppKit passes the handler a non-null pointer to the `NSNotification` that outlives the call.
        let app = unsafe { note.as_ref() }.userInfo().and_then(|info| {
            // SAFETY: an immutable constant the framework initialises at load; reading it has no other effect.
            info.objectForKey(unsafe { objc2_app_kit::NSWorkspaceApplicationKey })
        });
        let app = app.and_then(|app| app.downcast::<NSRunningApplication>().ok());
        let bundle = app
            .as_ref()
            .and_then(|app| app.bundleIdentifier())
            .map(|id| id.to_string());
        let pid = app
            .map(|app| app.processIdentifier())
            .or_else(crate::mac::app::frontmost_pid);
        let previous = crate::mac::input::front();
        crate::mac::input::note_activation(pid);
        if let Some(pid) = pid {
            if let Some(hook) = REOPEN_PID_ACTIVATED.get() {
                hook(pid);
            }
            crate::mac::launch_front::activated(pid, bundle.as_deref(), previous);
            send(Native::Activated {
                pid,
                previous,
                at: std::time::Instant::now(),
            });
        }
    });
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSWorkspaceDidActivateApplicationNotification),
            None,
            None,
            &block,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
}
