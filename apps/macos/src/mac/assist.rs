//! The helper pinned to System Settings while the user grants a permission:
//! Agent Screen's icon, which drags into the permission's list, and one line
//! on what to do.
//!
//! A non-activating panel, so System Settings stays the active app. It
//! finds the Settings window in WindowServer's list, which gives bounds
//! without Screen Recording, and sits just below it, or inside its
//! bottom-right corner when the screen has no room.

use super::ax;
use super::cg;
use super::native::primary_height;
use crate::i18n::t;
use agent_screen_model::assist::{Follow, ListSnapshot, TickAction};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCursor, NSDragOperation, NSDraggingContext, NSDraggingItem,
    NSDraggingSession, NSDraggingSource, NSEvent, NSFont, NSImageScaling, NSImageView, NSPanel,
    NSRunningApplication, NSTextField, NSView, NSVisualEffectBlendingMode, NSVisualEffectMaterial,
    NSVisualEffectState, NSVisualEffectView, NSWindowCollectionBehavior, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFNumber, CFRetained};
use objc2_foundation::{NSArray, NSBundle, NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::time::Instant;

const SETTINGS: &str = "com.apple.systempreferences";
const WIDTH: f64 = 392.0;
const HEIGHT: f64 = 92.0;
const INSET: f64 = 18.0;
/// Between the Settings window's bottom edge and the helper below it.
const GAP_BELOW: f64 = 10.0;
/// The icon's well, the icon in it, and the text beside them.
const TILE: f64 = 64.0;
const ICON: f64 = 52.0;
const INSET_X: f64 = 14.0;
const TEXT_X: f64 = INSET_X + TILE + 14.0;
const GAP: f64 = 3.0;
/// Minimum pointer travel in points before starting a drag session, so a
/// stray click on the icon doesn't animate a canceled drag.
const DRAG_THRESHOLD: f64 = 3.0;

/// Monotonic clock in milliseconds shared by `Follow`, `StuckWatch` and
/// `ReturnFocus`.
pub(crate) fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    crate::num::elapsed_ms(*START.get_or_init(Instant::now))
}

/// Monotonic timestamp of the most recent drag session end, for detecting
/// a drop that left a stale entry unchanged.
pub(crate) fn last_drop_ms() -> Option<u64> {
    LAST_DROP_MS.get()
}

fn set_ignores_mouse(ignores: bool) {
    ASSIST.with(|a| {
        if let Some(a) = a.borrow().as_ref() {
            a.panel.setIgnoresMouseEvents(ignores);
        }
    });
}

fn continuous_corners(layer: &objc2_quartz_core::CALayer, radius: f64) {
    // SAFETY: QuartzCore exports this immutable constant since macOS 10.15.
    layer.setCornerCurve(unsafe { objc2_quartz_core::kCACornerCurveContinuous });
    layer.setCornerRadius(radius);
}

