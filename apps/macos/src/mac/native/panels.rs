use super::{keep, later, main_runloop};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly, Message, msg_send, sel};
use objc2_app_kit::{
    NSAnimationContext, NSApplication, NSColor, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSView, NSWindow, NSWindowCollectionBehavior,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::RefCell;
use std::ptr::NonNull;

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
    // GPUI opens every window titled, its content under a hidden title bar.
    // macOS draws a titled window's light rim along its top edge, which
    // showed as a line across the top of the transparent margin. The app
    // draws these windows' outline itself. A new style mask makes the
    // window its own first responder, so GPUI's view, which takes the keys
    // and holds the input context, is made first responder again.
    let responder = window.firstResponder();
    window.setStyleMask(window.styleMask() & !objc2_app_kit::NSWindowStyleMask::Titled);
    if let Some(responder) = responder {
        window.makeFirstResponder(Some(&responder));
    }
    let first = MARGINS.with(|m| {
        let mut m = m.borrow_mut();
        m.push((window.retain(), margin));
        m.len() == 1
    });
    if first {
        let follow = |_: &NSEvent| super::follow_pointer(NSEvent::mouseLocation());
        let mask =
            NSEventMask::MouseMoved | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
        let global = RcBlock::new(move |event: NonNull<NSEvent>| follow(unsafe { event.as_ref() }));
        if let Some(monitor) = NSEvent::addGlobalMonitorForEventsMatchingMask_handler(mask, &global)
        {
            keep(monitor);
        }
        let local = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            follow(unsafe { event.as_ref() });
            event.as_ptr()
        });
        if let Some(monitor) =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &local) }
        {
            keep(monitor);
        }
    }
    super::follow_pointer(NSEvent::mouseLocation());
}

