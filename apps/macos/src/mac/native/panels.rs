use super::{keep, later, main_runloop};
use block2::RcBlock;
use objc2::ffi::object_setClass;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{MainThreadMarker, MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSAnimationContext, NSApplication, NSColor, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::atomic::AtomicU32;

mod viewer_hit;

// MARK: Windows that draw their own shadow

thread_local! {
    /// Windows with a transparent margin around their content, where the
    /// app draws the content's shadow, by margin: top, left, bottom, right.
    /// WindowServer's own shadow is drawn from a window's last picture, a
    /// frame behind, so it trails content that changes size in the window.
    static MARGINS: RefCell<Vec<(Retained<NSWindow>, [f64; 4])>> = const { RefCell::new(Vec::new()) };
}

/// Draw `window`'s shadow in the app: no system shadow, and over the
/// margin, mouse events go to what is below, as they would around a
/// system shadow. The window takes them only over its content.
pub(crate) fn own_shadow(window: &NSWindow, margin: [f64; 4]) {
    window.setHasShadow(false);
    // GPUI makes a window with no title bar titled, its content under the
    // hidden title bar. On macOS 26 a titled window's frame draws a 1-pt
    // highlight along its top edge, over the clear margin above the card:
    // a line across the whole window. Borderless, the frame draws nothing.
    // The new frame takes first responder from GPUI's view, which then
    // gets no keys: give it back.
    // Callers hold GPUI's `App` while they set a window up, and the frame
    // change calls GPUI's resize callback, which needs the `App` and then
    // only logs "RefCell already borrowed". On the next turn of the run
    // loop the callback finds it free. Call it before `set_keyable` or
    // `set_keyable_while_typing`, whose class change must come after this
    // one (`subclass_later`).
    let titled = window.retain();
    later(move || {
        let responder = titled.firstResponder();
        titled.setStyleMask(titled.styleMask() & !NSWindowStyleMask::Titled);
        titled.makeFirstResponder(responder.as_deref());
    });
    let first = MARGINS.with(|m| {
        let mut m = m.borrow_mut();
        m.push((window.retain(), margin));
        m.len() == 1
    });
    if first {
        let follow = |_: &NSEvent| {
            if PORTAL_MOUSE_WINDOW.load(std::sync::atomic::Ordering::Acquire) == 0
                || !viewer_hit::has_region()
            {
                follow_pointer(NSEvent::mouseLocation());
            }
        };
        let mask =
            NSEventMask::MouseMoved | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
        // SAFETY: AppKit passes the handler a non-null pointer to an `NSEvent` that outlives the call.
        let global = RcBlock::new(move |event: NonNull<NSEvent>| follow(unsafe { event.as_ref() }));
        if let Some(monitor) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global)
        {
            keep(monitor);
        }
        let local = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit passes the handler a non-null pointer to an `NSEvent` that outlives the call.
            follow(unsafe { event.as_ref() });
            event.as_ptr()
        });
        if let Some(monitor) =
            // SAFETY: the handler returns the event it was given or null, as the local monitor contract allows, and AppKit retains the handler.
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local) }
        {
            keep(monitor);
        }
    }
    follow_pointer(NSEvent::mouseLocation());
}

/// The margin `own_shadow` gave `window`, or none.
pub(crate) fn margin(window: &NSWindow) -> [f64; 4] {
    MARGINS.with(|m| {
        m.borrow()
            .iter()
            .find(|(w, _)| std::ptr::eq::<NSWindow>(&raw const **w, window))
            .map_or([0.0; 4], |(_, margin)| *margin)
    })
}

/// `frame` less a margin of top, left, bottom, right, in Cocoa coordinates.
pub(crate) fn inset(frame: NSRect, [top, left, bottom, right]: [f64; 4]) -> NSRect {
    NSRect::new(
        NSPoint::new(frame.origin.x + left, frame.origin.y + bottom),
        NSSize::new(
            frame.size.width - left - right,
            frame.size.height - top - bottom,
        ),
    )
}

/// `content` with a margin of top, left, bottom, right around it.
pub(crate) fn outset(content: NSRect, [top, left, bottom, right]: [f64; 4]) -> NSRect {
    inset(content, [-top, -left, -bottom, -right])
}