fn style_tile(tile: &DragTile) {
    if let Some(layer) = tile.layer() {
        continuous_corners(&layer, 14.0);
        layer.setBackgroundColor(Some(&NSColor::quaternaryLabelColor().CGColor()));
        layer.setBorderWidth(1.0);
        layer.setBorderColor(Some(&NSColor::separatorColor().CGColor()));
    }
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentScreenDragTile"]
    #[ivars = ()]
    struct DragTile;

    unsafe impl NSObjectProtocol for DragTile {}

    unsafe impl NSDraggingSource for DragTile {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operation_mask(
            &self,
            _session: &NSDraggingSession,
            _context: NSDraggingContext,
        ) -> NSDragOperation {
            NSDragOperation::Copy | NSDragOperation::Generic
        }

        #[unsafe(method(draggingSession:willBeginAtPoint:))]
        fn will_begin(&self, _session: &NSDraggingSession, _screen_point: NSPoint) {
            DRAGGING.set(true);
            // When placed inside System Settings' bottom-right corner, letting
            // pointer events pass through the panel ensures dragging across it
            // never blocks drops onto the Settings list beneath.
            set_ignores_mouse(true);
        }

        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn ended(
            &self,
            _session: &NSDraggingSession,
            screen_point: NSPoint,
            operation: NSDragOperation,
        ) {
            DRAGGING.set(false);
            let y_top = primary_height() - screen_point.y;
            let over_settings = LAST_SETTINGS_RECT.get().is_some_and(|w| {
                screen_point.x >= w.x
                    && screen_point.x <= w.x + w.width
                    && y_top >= w.y
                    && y_top <= w.y + w.height
            });
            if operation != NSDragOperation::empty() || over_settings {
                LAST_DROP_MS.set(Some(now_ms()));
            }
            set_ignores_mouse(false);
            if PENDING_HIDE.replace(false) {
                ASSIST.with(|a| {
                    if let Some(a) = a.borrow().as_ref() {
                        a.panel.orderOut(None);
                    }
                });
            }
        }

        #[unsafe(method(ignoreModifierKeysForDraggingSession:))]
        fn ignore_modifiers(&self, _session: &NSDraggingSession) -> bool {
            true
        }
    }

    impl DragTile {
        // Claims hits over the child NSImageView so first-mouse clicks and drags
        // always reach DragTile directly in this non-activating panel.
        #[unsafe(method(hitTest:))]
        fn hit_test(&self, point: NSPoint) -> *mut NSView {
            // SAFETY: `-[NSView hitTest:]` takes an NSPoint and returns the hit NSView or nil, which `*mut NSView`
            // models; `super(self)` calls the superclass implementation on this very object.
            let hit: *mut NSView = unsafe { msg_send![super(self), hitTest: point] };
            if hit.is_null() {
                std::ptr::null_mut()
            } else {
                let view: &NSView = self;
                std::ptr::from_ref::<NSView>(view).cast_mut()
            }
        }

        // The panel never becomes key, so the first click has to count.
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            self.addCursorRect_cursor(self.bounds(), &NSCursor::openHandCursor());
        }

        #[unsafe(method(wantsUpdateLayer))]
        fn wants_update_layer(&self) -> bool {
            true
        }

        // AppKit invokes updateLayer under the view's effectiveAppearance, so
        // dynamic NSColor CGColors always resolve for the active Light/Dark mode.
        #[unsafe(method(updateLayer))]
        fn update_layer(&self) {
            style_tile(self);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            DRAG_ORIGIN.set(Some(event.locationInWindow()));
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            DRAG_ORIGIN.set(None);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let Some(origin) = DRAG_ORIGIN.get() else {
                return;
            };
            let here = event.locationInWindow();
            if (here.x - origin.x).hypot(here.y - origin.y) < DRAG_THRESHOLD {
                return;
            }
            DRAG_ORIGIN.set(None);
            let url = NSBundle::mainBundle().bundleURL();
            let item = NSDraggingItem::initWithPasteboardWriter(
                NSDraggingItem::alloc(),
                ProtocolObject::from_ref(&*url),
            );
            if let Some(path) = url.path() {
                let icon = NSWorkspace::sharedWorkspace().iconForFile(&path);
                icon.setSize(NSSize::new(ICON, ICON));
                let inset = (TILE - ICON) / 2.0;
                let frame = NSRect::new(NSPoint::new(inset, inset), NSSize::new(ICON, ICON));
                // SAFETY: the contents are an NSImage, which AppKit accepts as dragging-item contents (a pasteboard-writable object).
                unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
            }
            let items = NSArray::from_retained_slice(&[item]);
            let session = self.beginDraggingSessionWithItems_event_source(
                &items,
                event,
                ProtocolObject::from_ref(self),
            );
            session.setAnimatesToStartingPositionsOnCancelOrFail(true);
        }
    }
);

impl DragTile {
    fn new(frame: NSRect, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: `this` is an allocated, ivar-initialised `DragTile`; `-[NSView initWithFrame:]` takes an NSRect and returns the initialised object.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

struct Assist {
    panel: Retained<NSPanel>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
}

thread_local! {
    static ASSIST: RefCell<Option<Assist>> = const { RefCell::new(None) };
    static FOLLOW: RefCell<Follow> = RefCell::new(Follow::default());
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
    static PENDING_HIDE: Cell<bool> = const { Cell::new(false) };
    static DRAG_ORIGIN: Cell<Option<NSPoint>> = const { Cell::new(None) };
    static LAST_DROP_MS: Cell<Option<u64>> = const { Cell::new(None) };
    static LAST_SETTINGS_RECT: Cell<Option<crate::model::Rect>> = const { Cell::new(None) };
}

fn label(
    text: &str,
    font: &NSFont,
    color: &NSColor,
    frame: NSRect,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let field = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    field.setFont(Some(font));
    field.setTextColor(Some(color));
    field.setFrame(frame);
    field
}

fn build(mtm: MainThreadMarker) -> Assist {
    let frame = NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, HEIGHT));
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(3); // NSFloatingWindowLevel
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovable(false);
    // SAFETY: the panel is owned by `Retained` here, so AppKit must not release it on close as well; `false` keeps one owner.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );

