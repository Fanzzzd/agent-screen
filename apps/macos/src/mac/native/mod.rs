//! AppKit pieces GPUI has no API for: the menu bar icon, native menus and
//! global mouse monitors.
//!
//! Native callbacks never touch GPUI state directly. They send `Native`
//! events down a channel, and a GPUI task handles them. Menus pop up from
//! the main dispatch queue, so their nested run loop never runs inside a
//! GPUI update.

mod appearance;
mod glow;
mod monitors;
mod panels;
mod status_menu;

pub(crate) use appearance::{accent, debug_appearance, watch_colors};
#[cfg(debug_assertions)]
pub(crate) use appearance::{backing_scale, draws_dark, forced_appearance, set_appearance};
pub(crate) use glow::{
    GlowProbe, GlowShown, glow_hold_breath, glow_probe, screen_names, show_glow,
};
pub(crate) use monitors::set_reopen_pid_activated_hook;
pub(crate) use monitors::{
    mouse_location, primary_height, screens, watch_activations, watch_mouse, watch_screens,
};
pub(crate) use panels::{
    Curve, LEVEL_FLOATING, LEVEL_POP_UP_MENU, animate, animate_alpha, animate_frame, card_keys_for,
    card_keys_on, frame, front_anchor, front_anchor_away, give_up_keys, has_shadow,
    hide_giving_back, intercept_terminate, is_key, is_visible, make_key, margin, ns_window,
    order_front, order_out, own_shadow, post_click, post_mouse_event, post_scroll_wheel, quit,
    reply_terminate, reply_terminate_now, set_alpha, set_frame, set_frame_later, set_keyable,
    set_keyable_while_typing, style_panel, window_frame,
};
pub(crate) use panels::{
    ensure_viewer_accepts_mouse, observe_viewer_geometry, set_portal_mouse_window,
};
#[cfg(test)]
pub(crate) use status_menu::status_icon_event;
pub(crate) use status_menu::{
    Menu, StatusIcon, app_icon_png, forget_menu_bars, menu_bar_height, set_app_icon, set_checked,
    set_key_equivalent,
};

use crate::i18n::t;
use block2::{DynBlock, RcBlock};
use futures::channel::mpsc::UnboundedSender;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue, NSString};
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;