/// Window number pinned to `ignoresMouseEvents = false` while the Viewer
/// Pointer Portal is active, so `follow_pointer` does not make the Viewer
/// click-through while the real system cursor is on an Agent Display.
static PORTAL_MOUSE_WINDOW: AtomicU32 = AtomicU32::new(0);

/// Pin `window_number` to accept mouse events for the duration of an active
/// Viewer Pointer Portal session, or pass `None` on Portal exit to resume
/// normal shadow-margin hit-testing. Safe to call from any thread (lock-free).
pub(crate) fn set_portal_mouse_window(window_number: Option<u32>) {
    PORTAL_MOUSE_WINDOW.store(
        window_number.unwrap_or(0),
        std::sync::atomic::Ordering::Release,
    );
}

/// Each visible window with a margin takes mouse events only with the
/// pointer over its content. Called on every move, and when a window moves
/// or resizes. Skips hidden windows to avoid WindowServer fence IPCs while
/// Peek, the Viewer and cards are closed.
pub(crate) fn follow_pointer(at: NSPoint) {
    // A press keeps its window: a drag in the Viewer's picture that leaves
    // the card still ends there.
    let pressed = NSEvent::pressedMouseButtons() != 0;
    let portal_window = PORTAL_MOUSE_WINDOW.load(std::sync::atomic::Ordering::Acquire);
    // A copy, so no AppKit call below runs with `MARGINS` borrowed: one
    // that calls back into `own_shadow` or `margin` would find it taken.
    let windows = MARGINS.with(|m| m.borrow().clone());
    for (window, margin) in windows {
        if viewer_hit::installed(&window) || !window.isVisible() {
            continue;
        }
        let pinned = portal_window != 0 && super::window_number(&window) == portal_window;
        let over = pinned || contains(inset(window.frame(), margin), at);
        if let Some(ignore) = ignore_mouse(over, pressed, window.ignoresMouseEvents()) {
            window.setIgnoresMouseEvents(ignore);
        }
    }
}

/// Synchronously refresh `window`'s `ignoresMouseEvents` for global top-left
/// point `at_top_left`: sets it to `false` when `at_top_left` lies inside the
/// inset card rect (preventing click pass-through on the very first header or
/// menu-strip click after leaving the Portal), and restores margin pass-through
/// when outside and unpinned.
pub(crate) fn ensure_viewer_accepts_mouse(window: &NSWindow, at_top_left: (f64, f64)) {
    if viewer_hit::installed(window) || !window.isVisible() {
        return;
    }
    let portal_window = PORTAL_MOUSE_WINDOW.load(std::sync::atomic::Ordering::Acquire);
    let pinned = portal_window != 0 && super::window_number(window) == portal_window;
    let over = pinned
        || card_contains_top_left(
            window.frame(),
            margin(window),
            super::primary_height(),
            at_top_left,
        );
    let pressed = NSEvent::pressedMouseButtons() != 0;
    if let Some(ignore) = ignore_mouse(over, pressed, window.ignoresMouseEvents()) {
        window.setIgnoresMouseEvents(ignore);
    }
}

fn card_contains_top_left(
    frame: NSRect,
    margin: [f64; 4],
    primary_height: f64,
    at_top_left: (f64, f64),
) -> bool {
    let at = NSPoint::new(at_top_left.0, primary_height - at_top_left.1);
    contains(inset(frame, margin), at)
}