    let card = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    card.setMaterial(NSVisualEffectMaterial::Popover);
    card.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
    card.setState(NSVisualEffectState::Active);
    card.setWantsLayer(true);
    if let Some(layer) = card.layer() {
        continuous_corners(&layer, 14.0);
        layer.setMasksToBounds(true);
    }

    // A well the icon sits in, so it reads as something to pick up.
    let tile = DragTile::new(
        NSRect::new(
            NSPoint::new(INSET_X, (HEIGHT - TILE) / 2.0),
            NSSize::new(TILE, TILE),
        ),
        mtm,
    );
    tile.setWantsLayer(true);
    tile.setNeedsDisplay(true);
    let inset = (TILE - ICON) / 2.0;
    let icon = NSImageView::initWithFrame(
        NSImageView::alloc(mtm),
        NSRect::new(NSPoint::new(inset, inset), NSSize::new(ICON, ICON)),
    );
    // The icon comes at 32 points; an image view only scales down by default.
    icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    if let Some(path) = NSBundle::mainBundle().bundleURL().path() {
        let image = NSWorkspace::sharedWorkspace().iconForFile(&path);
        image.setSize(NSSize::new(ICON, ICON));
        icon.setImage(Some(&image));
    }
    // Clicks go to DragTile via its hitTest: override; unregister drop targets too.
    // SAFETY: `-[NSView unregisterDraggedTypes]` takes no arguments and returns void.
    let () = unsafe { msg_send![&icon, unregisterDraggedTypes] };
    tile.addSubview(&icon);
    card.addSubview(&tile);

    let title = label(
        "",
        &NSFont::boldSystemFontOfSize(13.0),
        &NSColor::labelColor(),
        NSRect::ZERO,
        mtm,
    );
    let detail = label(
        "",
        &NSFont::systemFontOfSize(11.5),
        &NSColor::secondaryLabelColor(),
        NSRect::ZERO,
        mtm,
    );
    card.addSubview(&title);
    card.addSubview(&detail);
    panel.setContentView(Some(&card));
    Assist {
        panel,
        title,
        detail,
    }
}

/// What the helper asks the user to do.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Step {
    /// Normal grant flow: drag the app icon into System Settings' list (or
    /// toggle an existing switch).
    Drag,
    /// A matching entry is already on or a drag-drop failed to grant, so the
    /// old entry needs removing or resetting.
    StillOff,
    /// Two or more entries with Agent Screen's name appear in System Settings'
    /// list: suggest Reset & Reopen to clear old entries.
    Duplicate,
}

/// Show the helper for `p` and start following System Settings from a fresh
/// cold-launch window.
pub(crate) fn show(p: super::permissions::Permission) {
    PENDING_HIDE.set(false);
    set_content(p, Step::Drag);
    // The permission check's next look places it once System Settings appears.
    FOLLOW.with(|f| f.borrow_mut().start(now_ms()));
}