/// Things that happened on the native side.
#[derive(Debug, Clone)]
pub(crate) enum Native {
    /// The button owns both left-button phases. Down captures; only up commits.
    IconPressed {
        gesture: u64,
    },
    IconClicked {
        right: bool,
        mouse: bool,
    },
    /// The pointer entered or left the menu bar icon.
    IconHover(bool),
    /// A mouse button went down anywhere, in Cocoa screen coordinates.
    MouseDown {
        x: f64,
        y: f64,
    },
    LeftDown {
        x: f64,
        y: f64,
    },
    LeftDragged {
        x: f64,
        y: f64,
    },
    LeftUp {
        x: f64,
        y: f64,
    },
    /// A menu item was chosen.
    Menu(MenuAction),
    /// The user pressed on the Viewer's picture while the Give menu was
    /// open: the menu closes and the press goes nowhere, as with a menu.
    PressOutsideMenu,
    /// The user touched the mouse or keyboard during an Input Grant.
    UserTookInput,
    /// The screen locked, the Mac is going to sleep, or the session was
    /// switched out: a grant and a Keyboard Borrow end. The Autonomy Mode
    /// stays.
    SessionPaused(&'static str),
    /// The Stop chord, ⌃⌥⌘.: Stop, and the mode goes to Ask.
    StopChord,
    LockTimedOut,
    LockModsChanged,
    /// The user typed in a launcher such as Raycast.
    LauncherTyped,
    /// A left click of the user's at a global point (top-left origin),
    /// outside Agent Screen: maybe on the Dock.
    UserClicked {
        x: f64,
        y: f64,
    },
    /// Sparkle downloaded an update, which waits to be installed. The user
    /// `followed` it on the Update card, or it came by itself.
    UpdateReady {
        followed: bool,
    },
    /// The process that holds the displays is gone, and they are with it.
    DisplaysLost,
    /// The update the user follows moved on, or the one that waited is gone.
    UpdateChanged,
    /// App `pid` became the front app, after `previous`. `at` is when the
    /// main thread ran `NSWorkspace`'s notification, so it measures the wait
    /// for the Shell to handle it, not a stall before the notification.
    Activated {
        pid: i32,
        previous: Option<i32>,
        at: std::time::Instant,
    },
    /// The Viewer forwarded the user's input, which waits for Core in
    /// `viewer_input::take_input`.
    UserInput,
    ViewerResized,
    /// A left click on the menu bar strip of the display image, `x` in
    /// Viewer window points from its left edge.
    MenuBarClick {
        display: u32,
        x: f64,
    },
    /// The user clicked a notification about a display, or one of its
    /// actions. `request`: the Help Request it was posted for.
    NotificationClicked {
        display: u32,
        request: Option<u64>,
        action: super::notify::Action,
    },
    /// What macOS says about notifying, after `notify::check`.
    InputQueueOpened,
    NotificationAuth(super::notify::Auth),
    /// Screens were added, removed or rearranged.
    ScreensChanged,
    /// A display shows another Space now. Streams and parking stay as
    /// they are: only windows stranded on a hidden Space move.
    SpaceChanged,
    /// The accent color or another system color changed.
    ColorsChanged,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MenuAction {
    CreateDisplay,
    AddDevice,
    /// Forget where displays landed on the user's screen (#220).
    AllowNewDisplays,
    OpenSettings,
    OpenRecordings,
    /// The Displays window: the user's screens and Universal Control's
    /// stored link.
    OpenDisplays,
    ReportProblem,
    /// Open a bug report an agent filed, newest first (ADR 0024).
    OpenReported {
        index: usize,
    },
    /// Turn agents' bug reports on or off.
    ToggleReports,
    /// Turn the Transit Display's experimental setting on or off (ADR 0031).
    ToggleTransit,
    /// Stop and Switch to Ask, in Auto and YOLO (ADR 0025).
    StopAutonomy,
    /// Ask or Auto at once; YOLO opens Settings with its confirmation.
    ChooseAutonomy {
        mode: agent_screen_model::autonomy::Mode,
    },
    /// Allow or disallow agents using the user's physical displays (ADR 0032).
    ToggleUserDisplays,
    /// Allow or disallow bypassing Agent Screen's app/prompt blocks (ADR 0032).
    ToggleUnrestricted,
    /// Detach an active physical User Display from an agent session (ADR 0032).
    DetachUserDisplay {
        display: u32,
    },
    CheckForUpdates,
    /// Install the downloaded update and restart.
    InstallUpdate,
    OpenAeroSpaceConfig,
    IgnoreInAeroSpace,
    ConnectAgents,
    ChooseWallpaper,
    Quit,
    OpenDisplay {
        display: u32,
    },
    CopyWebLink {
        display: u32,
    },
    DismissDisplay {
        display: u32,
    },
    TakeBack {
        display: u32,
        pid: i32,
        window: u32,
    },
    /// Press an accessibility element kept by the menu bar proxy.
    PressProxy {
        index: usize,
    },
}

thread_local! {
    static EVENTS: RefCell<Option<UnboundedSender<Native>>> = const { RefCell::new(None) };
    static KEEP: RefCell<Vec<Retained<AnyObject>>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn set_sender(sender: UnboundedSender<Native>) {
    EVENTS.with(|e| *e.borrow_mut() = Some(sender));
}

/// The level of the Red Glow Agent Screen draws along the user's screens'
/// edges, which lets every click through. The Input Bar sits just above.
pub(crate) const BORDER_LEVEL: isize = 1000;

fn window_number(window: &objc2_app_kit::NSWindow) -> u32 {
    u32::try_from(window.windowNumber()).unwrap_or(0)
}

pub(crate) fn send(event: Native) {
    EVENTS.with(|e| {
        if let Some(sender) = e.borrow().as_ref() {
            // The receiver is gone only while the app shuts down.
            sender.unbounded_send(event).ok();
        }
    });
}

pub(crate) fn keep(object: Retained<AnyObject>) {
    KEEP.with(|k| k.borrow_mut().push(object));
}

/// Run `block` for each `name` notification `center` posts, on `queue`, or
/// on the posting thread without one, for as long as the app runs.
///
/// # Safety
///
/// `block` must be safe to run on `queue`, or on any thread without one.
pub(crate) unsafe fn observe(
    center: &NSNotificationCenter,
    name: &NSString,
    queue: Option<&NSOperationQueue>,
    block: &DynBlock<dyn Fn(NonNull<NSNotification>)>,
) {
    // SAFETY: `block` has the `void (^)(NSNotification *)` shape this API expects and the caller vouches for
    // its thread; the center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, queue, block)
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
}

unsafe extern "C" {
    static _dispatch_main_q: c_void;
    fn dispatch_async_f(
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_after_f(
        when: u64,
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn dispatch_time(when: u64, delta: i64) -> u64;
}

/// Run `f` on the main queue, after the current event is handled.
pub(crate) fn main_async(f: impl FnOnce() + 'static) {
    extern "C" fn trampoline(context: *mut c_void) {
        // SAFETY: `context` is the pointer `Box::into_raw` produced for exactly this `Box<Box<dyn FnOnce()>>`, and the
        // dispatch call runs the trampoline once, so ownership comes back exactly once.
        let f = unsafe { Box::from_raw(context.cast::<Box<dyn FnOnce()>>()) };
        f();
    }
    let boxed: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    // SAFETY: `_dispatch_main_q` is libdispatch's main queue, valid for the whole process, and
    // `trampoline` has the `void (*)(void *)` shape and takes back the leaked box it is given.
    unsafe {
        dispatch_async_f(
            &raw const _dispatch_main_q,
            Box::into_raw(boxed).cast(),
            trampoline,
        );
    };
}

/// Run `f` on the main queue once `delay` has passed.
pub(crate) fn main_after(delay: std::time::Duration, f: impl FnOnce() + 'static) {
    extern "C" fn trampoline(context: *mut c_void) {
        // SAFETY: `context` is the pointer `Box::into_raw` produced for exactly this `Box<Box<dyn FnOnce()>>`, and the
        // dispatch call runs the trampoline once, so ownership comes back exactly once.
        let f = unsafe { Box::from_raw(context.cast::<Box<dyn FnOnce()>>()) };
        f();
    }
    let boxed: Box<Box<dyn FnOnce()>> = Box::new(Box::new(f));
    let nanos = i64::try_from(delay.as_nanos()).unwrap_or(i64::MAX);
    // SAFETY: `dispatch_time` only adds `nanos` to `DISPATCH_TIME_NOW`; the queue and `trampoline`
    // are as for `dispatch_async_f`, so the leaked box is reclaimed once when the work runs.
    unsafe {
        // DISPATCH_TIME_NOW is 0.
        dispatch_after_f(
            dispatch_time(0, nanos),
            &raw const _dispatch_main_q,
            Box::into_raw(boxed).cast(),
            trampoline,
        );
    };
}

/// A plain alert in front of everything, for a one-off result.
pub(crate) fn alert(title: &str, text: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    // A menu bar app is never active on its own.
    #[expect(
        deprecated,
        reason = "menu bar app must force activation to show a modal NSAlert above other apps"
    )]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let _alert = super::hang::Modal::open();
    alert.runModal();
}

/// An alert asking to go ahead: true when the user picks `go`.
pub(crate) fn confirm(title: &str, text: &str, go: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = objc2_app_kit::NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(&NSString::from_str(go));
    alert.addButtonWithTitle(&NSString::from_str(t("Cancel", "取消")));
    #[expect(
        deprecated,
        reason = "menu bar app must force activation to show a confirmation NSAlert above other apps"
    )]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let _alert = super::hang::Modal::open();
    alert.runModal() == objc2_app_kit::NSAlertFirstButtonReturn
}

const TOOLS_LOADED_BY: &str = "ToolsLoadedBy";
const TOOLS_LOADED_AT: &str = "ToolsLoadedAt";

/// Keep which client last loaded the tools, and when, so Settings and the
/// menu can still say it after Agent Screen restarts with no session open.
pub(crate) fn remember_tools_loaded(client: &str) {
    let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
    let value = NSString::from_str(client);
    // SAFETY: `value` is an `NSString`, a property-list type `NSUserDefaults` stores, and the key is a live `NSString`.
    unsafe { defaults.setObject_forKey(Some(&value), &NSString::from_str(TOOLS_LOADED_BY)) };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or_default();
    defaults.setDouble_forKey(now, &NSString::from_str(TOOLS_LOADED_AT));
}

/// The client that last loaded the tools, and when, in seconds since 1970.
pub(crate) fn tools_last_loaded() -> Option<(String, f64)> {
    let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
    let client = defaults.stringForKey(&NSString::from_str(TOOLS_LOADED_BY))?;
    let at = defaults.doubleForKey(&NSString::from_str(TOOLS_LOADED_AT));
    (at > 0.0).then(|| (client.to_string(), at))
}

/// Put text on the clipboard.
pub(crate) fn copy(text: &str) {
    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
    board.clearContents();
    // SAFETY: the text and `NSPasteboardTypeString` are live `NSString`s, and the pasteboard is the live general one.
    unsafe {
        board.setString_forType(
            &NSString::from_str(text),
            objc2_app_kit::NSPasteboardTypeString,
        )
    };
}

/// Run `f` on the main thread's `CFRunLoop` in common modes and wake it.
/// Unlike `main_async`, this runs inside `NSApplication::terminate:`'s nested
/// run loop even when `terminate:` itself was dispatched from the main
/// dispatch queue.
pub(crate) fn main_runloop(f: impl FnOnce() + Send + 'static) {
    use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};
    let Some(main) = CFRunLoop::main() else {
        return;
    };
    let f = parking_lot::Mutex::new(Some(f));
    let block = RcBlock::new(move || {
        if let Some(f) = f.lock().take() {
            f();
        }
    });
    // SAFETY: `kCFRunLoopCommonModes` is a framework constant, and `perform_block` copies the block, which keeps `f`
    // alive until the main run loop runs it. `f` is `Send`, so running it there is sound.
    unsafe {
        main.perform_block(kCFRunLoopCommonModes.map(AsRef::as_ref), Some(&block));
    }
    main.wake_up();
}