/// Observe `window` moves, resizes, screen changes, and closes so the Viewer
/// geometry publisher updates immediately. Observer tokens are retained via
/// `keep`.
///
/// Notifications fire synchronously on the main thread inside AppKit calls
/// such as `setFrame_display` and `orderOut`, while GPUI `App` or `STATE`
/// may already be borrowed: `on_change` must use `try_borrow` (deferring via
/// `native::main_async` on contention) and never borrow GPUI `App` directly.
pub(crate) fn observe_viewer_geometry(window: &NSWindow, on_change: impl Fn() + 'static) {
    let center = objc2_foundation::NSNotificationCenter::defaultCenter();
    let viewer = window.retain();
    let block = RcBlock::new(move |_: NonNull<objc2_foundation::NSNotification>| {
        viewer_hit::refresh(&viewer);
        on_change();
    });
    // SAFETY: immutable AppKit notification name constants initialized at load.
    let names = unsafe {
        [
            objc2_app_kit::NSWindowDidMoveNotification,
            objc2_app_kit::NSWindowDidResizeNotification,
            objc2_app_kit::NSWindowDidChangeScreenNotification,
            objc2_app_kit::NSWindowDidChangeBackingPropertiesNotification,
            objc2_app_kit::NSWindowWillCloseNotification,
        ]
    };
    let viewer = window.retain();
    later(move || viewer_hit::refresh(&viewer));
    for name in names {
        // SAFETY: `block` matches `void (^)(NSNotification *)`, `window` is a
        // live `NSWindow` sender filter, and each observer token is retained
        // by `keep`.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(name),
                Some(window),
                None,
                &block,
            )
        };
        let observer: Retained<AnyObject> = observer.into();
        keep(observer);
    }
}

/// Whether `at` is in `rect`, edges included.
fn contains(rect: NSRect, at: NSPoint) -> bool {
    at.x >= rect.origin.x
        && at.x <= rect.origin.x + rect.size.width
        && at.y >= rect.origin.y
        && at.y <= rect.origin.y + rect.size.height
}

/// What a window with a margin sets `ignoresMouseEvents` to, or none to
/// leave it: it takes mouse events only with the pointer `over` its
/// content, except that a press keeps the window that has it.
fn ignore_mouse(over: bool, pressed: bool, ignoring: bool) -> Option<bool> {
    if pressed && !over && !ignoring {
        return None;
    }
    (ignoring == over).then_some(!over)
}
// MARK: Windows

/// The AppKit window behind a GPUI window.
pub(crate) fn ns_window(window: &gpui::Window) -> Option<Retained<NSWindow>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    // SAFETY: `raw_window_handle` guarantees `ns_view` points at the window's live `NSView` while
    // `handle`, which borrows `window`, lives; the reference does not escape this function.
    let view: &NSView = unsafe { appkit.ns_view.cast().as_ref() };
    view.window()
}

/// A panel above other apps' windows, on every Space. Its card draws its
/// own shadow (`own_shadow`).
pub(crate) fn style_panel(window: &NSWindow, level: isize) {
    window.setLevel(level);
    window.setHidesOnDeactivate(false);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
}

/// Whether a GPUI window may become key. GPUI's panel class says yes to
/// key and main for every window, so each window gets a subclass of its
/// own class that answers for it. Never main, either way.
pub(crate) fn set_keyable(window: &NSWindow, keyable: bool) {
    extern "C-unwind" fn yes(_: *mut AnyObject, _: Sel) -> Bool {
        // Not while the Help Card gives the keyboard back: AppKit must not
        // hand it to the Viewer instead of the user's app.
        Bool::new(!GIVING_BACK.load(std::sync::atomic::Ordering::Relaxed))
    }
    if keyable {
        subclass_later(window, "Keyable", yes);
    } else {
        subclass_later(window, "Unkeyable", never);
    }
}

extern "C-unwind" fn never(_: *mut AnyObject, _: Sel) -> Bool {
    Bool::NO
}

/// Give `window` a subclass of its class, named `prefix` before it, that
/// answers `canBecomeKeyWindow` with `can_become_key` and never becomes
/// main. On the next turn of the main run loop, after the style change
/// `own_shadow` queued before it: AppKit's title bar observes a titled
/// window through key-value observing, which a class set over the
/// window's own loses, and taking the title bar off afterwards throws
/// `NSRangeException` ("Cannot remove an observer <NSTitlebarView>").
/// The exception leaves the run loop's queue, and every block queued
/// behind it goes too: every panel stayed titled, the Help Card and the
/// Window Request card drew nothing, and the other cards under the menu
/// bar sat 48 pt low (0.1.55).
fn subclass_later(
    window: &NSWindow,
    prefix: &'static str,
    can_become_key: extern "C-unwind" fn(*mut AnyObject, Sel) -> Bool,
) {
    let window = window.retain();
    later(move || {
        let base = window.class();
        let name = format!("AgentScreen{prefix}{}", base.name().to_string_lossy());
        let name = std::ffi::CString::new(name).expect("class name");
        let class = AnyClass::get(&name).or_else(|| {
            let mut builder = ClassBuilder::new(&name, base)?;
            // SAFETY: each implementation is an `extern "C-unwind"` function with the `(id, SEL) ->
            // BOOL` shape of its selector, and the class is not registered yet.
            unsafe {
                builder.add_method(sel!(canBecomeKeyWindow), can_become_key);
                builder.add_method(
                    sel!(canBecomeMainWindow),
                    never as extern "C-unwind" fn(_, _) -> _,
                );
            }
            Some(builder.register())
        });
        if let Some(class) = class {
            // SAFETY: `window` is a live `NSWindow`, and `class` subclasses its own class and adds only methods, no ivars, so the object's layout is unchanged.
            unsafe {
                object_setClass(
                    std::ptr::from_ref::<NSWindow>(&window).cast_mut().cast(),
                    std::ptr::from_ref::<AnyClass>(class).cast(),
                )
            };
        }
    });
}