/// Update the helper's copy in place without resetting the follow state.
pub(crate) fn set_content(p: super::permissions::Permission, step: Step) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    ASSIST.with(|a| {
        let mut a = a.borrow_mut();
        let assist = a.get_or_insert_with(|| build(mtm));
        let (title, detail) = match step {
            Step::Duplicate => (
                t("Duplicate entry in the list", "列表中存在重名条目").to_string(),
                t(
                    "Return to Agent Screen and choose Reset & Reopen to clear old entries.",
                    "返回 Agent Screen，点击“重置并重启”即可清除旧条目。",
                )
                .to_string(),
            ),
            Step::StillOff => (
                t(
                    "Remove the old entry, then drag again",
                    "先移除旧条目，再拖入一次",
                )
                .to_string(),
                t(
                    "Select Agent Screen, press −, then drag the icon at left into the list.",
                    "选中 Agent Screen 点 − 移除，再把左边的图标拖进列表。",
                )
                .to_string(),
            ),
            Step::Drag => (
                t(
                    "Drag the icon at left into the list",
                    "把左边的图标拖进列表",
                )
                .to_string(),
                tf!(
                    "Drop into “{}”, or flip Agent Screen's switch on.",
                    "拖进“{}”列表，或直接打开 Agent Screen 的开关。",
                    p.name()
                ),
            ),
        };
        assist.title.setStringValue(&NSString::from_str(&title));
        assist.detail.setStringValue(&NSString::from_str(&detail));
        // The two lines as one block, centered on the icon's well.
        let width = WIDTH - TEXT_X - INSET_X;
        let fit = |field: &NSTextField| {
            field.setPreferredMaxLayoutWidth(width);
            field.sizeThatFits(NSSize::new(width, 200.0)).height.ceil()
        };
        let (title_h, detail_h) = (fit(&assist.title), fit(&assist.detail));
        let bottom = ((HEIGHT - title_h - GAP - detail_h) / 2.0).round();
        assist.detail.setFrame(NSRect::new(
            NSPoint::new(TEXT_X, bottom),
            NSSize::new(width, detail_h),
        ));
        assist.title.setFrame(NSRect::new(
            NSPoint::new(TEXT_X, bottom + detail_h + GAP),
            NSSize::new(width, title_h),
        ));
    });
}

/// Show the helper at a point, global top-left, without following System
/// Settings; for checking its look.
pub(crate) fn preview(p: super::permissions::Permission, step: Step, x: f64, y: f64) {
    PENDING_HIDE.set(false);
    set_content(p, step);
    FOLLOW.with(|f| f.borrow_mut().stop());
    ASSIST.with(|a| {
        if let Some(a) = a.borrow().as_ref() {
            a.panel.setIgnoresMouseEvents(false);
            a.panel
                .setFrameOrigin(NSPoint::new(x, primary_height() - y - HEIGHT));
            a.panel.orderFrontRegardless();
        }
    });
}

pub(crate) fn hide() {
    FOLLOW.with(|f| f.borrow_mut().stop());
    DRAG_ORIGIN.set(None);
    if DRAGGING.get() {
        PENDING_HIDE.set(true);
        return;
    }
    PENDING_HIDE.set(false);
    ASSIST.with(|a| {
        if let Some(a) = a.borrow().as_ref() {
            a.panel.setIgnoresMouseEvents(false);
            a.panel.orderOut(None);
        }
    });
}

pub(crate) fn is_shown() -> bool {
    FOLLOW.with(|f| f.borrow().is_shown())
}

/// What `tick` follows: whether System Settings runs, its pid, its main window
/// in global top-left points, whether it is the front app, and whether a modal
/// sheet (such as "Quit & Reopen / Later" or Touch ID) is currently open.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    pub running: bool,
    pub pid: Option<i32>,
    window: Option<crate::model::Rect>,
    pub front: bool,
    pub has_sheet: bool,
}

/// Exact display name macOS shows for this bundle in System Settings privacy
/// lists (`CFBundleDisplayName`, falling back to `CFBundleName`), cached once.
pub(crate) fn bundle_display_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let bundle = NSBundle::mainBundle();
        for key in ["CFBundleDisplayName", "CFBundleName"] {
            if let Some(val) = bundle.objectForInfoDictionaryKey(&NSString::from_str(key))
                && let Ok(s) = val.downcast::<NSString>()
            {
                let name = s.to_string();
                if !name.is_empty() {
                    return name;
                }
            }
        }
        "Agent Screen".to_string()
    })
}