/// The margin `own_shadow` gave `window`, or none.
pub(crate) fn margin(window: &NSWindow) -> [f64; 4] {
    MARGINS.with(|m| {
        m.borrow()
            .iter()
            .find(|(w, _)| std::ptr::eq::<NSWindow>(&**w, window))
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

/// Each visible window with a margin takes mouse events only with the
/// pointer over its content. Called on every move, and when a window moves
/// or resizes. Skips hidden windows to avoid WindowServer fence IPCs while
/// Peek, the Viewer and cards are closed.
pub(crate) fn follow_pointer(at: NSPoint) {
    // A press keeps its window: a drag in the Viewer's picture that leaves
    // the card still ends there.
    let pressed = NSEvent::pressedMouseButtons() != 0;
    MARGINS.with(|m| {
        for (window, margin) in m.borrow().iter() {
            if !window.isVisible() {
                continue;
            }
            let content = inset(window.frame(), *margin);
            let over = at.x >= content.origin.x
                && at.x <= content.origin.x + content.size.width
                && at.y >= content.origin.y
                && at.y <= content.origin.y + content.size.height;
            if pressed && !over && !window.ignoresMouseEvents() {
                continue;
            }
            if window.ignoresMouseEvents() == over {
                window.setIgnoresMouseEvents(!over);
            }
        }
    });
}
// MARK: Windows

/// The AppKit window behind a GPUI window.
pub(crate) fn ns_window(window: &gpui::Window) -> Option<Retained<NSWindow>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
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
    use objc2::ffi::object_setClass;
    use objc2::runtime::{AnyClass, Bool, ClassBuilder, Sel};
    extern "C-unwind" fn yes(_: &AnyObject, _: Sel) -> Bool {
        // Not while the Help Card gives the keyboard back: AppKit must not
        // hand it to the Viewer instead of the user's app.
        Bool::new(!GIVING_BACK.load(std::sync::atomic::Ordering::Relaxed))
    }
    extern "C-unwind" fn no(_: &AnyObject, _: Sel) -> Bool {
        Bool::NO
    }
    let base = window.class();
    let name = format!(
        "AgentScreen{}{}",
        if keyable { "Keyable" } else { "Unkeyable" },
        base.name().to_string_lossy()
    );
    let name = std::ffi::CString::new(name).expect("class name");
    let class = AnyClass::get(&name).or_else(|| {
        let mut builder = ClassBuilder::new(&name, base)?;
        unsafe {
            builder.add_method(
                sel!(canBecomeKeyWindow),
                if keyable { yes } else { no } as extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(canBecomeMainWindow),
                no as extern "C-unwind" fn(_, _) -> _,
            );
        }
        Some(builder.register())
    });
    if let Some(class) = class {
        unsafe {
            object_setClass(
                std::ptr::from_ref::<NSWindow>(window).cast_mut().cast(),
                std::ptr::from_ref::<AnyClass>(class).cast(),
            )
        };
    }
}

/// Per-window keyable state for `set_keyable_while_typing` cards, paired with
/// a legacy global flag for `HelpCard` (`card_keys(bool)`) so hiding or
/// dismissing `DeviceCard` never clobbers `HelpCard`'s active text input.
#[derive(Default)]
struct CardKeyRegistry {
    global: bool,
    windows: std::collections::HashSet<usize>,
}

impl CardKeyRegistry {
    fn set_global(&mut self, on: bool) {
        self.global = on;
    }

    fn set_window(&mut self, addr: usize, on: bool) {
        if on {
            self.windows.insert(addr);
        } else {
            self.windows.remove(&addr);
        }
    }

    fn clear_window(&mut self, addr: usize) {
        self.windows.remove(&addr);
    }

    fn can_become_key(&self, addr: usize) -> bool {
        self.global || self.windows.contains(&addr)
    }

    fn any_on(&self) -> bool {
        self.global || !self.windows.is_empty()
    }
}

fn card_key_registry() -> &'static std::sync::Mutex<CardKeyRegistry> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<CardKeyRegistry>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(CardKeyRegistry::default()))
}

fn window_addr(window: &NSWindow) -> usize {
    std::ptr::from_ref::<NSWindow>(window) as usize
}

/// Make `window` keyable only while `card_keys(true)` or
/// `card_keys_for(window, true)`, as `set_keyable` does for good: cards take
/// the keyboard for their text field and at no other time, so a click on
/// their buttons leaves the user's app the keyboard. Never main.
pub(crate) fn set_keyable_while_typing(window: &NSWindow) {
    use objc2::ffi::object_setClass;
    use objc2::runtime::{AnyClass, Bool, ClassBuilder, Sel};
    extern "C-unwind" fn typing(this: &AnyObject, _: Sel) -> Bool {
        if GIVING_BACK.load(std::sync::atomic::Ordering::Relaxed) {
            return Bool::NO;
        }
        let addr = std::ptr::from_ref::<AnyObject>(this) as usize;
        let allowed = card_key_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .can_become_key(addr);
        Bool::new(allowed)
    }
    extern "C-unwind" fn no(_: &AnyObject, _: Sel) -> Bool {
        Bool::NO
    }
    let base = window.class();
    let name = format!("AgentScreenTyping{}", base.name().to_string_lossy());
    let name = std::ffi::CString::new(name).expect("class name");
    let class = AnyClass::get(&name).or_else(|| {
        let mut builder = ClassBuilder::new(&name, base)?;
        unsafe {
            builder.add_method(
                sel!(canBecomeKeyWindow),
                typing as extern "C-unwind" fn(_, _) -> _,
            );
            builder.add_method(
                sel!(canBecomeMainWindow),
                no as extern "C-unwind" fn(_, _) -> _,
            );
        }
        Some(builder.register())
    });
    if let Some(class) = class {
        unsafe {
            object_setClass(
                std::ptr::from_ref::<NSWindow>(window).cast_mut().cast(),
                std::ptr::from_ref::<AnyClass>(class).cast(),
            )
        };
    }
}

/// The Help Card's reply field opened (true) or closed.
pub(crate) fn card_keys(on: bool) {
    card_key_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set_global(on);
}

/// Mark a specific typing card window (e.g. `DeviceCard`) as keyable (`true`)
/// or unkeyable (`false`) without disturbing other cards such as `HelpCard`.
pub(crate) fn card_keys_for(window: &NSWindow, on: bool) {
    card_key_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set_window(window_addr(window), on);
}

/// Whether any typing card (global Help Card or a registered card window) may
/// take the keyboard now.
pub(crate) fn card_keys_on() -> bool {
    card_key_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .any_on()
}

/// Set while a card gives the keyboard back, until the next turn of the run
/// loop: no Agent Screen window may become key meanwhile.
static GIVING_BACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Give the keyboard back to the user's app if `window` has it. The card is
/// a non-activating panel: the user's app stayed active while it typed, and
/// a panel like that gives the keyboard back only by leaving the screen. So
/// it leaves and comes straight back, in one turn of the run loop, without
/// taking the keyboard again, and while it is away no other Agent Screen
/// window, such as the Viewer, may take it.
pub(crate) fn give_up_keys(window: &NSWindow) {
    use std::sync::atomic::Ordering;
    card_key_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear_window(window_addr(window));
    if !window.isKeyWindow() {
        return;
    }
    GIVING_BACK.store(true, Ordering::Relaxed);
    window.orderOut(None);
    window.orderFrontRegardless();
    super::follow_pointer(NSEvent::mouseLocation());
    later(|| GIVING_BACK.store(false, Ordering::Relaxed));
}

/// Take `window` off the screen without AppKit handing the keyboard to
/// another Agent Screen window, such as the Viewer: the user's app keeps
/// it.
pub(crate) fn hide_giving_back(window: &NSWindow) {
    use std::sync::atomic::Ordering;
    card_key_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear_window(window_addr(window));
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
    static ON_TERMINATE: std::cell::RefCell<Option<Box<dyn Fn() -> bool>>> =
        const { std::cell::RefCell::new(None) };
}

/// Answer the app delegate's `applicationShouldTerminate:` with `hold`:
/// true makes the quit wait for `reply_terminate`.
///
/// GPUI sends `terminate:` from a main-queue block, and the quit waits in a
/// nested run loop inside it, so no GPUI task runs until it is answered.
/// `hold` therefore does its work right away or on its own thread.
pub(crate) fn intercept_terminate(mtm: objc2::MainThreadMarker, hold: impl Fn() -> bool + 'static) {
    use objc2::ffi::object_setClass;
    use objc2::runtime::{AnyClass, ClassBuilder, Sel};
    extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
        let later = ON_TERMINATE.with(|f| f.borrow().as_ref().is_some_and(|hold| hold()));
        // NSTerminateLater or NSTerminateNow
        if later { 2 } else { 1 }
    }
    ON_TERMINATE.with(|f| *f.borrow_mut() = Some(Box::new(hold)));
    let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
    let Some(delegate) = app.delegate() else {
        return;
    };
    let delegate: &AnyObject = delegate.as_ref();
    let base = delegate.class();
    let name = format!("AgentScreenQuitting{}", base.name().to_string_lossy());
    let name = std::ffi::CString::new(name).expect("class name");
    let class = AnyClass::get(&name).or_else(|| {
        let mut builder = ClassBuilder::new(&name, base)?;
        unsafe {
            builder.add_method(
                sel!(applicationShouldTerminate:),
                should_terminate as extern "C-unwind" fn(_, _, _) -> _,
            );
        }
        Some(builder.register())
    });
    if let Some(class) = class {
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
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            objc2_app_kit::NSApplication::sharedApplication(mtm)
                .replyToApplicationShouldTerminate(true);
        }
    });
}