/// Whether the Help Card may take the keyboard: only while its reply field
/// is open.
static CARD_KEYS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make `window` keyable only while `card_keys(true)`, as `set_keyable`
/// does for good: the Help Card takes the keyboard for its reply field and
/// at no other time, so a click on its buttons leaves the user's app the
/// keyboard. Never main.
pub(crate) fn set_keyable_while_typing(window: &NSWindow) {
    extern "C-unwind" fn typing(_: *mut AnyObject, _: Sel) -> Bool {
        Bool::new(CARD_KEYS.load(std::sync::atomic::Ordering::Relaxed))
    }
    subclass_later(window, "Typing", typing);
}

/// The Help Card's reply field opened (true) or closed.
pub(crate) fn card_keys(on: bool) {
    CARD_KEYS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the Help Card may take the keyboard now.
pub(crate) fn card_keys_on() -> bool {
    CARD_KEYS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Set while the Help Card gives the keyboard back, until the next turn of
/// the run loop: no Agent Screen window may become key meanwhile.
static GIVING_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Give the keyboard back to the user's app if `window` has it. The card is
/// a non-activating panel: the user's app stayed active while it typed, and
/// a panel like that gives the keyboard back only by leaving the screen. So
/// it leaves and comes straight back, in one turn of the run loop, without
/// taking the keyboard again, and while it is away no other Agent Screen
/// window, such as the Viewer, may take it.
pub(crate) fn give_up_keys(window: &NSWindow) {
    use std::sync::atomic::Ordering;
    if !window.isKeyWindow() {
        return;
    }
    GIVING_BACK.store(true, Ordering::Relaxed);
    window.orderOut(None);
    window.orderFrontRegardless();
    follow_pointer(NSEvent::mouseLocation());
    later(|| GIVING_BACK.store(false, Ordering::Relaxed));
}

/// Take `window` off the screen without AppKit handing the keyboard to
/// another Agent Screen window, such as the Viewer: the user's app keeps
/// it.
pub(crate) fn hide_giving_back(window: &NSWindow) {
    use std::sync::atomic::Ordering;
    GIVING_BACK.store(true, Ordering::Relaxed);
    window.orderOut(None);
    later(|| GIVING_BACK.store(false, Ordering::Relaxed));
}

pub(crate) fn is_key(window: &NSWindow) -> bool {
    window.isKeyWindow()
}

thread_local! {
    /// Asked when the app should terminate: true holds the quit until
    /// `reply_terminate`.
    static ON_TERMINATE: RefCell<Option<Box<dyn Fn() -> bool>>> =
        const { RefCell::new(None) };
}

/// Answer the app delegate's `applicationShouldTerminate:` with `hold`:
/// true makes the quit wait for `reply_terminate`.
///
/// GPUI sends `terminate:` from a main-queue block, and the quit waits in a
/// nested run loop inside it, so no GPUI task runs until it is answered.
/// `hold` therefore does its work right away or on its own thread.
pub(crate) fn intercept_terminate(mtm: MainThreadMarker, hold: impl Fn() -> bool + 'static) {
    extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        let later = ON_TERMINATE.with(|f| f.borrow().as_ref().is_some_and(|hold| hold()));
        // NSTerminateLater or NSTerminateNow
        if later { 2 } else { 1 }
    }
    ON_TERMINATE.with(|f| *f.borrow_mut() = Some(Box::new(hold)));
    let app = NSApplication::sharedApplication(mtm);
    let Some(delegate) = app.delegate() else {
        return;
    };
    let delegate: &AnyObject = delegate.as_ref();
    let base = delegate.class();
    let name = format!("AgentScreenQuitting{}", base.name().to_string_lossy());
    let name = std::ffi::CString::new(name).expect("class name");
    let class = AnyClass::get(&name).or_else(|| {
        let mut builder = ClassBuilder::new(&name, base)?;
        // SAFETY: `should_terminate` has the `(id, SEL, id) -> NSUInteger` shape of `applicationShouldTerminate:`, and the class is not registered yet.
        unsafe {
            builder.add_method(
                sel!(applicationShouldTerminate:),
                should_terminate as extern "C-unwind" fn(_, _, _) -> _,
            );
        }
        Some(builder.register())
    });
    if let Some(class) = class {
        // SAFETY: `delegate` is a live object, and `class` subclasses its own class and adds only a method, no ivars, so the object's layout is unchanged.
        unsafe {
            object_setClass(
                std::ptr::from_ref::<AnyObject>(delegate).cast_mut().cast(),
                std::ptr::from_ref::<AnyClass>(class).cast(),
            )
        };
    }
}

/// Let a held quit go ahead. Callable from any thread: the reply goes
/// through the main run loop, which the waiting quit keeps running.
pub(crate) fn reply_terminate() {
    main_runloop(|| {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).replyToApplicationShouldTerminate(true);
        }
    });
}