/// Run `f` on the main thread once the GPUI update in progress has
/// returned: for showing or resizing a GPUI window, which draws on the spot.
pub(crate) fn later(f: impl FnOnce() + 'static) {
    use objc2_core_foundation::{CFRunLoop, kCFRunLoopCommonModes};
    let Some(main) = CFRunLoop::main() else {
        f();
        return;
    };
    let f = Cell::new(Some(f));
    let block = RcBlock::new(move || {
        if let Some(f) = f.take() {
            f();
        }
    });
    // SAFETY: `kCFRunLoopCommonModes` is a framework constant, and `perform_block` copies the
    // block, which keeps `f` alive until the main run loop runs it. `later` is called on the main
    // thread, so the non-`Send` `f` stays on its own thread.
    unsafe {
        main.perform_block(kCFRunLoopCommonModes.map(AsRef::as_ref), Some(&block));
    }
    main.wake_up();
}

#[cfg(debug_assertions)]
/// One of this process's windows on screen.
#[derive(Clone, Debug)]
pub(crate) struct OwnWindow {
    pub number: u32,
    pub title: String,
    /// Global top-left points, the whole window: a card's own shadow
    /// margin included.
    pub frame: crate::model::Rect,
}

#[cfg(debug_assertions)]
/// This process's windows that show over `area`, in global top-left
/// points: ordered in, not faded out, excluding the full-screen Red Glow
/// (level 1000) while keeping the Input Bar (level 1001), and more than a
/// few points across. The status item macOS draws in `area`'s menu bar is
/// left out, as captures leave out that bar. Main thread.
pub(crate) fn own_windows_over(area: crate::model::Rect) -> Vec<OwnWindow> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let top = primary_height();
    NSApplication::sharedApplication(mtm)
        .windows()
        .iter()
        .filter(|w| w.isVisible() && w.alphaValue() > 0.01 && w.level() != 1000)
        .filter_map(|w| {
            let f = w.frame();
            let frame = crate::model::Rect::new(
                f.origin.x,
                top - f.origin.y - f.size.height,
                f.size.width,
                f.size.height,
            );
            let in_bar = frame.height <= 40.0 && frame.y < area.y + 40.0;
            let over = !in_bar
                && frame.width > 4.0
                && frame.height > 4.0
                && frame.x < area.max_x()
                && frame.max_x() > area.x
                && frame.y < area.max_y()
                && frame.max_y() > area.y;
            over.then(|| OwnWindow {
                number: window_number(&w),
                title: w.title().to_string(),
                frame,
            })
        })
        .collect()
}