/// Inspect System Settings' primary Screen Recording app list via Accessibility
/// when Agent Screen already holds Accessibility permission.
///
/// Runs off the main thread with a 400 ms budget. Walks only the
/// `AXSplitGroup`'s detail child (locale-independent) and requires macOS 15+'s
/// two-list Screen Recording layout ("Screen & System Audio Recording" +
/// "System Audio Recording Only"), which guarantees we never mis-scan
/// Accessibility or another single-list privacy pane and never mix the
/// secondary audio-only list into duplicate counts.
pub(crate) fn inspect_screen_recording_list(pid: i32) -> Option<ListSnapshot> {
    let app_name = bundle_display_name();
    if !ax::is_trusted() || app_name.is_empty() {
        return None;
    }
    let deadline = Instant::now() + std::time::Duration::from_millis(400);
    let root = ax::application(pid);
    let win = ax::elements_attribute(&root, "AXWindows")
        .into_iter()
        .find(|w| ax::string_attribute(w, "AXTitle").is_some_and(|t| !t.is_empty()))?;
    let detail = find_detail_pane(&win, 0, deadline)?;
    let mut lists = Vec::new();
    collect_lists(&detail, 0, deadline, &mut lists);
    // Screen & System Audio Recording on macOS 15+ (our minimum OS) always
    // renders two lists: the primary screen recording list and "System Audio
    // Recording Only". Requiring >= 2 guarantees we are on that pane in every
    // locale and never misread Accessibility's already-ON row.
    if lists.len() < 2 {
        return None;
    }
    let list = &lists[0];
    let toggle_id = format!("{app_name}_Toggle");
    let mut matching_rows = 0u32;
    let mut any_on = false;
    for row in ax::elements_attribute(list, "AXChildren")
        .into_iter()
        .take(250)
    {
        if Instant::now() >= deadline {
            return None;
        }
        if ax::string_attribute(&row, "AXRole").as_deref() != Some("AXRow") {
            continue;
        }
        let (matched, is_on) = inspect_row(&row, app_name, &toggle_id, deadline);
        if matched {
            matching_rows += 1;
            any_on |= is_on;
        }
    }
    Some(ListSnapshot {
        matching_rows,
        any_on,
    })
}

fn find_detail_pane(el: &AXUIElement, depth: usize, deadline: Instant) -> Option<ax::Element> {
    if depth > 6 || Instant::now() >= deadline {
        return None;
    }
    if ax::string_attribute(el, "AXRole").as_deref() == Some("AXSplitGroup") {
        return ax::elements_attribute(el, "AXChildren").into_iter().last();
    }
    for child in ax::elements_attribute(el, "AXChildren") {
        if let Some(found) = find_detail_pane(&child, depth + 1, deadline) {
            return Some(found);
        }
    }
    None
}

fn collect_lists(el: &AXUIElement, depth: usize, deadline: Instant, out: &mut Vec<ax::Element>) {
    if depth > 10 || out.len() >= 2 || Instant::now() >= deadline {
        return;
    }
    let role = ax::string_attribute(el, "AXRole");
    if matches!(role.as_deref(), Some("AXOutline" | "AXTable")) {
        // SAFETY: `el` is a live reference, so the pointer is non-null and valid; `retain` takes its own +1 on the CF object.
        out.push(unsafe { CFRetained::retain(NonNull::from(el)) });
        return;
    }
    if matches!(role.as_deref(), Some("AXToolbar" | "AXScrollBar")) {
        return;
    }
    for child in ax::elements_attribute(el, "AXChildren") {
        collect_lists(&child, depth + 1, deadline, out);
        if out.len() >= 2 {
            return;
        }
    }
}

fn inspect_row(
    row: &AXUIElement,
    app_name: &str,
    toggle_id: &str,
    deadline: Instant,
) -> (bool, bool) {
    let mut name_match = false;
    let mut checkbox_on = None;
    // SAFETY: `row` is a live reference, so the pointer is non-null and valid; `retain` takes its own +1 on the CF object.
    let root = unsafe { CFRetained::retain(NonNull::from(row)) };
    let mut stack = vec![(root, 0usize)];
    while let Some((el, depth)) = stack.pop() {
        if depth > 5 || Instant::now() >= deadline {
            continue;
        }
        match ax::string_attribute(&el, "AXRole").as_deref() {
            Some("AXCheckBox") => {
                if ax::string_attribute(&el, "AXIdentifier").as_deref() == Some(toggle_id) {
                    name_match = true;
                }
                checkbox_on = Some(checkbox_is_on(&el));
            }
            Some("AXStaticText") => {
                if ax::string_attribute(&el, "AXValue").as_deref() == Some(app_name) {
                    name_match = true;
                }
            }
            _ => {
                for child in ax::elements_attribute(&el, "AXChildren") {
                    stack.push((child, depth + 1));
                }
            }
        }
    }
    (name_match, checkbox_on.unwrap_or(false))
}

fn checkbox_is_on(el: &AXUIElement) -> bool {
    let Some(val) = ax::attribute(el, "AXValue") else {
        return false;
    };
    val.downcast_ref::<CFNumber>()
        .and_then(CFNumber::as_i64)
        .is_some_and(|n| n != 0)
}