pub(crate) const LEVEL_FLOATING: isize = 3;
pub(crate) const LEVEL_POP_UP_MENU: isize = 101;

/// Move and size `window` so its card fills `frame`: a window that draws
/// its own shadow (`own_shadow`) takes its margin around it.
pub(crate) fn set_frame(window: &NSWindow, frame: NSRect) {
    window.setFrame_display(outset(frame, margin(window)), true);
    window.invalidateShadow();
    follow_pointer(NSEvent::mouseLocation());
}

/// Resize a GPUI window that is showing, once the GPUI update in progress
/// has returned. Resizing redraws the window at its new size on the spot,
/// and inside an update GPUI can't draw, so the window would show its old
/// picture in its new frame, with an empty strip, until its next frame:
/// hundreds of ms while displays change.
pub(crate) fn set_frame_later(window: &NSWindow, frame: NSRect) {
    let window: Retained<NSWindow> = window.retain();
    later(move || set_frame(&window, frame));
}

/// Show without taking the keyboard from the user's app. Refresh mouse-ignore
/// state for an unmoved pointer since `follow_pointer` skips hidden windows.
pub(crate) fn order_front(window: &NSWindow) {
    window.orderFrontRegardless();
    follow_pointer(NSEvent::mouseLocation());
}

pub(crate) fn order_out(window: &NSWindow) {
    window.orderOut(None);
}

thread_local! {
    static ANCHOR: RefCell<Option<Retained<NSWindow>>> = const { RefCell::new(None) };
}

/// The window a front hold the Autonomy Mode started takes the front with,
/// as no press of the user's names one (ADR 0025): 1 by 1 point, clear, at
/// the main screen's bottom-left corner, ignoring the mouse. Ordered in;
/// its window number. Main thread.
pub(crate) fn front_anchor() -> Option<u32> {
    use objc2_app_kit::NSBackingStoreType;
    let mtm = MainThreadMarker::new()?;
    ANCHOR.with(|anchor| {
        let mut anchor = anchor.borrow_mut();
        let window = anchor.get_or_insert_with(|| {
            // SAFETY: `mtm` proves the main thread, `alloc` gives a fresh uninitialised `NSWindow`
            // that `init` consumes, and the style mask and backing store are valid values.
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
                    NSWindowStyleMask::Borderless,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            // SAFETY: `window` is a live `NSWindow`; with `false` the `Retained` handle alone owns it, so AppKit never releases it on close.
            unsafe { window.setReleasedWhenClosed(false) };
            window.setOpaque(false);
            window.setBackgroundColor(Some(&NSColor::clearColor()));
            window.setIgnoresMouseEvents(true);
            window.setHasShadow(false);
            window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Transient
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
            window
        });
        window.orderFrontRegardless();
        Some(super::window_number(window))
    })
}