pub(crate) const LEVEL_FLOATING: isize = 3;
pub(crate) const LEVEL_POP_UP_MENU: isize = 101;

/// Move and size `window` so its card fills `frame`: a window that draws
/// its own shadow (`own_shadow`) takes its margin around it.
pub(crate) fn set_frame(window: &NSWindow, frame: NSRect) {
    window.setFrame_display(super::outset(frame, super::margin(window)), true);
    window.invalidateShadow();
    super::follow_pointer(NSEvent::mouseLocation());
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
    super::follow_pointer(NSEvent::mouseLocation());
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
    use objc2_app_kit::{NSBackingStoreType, NSWindowStyleMask};
    let mtm = MainThreadMarker::new()?;
    ANCHOR.with(|anchor| {
        let mut anchor = anchor.borrow_mut();
        let window = anchor.get_or_insert_with(|| {
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1.0, 1.0)),
                    NSWindowStyleMask::Borderless,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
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
        u32::try_from(window.windowNumber()).ok()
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
        let context = unsafe { context.as_ref() };
        context.setDuration(seconds);
        let timing = match curve {
            Curve::Settle => CAMediaTimingFunction::functionWithControlPoints(0.16, 1.0, 0.3, 1.0),
            Curve::Spring => CAMediaTimingFunction::functionWithControlPoints(0.34, 1.4, 0.64, 1.0),
            Curve::EaseIn => {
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

pub(crate) fn animate_frame(window: &NSWindow, frame: NSRect, seconds: f64, curve: Curve) {
    let m = margin(window);
    if m != [0.0; 4] && window.isVisible() {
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
    let refresh = (m != [0.0; 4])
        .then(|| Box::new(|| super::follow_pointer(NSEvent::mouseLocation())) as Box<dyn Fn()>);
    run_animation(
        seconds,
        curve,
        move || {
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
    super::inset(window.frame(), margin(window))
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

/// Queue one mouse event (down, dragged or up) for `window` at `(x, y)`,
/// in window points from the top-left corner. Like [`post_click`] it only
/// enters AppKit's event queue: the real pointer stays where it is.
pub(crate) fn post_mouse_event(
    window: &NSWindow,
    kind: NSEventType,
    (x, y): (f64, f64),
    pressure: f32,
) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let height = window
        .contentView()
        .ok_or("no content view")?
        .frame()
        .size
        .height;
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        NSPoint::new(x, height - y),
        NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        pressure,
    )
    .ok_or("no event")?;
    NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false);
    Ok(())
}

/// Queue one trackpad-style scroll event for `window` at `(x, y)`, in
/// window points from the top-left corner. `phase` is the `NSEvent` scroll
/// phase (1 began, 2 changed, 4 ended). The event is built from a
/// CoreGraphics scroll event addressed to the window and handed to AppKit's
/// queue only: nothing reaches the HID system, so the real pointer stays
/// where it is.
#[expect(
    clippy::cast_possible_truncation,
    reason = "one scroll step is a few hundred points, far inside i32"
)]
pub(crate) fn post_scroll_wheel(
    window: &NSWindow,
    (x, y): (f64, f64),
    (dx, dy): (f64, f64),
    phase: u32,
) -> Result<(), String> {
    use objc2_core_foundation::CGPoint;
    use objc2_core_graphics::{CGEvent, CGEventField, CGScrollEventUnit};
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let height = window
        .contentView()
        .ok_or("no content view")?
        .frame()
        .size
        .height;
    // Window point -> Cocoa screen point -> CoreGraphics global point.
    let screen = window.convertPointToScreen(NSPoint::new(x, height - y));
    let cg_at = CGPoint::new(screen.x, super::primary_height() - screen.y);
    let cg = CGEvent::new_scroll_wheel_event2(
        None,
        CGScrollEventUnit::Pixel,
        2,
        dy.round() as i32,
        dx.round() as i32,
        0,
    )
    .ok_or("no scroll event")?;
    let e = Some(&*cg);
    CGEvent::set_location(e, cg_at);
    CGEvent::set_integer_value_field(e, CGEventField::ScrollWheelEventIsContinuous, 1);
    CGEvent::set_integer_value_field(
        e,
        CGEventField::ScrollWheelEventScrollPhase,
        i64::from(phase),
    );
    CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis1, dy);
    CGEvent::set_double_value_field(e, CGEventField::ScrollWheelEventPointDeltaAxis2, dx);
    let number = window.windowNumber() as i64;
    CGEvent::set_integer_value_field(e, CGEventField::MouseEventWindowUnderMousePointer, number);
    CGEvent::set_integer_value_field(
        e,
        CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
        number,
    );
    let event = NSEvent::eventWithCGEvent(&cg).ok_or("no event")?;
    NSApplication::sharedApplication(mtm).postEvent_atStart(&event, false);
    Ok(())
}

#[cfg(test)]
mod card_key_registry_tests {
    use super::*;

    #[test]
    fn clearing_device_card_window_never_clobbers_help_card_global_typing() {
        let mut reg = CardKeyRegistry::default();
        let help_win = 0x1000usize;
        let device_win = 0x2000usize;

        assert!(!reg.any_on());
        assert!(!reg.can_become_key(help_win));
        assert!(!reg.can_become_key(device_win));

        // HelpCard opens reply field via global card_keys(true).
        reg.set_global(true);
        assert!(reg.any_on());
        assert!(reg.can_become_key(help_win));

        // DeviceCard hides/clears its window: HelpCard stays keyable.
        reg.clear_window(device_win);
        assert!(reg.any_on());
        assert!(reg.can_become_key(help_win));

        // Closing HelpCard clears global.
        reg.set_global(false);
        assert!(!reg.any_on());
        assert!(!reg.can_become_key(help_win));

        // DeviceCard focuses its remote field per-window; HelpCard stays unkeyable.
        reg.set_window(device_win, true);
        assert!(reg.any_on());
        assert!(reg.can_become_key(device_win));
        assert!(!reg.can_become_key(help_win));

        // HelpCard closing global flag does not clear DeviceCard's window entry.
        reg.set_global(false);
        assert!(reg.any_on());
        assert!(reg.can_become_key(device_win));

        // DeviceCard releases keys.
        reg.clear_window(device_win);
        assert!(!reg.any_on());
        assert!(!reg.can_become_key(device_win));
    }
}