fn rects_overlap(a: crate::model::Rect, b: crate::model::Rect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

/// Find the Settings window and any modal or macOS auth sheet over it. Off
/// the main thread: the window list can wait on WindowServer for a second
/// when displays change.
pub(crate) fn look() -> Settings {
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        SETTINGS,
    ));
    let pids: Vec<i32> = apps.iter().map(|a| a.processIdentifier()).collect();
    if pids.is_empty() {
        return Settings {
            running: false,
            pid: None,
            window: None,
            front: false,
            has_sheet: false,
        };
    }
    let front = pids.iter().any(|&pid| super::input::is_front(pid));
    let mut main: Option<(i32, u32, crate::model::Rect)> = None;
    let mut sheets: Vec<(u32, crate::model::Rect, bool)> = Vec::new();
    for w in cg::on_screen_windows() {
        let is_settings = pids.contains(&w.target.pid);
        if is_settings
            && main.is_none()
            && w.layer == 0
            && w.bounds.width > 520.0
            && w.bounds.height > 360.0
        {
            main = Some((w.target.pid, w.target.window_id, w.bounds));
            continue;
        }
        if w.bounds.width < 100.0 || w.bounds.height < 80.0 {
            continue;
        }
        // Modal sheets (layer 0) and app-modal alerts (layer 8) of System
        // Settings, plus Touch ID / password prompts owned by coreautha or
        // SecurityAgent.
        if is_settings && matches!(w.layer, 0 | 8) {
            sheets.push((w.target.window_id, w.bounds, false));
        } else if matches!(w.owner_name.as_str(), "SecurityAgent" | "coreautha") {
            sheets.push((w.target.window_id, w.bounds, true));
        }
    }
    let main_id = main.map(|(_, id, _)| id);
    let main_rect = main.map(|(_, _, r)| r);
    let has_sheet = sheets.iter().any(|&(id, bounds, is_auth)| {
        if !is_auth && Some(id) == main_id {
            return false;
        }
        match main_rect {
            Some(r) => rects_overlap(bounds, r),
            None => !is_auth || front,
        }
    });
    Settings {
        running: true,
        pid: main
            .map(|(pid, _, _)| pid)
            .or_else(|| pids.first().copied()),
        window: main_rect,
        front,
        has_sheet,
    }
}

/// Where the helper goes, Cocoa coordinates: just below the Settings
/// window, right edges aligned, so it covers none of the list; inside its
/// bottom-right corner when the screen has no room below.
fn place(w: crate::model::Rect) -> NSPoint {
    let x = w.x + w.width - WIDTH - INSET;
    let below = NSPoint::new(x, primary_height() - (w.y + w.height + GAP_BELOW) - HEIGHT);
    let fits = super::native::screens().iter().any(|(_, _, visible)| {
        below.x >= visible.origin.x
            && below.y >= visible.origin.y
            && below.x + WIDTH <= visible.origin.x + visible.size.width
            && below.y + HEIGHT <= visible.origin.y + visible.size.height
    });
    if fits {
        return below;
    }
    let top = w.y + w.height - HEIGHT - INSET;
    NSPoint::new(x, primary_height() - top - HEIGHT)
}

/// Follow the Settings window. False once System Settings has quit (after
/// appearing) or failed to launch within `STARTUP_GRACE_MS`, so the caller can
/// stop.
pub(crate) fn tick(settings: Settings) -> bool {
    LAST_SETTINGS_RECT.set(settings.window);
    let front_window = settings.window.filter(|_| settings.front);
    let action = FOLLOW.with(|f| {
        f.borrow_mut().tick(
            settings.running,
            front_window.is_some(),
            settings.has_sheet,
            DRAGGING.get(),
            now_ms(),
        )
    });
    ASSIST.with(|a| {
        let a = a.borrow();
        let Some(a) = a.as_ref() else { return };
        match action {
            TickAction::Show => {
                if let Some(w) = front_window {
                    a.panel.setFrameOrigin(place(w));
                    a.panel.orderFrontRegardless();
                }
            }
            TickAction::HideForNow | TickAction::Stop => a.panel.orderOut(None),
            TickAction::Hold => {}
        }
    });
    action != TickAction::Stop
}