/// The hold ended: the anchor goes.
pub(crate) fn front_anchor_away() {
    ANCHOR.with(|anchor| {
        if let Some(window) = anchor.borrow().as_ref() {
            window.orderOut(None);
        }
    });
}

pub(crate) fn make_key(window: &NSWindow) {
    window.makeKeyWindow();
}

/// How an animation moves.
#[derive(Clone, Copy)]
pub(crate) enum Curve {
    /// Fast start, long soft landing: things arriving.
    Settle,
    /// Slow start: things leaving.
    EaseIn,
    /// Overshoots a little before landing: the Viewer opening.
    Spring,
}

/// Move `window` to `frame` and fade it to `alpha` over `seconds`.
pub(crate) fn animate(window: &NSWindow, frame: NSRect, alpha: f64, seconds: f64) {
    animate_frame(window, frame, seconds, Curve::Settle);
    animate_alpha(window, alpha, seconds, Curve::Settle);
}

fn run_animation(
    seconds: f64,
    curve: Curve,
    change: impl Fn() + 'static,
    on_done: Option<Box<dyn Fn()>>,
) {
    use objc2_quartz_core::{CAMediaTimingFunction, kCAMediaTimingFunctionEaseIn};
    let changes = RcBlock::new(move |context: NonNull<NSAnimationContext>| {
        // SAFETY: AppKit passes the changes block a non-null pointer to its `NSAnimationContext`, which outlives the call.
        let context = unsafe { context.as_ref() };
        context.setDuration(seconds);
        let timing = match curve {
            Curve::Settle => CAMediaTimingFunction::functionWithControlPoints(0.16, 1.0, 0.3, 1.0),
            Curve::Spring => CAMediaTimingFunction::functionWithControlPoints(0.34, 1.4, 0.64, 1.0),
            Curve::EaseIn => {
                // SAFETY: `kCAMediaTimingFunctionEaseInEaseOut` is an immutable constant Core Animation initialises at load.
                CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseIn })
            }
        };
        context.setTimingFunction(Some(&timing));
        change();
    });
    if let Some(done) = on_done {
        let completion = RcBlock::new(done);
        NSAnimationContext::runAnimationGroup_completionHandler(&changes, Some(&completion));
    } else {
        NSAnimationContext::runAnimationGroup(&changes);
    }
}

fn has_margin(margin: [f64; 4]) -> bool {
    margin.iter().any(|side| side.abs() > 0.0)
}

pub(crate) fn animate_frame(window: &NSWindow, frame: NSRect, seconds: f64, curve: Curve) {
    let m = margin(window);
    if has_margin(m) && window.isVisible() {
        let at = NSEvent::mouseLocation();
        let over_target = at.x >= frame.origin.x
            && at.x <= frame.origin.x + frame.size.width
            && at.y >= frame.origin.y
            && at.y <= frame.origin.y + frame.size.height;
        if over_target && window.ignoresMouseEvents() {
            window.setIgnoresMouseEvents(false);
        }
    }
    let frame = outset(frame, m);
    let window: Retained<NSWindow> = window.retain();
    // Refresh mouse-ignore state when the frame finishes landing so a
    // stationary pointer over (or clear of) the landed card gets accurate
    // hit-testing without needing a MouseMoved event first.
    let refresh = has_margin(m)
        .then(|| Box::new(|| follow_pointer(NSEvent::mouseLocation())) as Box<dyn Fn()>);
    run_animation(
        seconds,
        curve,
        move || {
            // SAFETY: `animator` takes no arguments and returns the window's animation proxy, an `NSWindow` the `Retained` result retains.
            let animator: Retained<NSWindow> = unsafe { msg_send![&window, animator] };
            animator.setFrame_display(frame, true);
        },
        refresh,
    );
}

pub(crate) fn animate_alpha(window: &NSWindow, alpha: f64, seconds: f64, curve: Curve) {
    let window: Retained<NSWindow> = window.retain();
    run_animation(
        seconds,
        curve,
        move || {
            // SAFETY: `animator` takes no arguments and returns the window's animation proxy, an `NSWindow` the `Retained` result retains.
            let animator: Retained<NSWindow> = unsafe { msg_send![&window, animator] };
            animator.setAlphaValue(alpha);
        },
        None,
    );
}

pub(crate) fn set_alpha(window: &NSWindow, alpha: f64) {
    window.setAlphaValue(alpha);
}

/// `window`'s card, in Cocoa coordinates: its frame less the margin where
/// a window that draws its own shadow draws it. Every other window's card
/// is its frame.
pub(crate) fn frame(window: &NSWindow) -> NSRect {
    inset(window.frame(), margin(window))
}

/// `window`'s whole frame, margin included: the origin of GPUI's window
/// coordinates is its top-left corner.
pub(crate) fn window_frame(window: &NSWindow) -> NSRect {
    window.frame()
}

pub(crate) fn is_visible(window: &NSWindow) -> bool {
    window.isVisible()
}

/// Whether WindowServer draws `window`'s shadow.
pub(crate) fn has_shadow(window: &NSWindow) -> bool {
    window.hasShadow()
}

/// Tests: a left click at `(x, y)`, in points from `window`'s top-left
/// corner, queued on AppKit's event loop as the user's click arrives, so
/// it passes the app's event monitors and the window's hit testing. The
/// real pointer stays where it is.
pub(crate) fn post_click(window: &NSWindow, (x, y): (f64, f64)) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let height = window
        .contentView()
        .ok_or("no content view")?
        .frame()
        .size
        .height;
    let at = NSPoint::new(x, height - y);
    let app = NSApplication::sharedApplication(mtm);
    for kind in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
        let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
            kind,
            at,
            NSEventModifierFlags::empty(),
            0.0,
            window.windowNumber(),
            None,
            0,
            1,
            if kind == NSEventType::LeftMouseDown { 1.0 } else { 0.0 },
        )
        .ok_or("no event")?;
        app.postEvent_atStart(&event, false);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_takes_the_pointer_and_the_margin_passes_it_on() {
        let content = inset(
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 80.0)),
            [10.0, 20.0, 30.0, 40.0],
        );
        assert!(contains(content, NSPoint::new(20.0, 30.0)));
        assert!(contains(content, NSPoint::new(60.0, 70.0)));
        assert!(!contains(content, NSPoint::new(19.0, 50.0)));
        assert!(!contains(content, NSPoint::new(50.0, 71.0)));

        // Over the content, a window that ignores the mouse takes it.
        assert_eq!(ignore_mouse(true, false, true), Some(false));
        // Over the margin, one that takes it lets it pass.
        assert_eq!(ignore_mouse(false, false, false), Some(true));
        // Already right: nothing to set.
        assert_eq!(ignore_mouse(true, false, false), None);
        assert_eq!(ignore_mouse(false, false, true), None);
        // A drag that leaves the content keeps its window.
        assert_eq!(ignore_mouse(false, true, false), None);
        // A press from elsewhere that comes over the content takes it.
        assert_eq!(ignore_mouse(true, true, true), Some(false));
    }

    #[test]
    fn card_contains_top_left_converts_screen_coords_and_applies_margin() {
        // Primary screen height 1000; window frame in Cocoa: x=100..500, y=300..700
        // => top-left y is 300..700. With margin [10, 20, 30, 40] (top, left, bottom, right):
        // inset Cocoa rect is x=120..460, y=330..690 => top-left y is 310..670.
        let frame = NSRect::new(NSPoint::new(100.0, 300.0), NSSize::new(400.0, 400.0));
        let margin = [10.0, 20.0, 30.0, 40.0];
        let primary_height = 1000.0;

        assert!(card_contains_top_left(
            frame,
            margin,
            primary_height,
            (120.0, 310.0)
        ));
        assert!(card_contains_top_left(
            frame,
            margin,
            primary_height,
            (460.0, 670.0)
        ));
        assert!(!card_contains_top_left(
            frame,
            margin,
            primary_height,
            (119.0, 400.0)
        ));
        assert!(!card_contains_top_left(
            frame,
            margin,
            primary_height,
            (200.0, 309.0)
        ));
        assert!(!card_contains_top_left(
            frame,
            margin,
            primary_height,
            (200.0, 671.0)
        ));
    }
}
