use super::{MenuAction, Native, keep, main_async, send};
use crate::i18n::t;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSColor, NSControlStateValueOn, NSEvent, NSEventMask, NSEventModifierFlags,
    NSEventType, NSImage, NSMenu, NSMenuItem, NSRunningApplication, NSStatusBar, NSStatusItem,
    NSTrackingArea, NSTrackingAreaOptions,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::cell::{Cell, RefCell};

// MARK: Menu bar icon

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentScreenIconTarget"]
    struct IconTarget;

    impl IconTarget {
        #[unsafe(method(clicked:))]
        fn clicked(&self, _sender: &AnyObject) {
            let mtm = MainThreadMarker::from(self);
            let event = NSApplication::sharedApplication(mtm).currentEvent();
            let kind = event.as_ref().map(|e| e.r#type());
            let gesture = event.as_ref().map_or(0, |e| u64::try_from(e.eventNumber()).unwrap_or(0));
            if let Some(event) = status_icon_event(kind, gesture) { send(event); }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {
            send(Native::IconHover(true));
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            send(Native::IconHover(false));
        }
    }
);

pub(crate) struct StatusIcon {
    item: Retained<NSStatusItem>,
    asking_count: Cell<usize>,
    needs_setup: Cell<bool>,
    working: Cell<bool>,
    /// YOLO is on: the icon is red in every state (ADR 0025).
    yolo: Cell<bool>,
    /// A downloaded update's version, until it installs (ADR 0012).
    update: RefCell<Option<String>>,
}

/// The icon's pictures, made by assets/status/make.py.
const ICON_IDLE: &str = include_str!("../../../assets/status/idle.svg");
const ICON_WORKING: &str = include_str!("../../../assets/status/working.svg");
const ICON_ASKING: &str = include_str!("../../../assets/status/asking.svg");
const ICON_SETUP: &str = include_str!("../../../assets/status/setup.svg");

/// Build a status bar `NSImage` from SVG source (20 by 18 pt). When
/// `tint_hex` is `None`, mark it as a template image so macOS adapts it to
/// light and dark menu bars. When `tint_hex` is `Some`, bake the color into
/// the SVG and disable template mode: on macOS 15/26 vibrancy menu bars,
/// `NSStatusBarButton.setContentTintColor` can be ignored for SVG-backed
/// template images, rendering YOLO red as flat black.
fn apply_svg_tint<'a>(svg: &'a str, tint_hex: Option<&str>) -> std::borrow::Cow<'a, str> {
    match tint_hex {
        Some(hex) => {
            std::borrow::Cow::Owned(svg.replacen("<svg ", &format!("<svg fill=\"{hex}\" "), 1))
        }
        None => std::borrow::Cow::Borrowed(svg),
    }
}

fn status_svg_image(svg: &str, tint_hex: Option<&str>) -> Option<Retained<NSImage>> {
    let rendered = apply_svg_tint(svg, tint_hex);
    let data = objc2_foundation::NSData::with_bytes(rendered.as_bytes());
    let image = NSImage::initWithData(<NSImage as objc2::AnyThread>::alloc(), &data)?;
    image.setTemplate(tint_hex.is_none());
    Some(image)
}

/// Where AppKit keeps the icon's place in the menu bar, and Agent Screen's
/// copy of a place where it showed on the user's screen: reinstalling
/// leaves AppKit's value off every screen, among the icons a full menu bar
/// hides.
const ICON_PLACE: &str = "NSStatusItem Preferred Position Item-0";
const ICON_PLACE_SHOWN: &str = "AgentScreen Icon Position Shown";

fn status_icon_mask() -> NSEventMask {
    NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp
}

pub(crate) fn status_icon_event(kind: Option<NSEventType>, gesture: u64) -> Option<Native> {
    // A cancelled right press may not send a valid button-up action. It
    // must never freeze the left-button transaction or become a left click.
    if kind == Some(NSEventType::RightMouseDown) {
        return None;
    }
    Some(match kind {
        Some(NSEventType::LeftMouseDown) => Native::IconPressed { gesture },
        Some(NSEventType::LeftMouseUp) => Native::IconClicked {
            right: false,
            mouse: true,
        },
        Some(NSEventType::RightMouseUp) => Native::IconClicked {
            right: true,
            mouse: true,
        },
        _ => Native::IconClicked {
            right: false,
            mouse: false,
        },
    })
}

impl StatusIcon {
    pub(crate) fn install(mtm: MainThreadMarker) -> Self {
        // Back where the user last saw it, before AppKit places it.
        let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
        if let Some(shown) = defaults.objectForKey(&NSString::from_str(ICON_PLACE_SHOWN)) {
            // SAFETY: `shown` was read from `NSUserDefaults`, so it is a property-list object it can store again, and the key is a live `NSString`.
            unsafe { defaults.setObject_forKey(Some(&shown), &NSString::from_str(ICON_PLACE)) };
        }
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(-2.0); // NSSquareStatusItemLength
        // SAFETY: `alloc` returns a fresh uninitialised `IconTarget`, and `init` takes no arguments and hands back the initialised object.
        let target: Retained<IconTarget> = unsafe { msg_send![IconTarget::alloc(mtm), init] };
        if let Some(button) = item.button(mtm) {
            // SAFETY: `target` is a live `IconTarget` that implements `clicked:`, and
            // `sendActionOn:` takes an event mask and returns the previous one as an integer.
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(clicked:)));
                let _: isize = msg_send![&button, sendActionOn: status_icon_mask().0];
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveAlways
                | NSTrackingAreaOptions::InVisibleRect;
            // SAFETY: `alloc` gives a fresh uninitialised `NSTrackingArea`, `target` is a live owner, and the rect, options and nil `userInfo` are valid.
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    <NSTrackingArea as objc2::AnyThread>::alloc(),
                    NSRect::ZERO,
                    options,
                    Some(&target),
                    None,
                )
            };
            button.addTrackingArea(&area);
        }
        keep(Retained::into_super(Retained::into_super(target)));
        let icon = Self {
            item,
            asking_count: Cell::new(0),
            needs_setup: Cell::new(false),
            working: Cell::new(false),
            yolo: Cell::new(false),
            update: RefCell::new(None),
        };
        icon.redraw();
        icon
    }

    /// A raised hand with the pending approval count while any request asks
    /// for the user (#206).
    pub(crate) fn set_asking_count(&self, count: usize) {
        self.asking_count.set(count);
        self.redraw();
    }

    pub(crate) fn asking_count(&self) -> usize {
        self.asking_count.get()
    }

    /// The icon shows on the user's screen: keep AppKit's place for it, to
    /// restore at the next launch.
    pub(crate) fn keep_place() {
        let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
        let (place, shown) = (
            NSString::from_str(ICON_PLACE),
            NSString::from_str(ICON_PLACE_SHOWN),
        );
        if defaults.objectForKey(&place).is_none() {
            return;
        }
        let now = defaults.doubleForKey(&place);
        #[expect(
            clippy::float_cmp,
            reason = "exact comparison is the rule: an epsilon misses real changes of small values"
        )]
        let changed = defaults.doubleForKey(&shown) != now;
        if defaults.objectForKey(&shown).is_none() || changed {
            defaults.setDouble_forKey(now, &shown);
        }
    }

    /// Which picture shows: idle, working, asking or setup.
    pub(crate) fn state(&self) -> &'static str {
        if self.needs_setup.get() {
            "setup"
        } else if self.asking_count.get() > 0 {
            "asking"
        } else if self.working.get() {
            "working"
        } else {
            "idle"
        }
    }

    /// A downloaded update waits: the icon's tooltip says so until it
    /// installs, as the menu's Restart to Update does.
    pub(crate) fn set_update(&self, version: Option<String>) {
        if *self.update.borrow() == version {
            return;
        }
        *self.update.borrow_mut() = version;
        self.redraw();
    }

    /// The update the icon's tooltip names, for `debugIcon`.
    pub(crate) fn update(&self) -> Option<String> {
        self.update.borrow().clone()
    }

    /// Red while YOLO is on.
    pub(crate) fn set_yolo(&self, yolo: bool) {
        self.yolo.set(yolo);
        self.redraw();
    }

    /// The icon's tint for `debugIcon`: "red" while YOLO is on.
    pub(crate) fn tint(&self) -> Option<&'static str> {
        self.yolo.get().then_some("red")
    }

    /// The front screen filled while any display is in use.
    pub(crate) fn set_working(&self, working: bool) {
        self.working.set(working);
        self.redraw();
    }

    /// A struck-through, orange icon while a permission is missing: nothing
    /// works until the user grants it.
    pub(crate) fn set_needs_setup(&self, needs: bool) {
        self.needs_setup.set(needs);
        self.redraw();
    }

    fn redraw(&self) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let Some(button) = self.item.button(mtm) else {
            return;
        };
        let asking_count = self.asking_count.get();
        let badge_count = if self.needs_setup.get() {
            0
        } else {
            asking_count
        };
        let (svg, description): (&str, String) = if self.needs_setup.get() {
            (
                ICON_SETUP,
                t("Agent Screen: needs permissions", "Agent Screen：需要权限").to_string(),
            )
        } else if asking_count > 1 {
            (
                ICON_ASKING,
                tf!(
                    "Agent Screen: {asking_count} requests wait for you",
                    "Agent Screen：{asking_count} 项请求待处理"
                ),
            )
        } else if asking_count == 1 {
            (
                ICON_ASKING,
                t(
                    "Agent Screen: a request waits for you",
                    "Agent Screen：1 项请求待处理",
                )
                .to_string(),
            )
        } else if self.working.get() {
            (
                ICON_WORKING,
                t(
                    "Agent Screen: displays in use",
                    "Agent Screen：显示器使用中",
                )
                .to_string(),
            )
        } else if agent_screen_mcp::endpoint::is_dev_build() {
            (ICON_IDLE, "Agent Screen Dev".to_string())
        } else {
            (ICON_IDLE, "Agent Screen".to_string())
        };
        let description = match self.update.borrow().as_deref() {
            Some(version) => format!(
                "{description}\n{}",
                tf!(
                    "Agent Screen {version} is ready: Restart to Update in this menu",
                    "Agent Screen {version} 已就绪：在此菜单中重启以更新"
                )
            ),
            None => description,
        };
        // -1.0 is NSVariableStatusItemLength; -2.0 is NSSquareStatusItemLength.
        self.item
            .setLength(if badge_count > 0 { -1.0 } else { -2.0 });
        // A development build shows purple, to tell it from the installed app.
        let (tint, tint_hex) = if self.yolo.get() {
            (Some(NSColor::systemRedColor()), Some("#FF3B30"))
        } else if self.needs_setup.get() || asking_count > 0 {
            (Some(NSColor::systemOrangeColor()), Some("#FF9500"))
        } else if agent_screen_mcp::endpoint::is_dev_build() {
            (Some(NSColor::systemPurpleColor()), Some("#AF52DE"))
        } else {
            (None, None)
        };
        if let Some(image) = status_svg_image(svg, tint_hex) {
            image.setAccessibilityDescription(Some(&NSString::from_str(&description)));
            button.setImage(Some(&image));
        }
        if badge_count > 0 {
            button.setTitle(&NSString::from_str(&format!(" {badge_count}")));
            // 7 is NSCellImagePosition::NSImageLeading.
            // SAFETY: `setImagePosition:` takes an `NSCellImagePosition` integer and returns nothing; this value is one of its cases.
            unsafe {
                let _: () = msg_send![&button, setImagePosition: 7usize];
            }
        } else {
            button.setTitle(&NSString::from_str(""));
            // 1 is NSCellImagePosition::NSImageOnly.
            // SAFETY: `setImagePosition:` takes an `NSCellImagePosition` integer and returns nothing; this value is one of its cases.
            unsafe {
                let _: () = msg_send![&button, setImagePosition: 1usize];
            }
        }
        button.setToolTip(Some(&NSString::from_str(&description)));
        button.setContentTintColor(tint.as_deref());
    }

    /// The icon's frame in Cocoa screen coordinates.
    pub(crate) fn frame(&self) -> Option<NSRect> {
        let mtm = MainThreadMarker::new()?;
        let button = self.item.button(mtm)?;
        let window = button.window()?;
        let in_window = button.convertRect_toView(button.bounds(), None);
        Some(window.convertRectToScreen(in_window))
    }

    /// Show a menu from the icon, the way a status item menu appears.
    pub(crate) fn pop_up(&self, menu: Retained<NSMenu>) {
        let item = self.item.clone();
        main_async(move || {
            let mtm = MainThreadMarker::new().expect("main thread");
            item.setMenu(Some(&menu));
            if let Some(button) = item.button(mtm) {
                let _menu = crate::mac::hang::Modal::open();
                // SAFETY: `button` is the live status bar button, got on the main thread through `item.button(mtm)`; a nil sender is allowed.
                unsafe { button.performClick(None) };
            }
            item.setMenu(None);
        });
    }
}

// MARK: Menus

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentScreenMenuTarget"]
    #[ivars = MenuAction]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(chosen:))]
        fn chosen(&self, _sender: &AnyObject) {
            send(Native::Menu(self.ivars().clone()));
        }
    }
);

impl MenuTarget {
    fn new(action: MenuAction, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(action);
        // SAFETY: `this` is freshly allocated with its ivars set, as `init` requires, and `init` takes no arguments.
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct Menu {
    menu: Retained<NSMenu>,
    mtm: MainThreadMarker,
}

impl Menu {
    pub(crate) fn new(title: &str) -> Self {
        let mtm = MainThreadMarker::new().expect("main thread");
        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
        menu.setAutoenablesItems(false);
        Self { menu, mtm }
    }

    fn item(&self, title: &str) -> Retained<NSMenuItem> {
        // SAFETY: `alloc` gives a fresh uninitialised `NSMenuItem`, the title and key equivalent are live `NSString`s, and a nil action is allowed.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(self.mtm),
                &NSString::from_str(title),
                None,
                &NSString::new(),
            )
        };
        self.menu.addItem(&item);
        item
    }

    /// An item that sends `action` when chosen.
    pub(crate) fn action(&self, title: &str, action: MenuAction) -> Retained<NSMenuItem> {
        let item = self.item(title);
        let target = MenuTarget::new(action, self.mtm);
        // SAFETY: `target` is a live `MenuTarget` that implements `chosen:`, and the item's represented object keeps it alive as long as the item.
        unsafe {
            item.setTarget(Some(&target));
            item.setAction(Some(sel!(chosen:)));
            // NSMenuItem holds its target weakly; its represented object
            // keeps the target alive exactly as long as the item.
            item.setRepresentedObject(Some(&target));
        }
        item
    }

    pub(crate) fn disabled(&self, title: &str) -> Retained<NSMenuItem> {
        let item = self.item(title);
        item.setEnabled(false);
        item
    }

    pub(crate) fn submenu(&self, title: &str, submenu: Self) -> Retained<NSMenuItem> {
        let item = self.item(title);
        let Self { menu, .. } = submenu;
        item.setSubmenu(Some(&menu));
        item
    }

    pub(crate) fn separator(&self) {
        self.menu.addItem(&NSMenuItem::separatorItem(self.mtm));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.menu.numberOfItems() == 0
    }

    pub(crate) fn into_native(self) -> Retained<NSMenu> {
        self.menu
    }

    /// Pop the menu up with its top-left corner at a Cocoa screen point.
    pub(crate) fn pop_up_at(self, x: f64, y: f64) {
        let menu = self.menu;
        main_async(move || {
            let _menu = crate::mac::hang::Modal::open();
            menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(x, y), None);
        });
    }
}

/// Set an item's key equivalent and modifier mask.
pub(crate) fn set_key_equivalent(item: &NSMenuItem, key: &str, mask: NSEventModifierFlags) {
    item.setKeyEquivalent(&NSString::from_str(&key.to_lowercase()));
    item.setKeyEquivalentModifierMask(mask);
}

pub(crate) fn set_checked(item: &NSMenuItem) {
    item.setState(NSControlStateValueOn);
}

/// An app's icon at menu size.
pub(crate) fn set_app_icon(item: &NSMenuItem, pid: i32) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
        return;
    };
    let Some(icon) = app.icon() else { return };
    // SAFETY: `copy` takes no arguments and returns an owned copy of the `NSImage`, which conforms to `NSCopying`.
    let icon: Retained<NSImage> = unsafe { msg_send![&icon, copy] };
    icon.setSize(NSSize::new(16.0, 16.0));
    item.setImage(Some(&icon));
}

/// The icon of the app `pid` as PNG bytes, about `points` square at 2x,
/// for a GPUI image.
pub(crate) fn app_icon_png(pid: i32, points: f64) -> Option<Vec<u8>> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
    use objc2_foundation::NSDictionary;
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    let icon = app.icon()?;
    let side = points * 2.0;
    let mut rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side));
    // SAFETY: `rect` is a live local the call may update; the graphics context and hints are nil, which it accepts.
    let image = unsafe { icon.CGImageForProposedRect_context_hints(&raw mut rect, None, None) }?;
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &image);
    // SAFETY: `rep` is a live bitmap representation, `PNG` is a file type it supports, and the properties dictionary is empty and live.
    let png = unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}

/// Menu bar heights measured since the screens last changed. Measuring asks
/// WindowServer for the display's spaces, which blocks while displays are
/// being added or removed; the Viewer reads it every frame.
static MENU_BARS: parking_lot::Mutex<Vec<(u32, f64)>> = parking_lot::Mutex::new(Vec::new());

/// The cached height for `display`, or `measure`'s, kept for next time.
/// Without a measurement (off the main thread, or no such screen) it's the
/// standard 24 pt and nothing is kept.
fn cached_menu_bar(display: u32, measure: impl FnOnce() -> Option<f64>) -> f64 {
    let mut bars = MENU_BARS.lock();
    if let Some(&(_, height)) = bars.iter().find(|(id, _)| *id == display) {
        return height;
    }
    match measure() {
        Some(height) => {
            bars.push((display, height));
            height
        }
        None => 24.0,
    }
}

/// Measure again after the screens change.
pub(crate) fn forget_menu_bars() {
    MENU_BARS.lock().clear();
}

/// Height of the menu bar on a display, in points.
pub(crate) fn menu_bar_height(display: u32) -> f64 {
    cached_menu_bar(display, || {
        MainThreadMarker::new().and_then(|mtm| measure_menu_bar(mtm, display))
    })
}

fn measure_menu_bar(mtm: MainThreadMarker, display: u32) -> Option<f64> {
    for screen in &objc2_app_kit::NSScreen::screens(mtm) {
        let number = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"));
        let Some(number) = number.and_then(|n| n.downcast::<objc2_foundation::NSNumber>().ok())
        else {
            continue;
        };
        if number.unsignedIntValue() == display {
            let frame = screen.frame();
            let visible = screen.visibleFrame();
            let bar =
                (frame.origin.y + frame.size.height) - (visible.origin.y + visible.size.height);
            return Some(bar.max(24.0));
        }
    }
    None
}

#[cfg(test)]
mod peek_activation_tests {
    use super::*;
    use agent_screen_model::peek::{Effect, Intent, Mode};

    #[test]
    fn status_button_down_and_up_share_one_action_owner_and_commit_once() {
        assert!(status_icon_mask().contains(NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp));
        assert!(!status_icon_mask().contains(NSEventMask::RightMouseDown));
        assert!(status_icon_mask().contains(NSEventMask::RightMouseUp));
        assert!(status_icon_event(Some(NSEventType::RightMouseDown), 9).is_none());
        assert!(matches!(
            status_icon_event(Some(NSEventType::RightMouseUp), 10),
            Some(Native::IconClicked {
                right: true,
                mouse: true
            })
        ));
        let mut intent = Intent::default();
        if let Native::IconPressed { gesture } =
            status_icon_event(Some(NSEventType::LeftMouseDown), 7).unwrap()
        {
            intent.press(gesture);
        }
        assert_eq!(intent.mode(), Mode::Closed);
        assert!(matches!(
            status_icon_event(Some(NSEventType::LeftMouseUp), 8).unwrap(),
            Native::IconClicked {
                mouse: true,
                right: false
            }
        ));
        assert_eq!(intent.release(true), Effect::Show);
        assert_eq!(intent.release(true), Effect::None);
        assert!(matches!(
            status_icon_event(None, 0).unwrap(),
            Native::IconClicked {
                mouse: false,
                right: false
            }
        ));
    }
}

#[cfg(test)]
#[expect(clippy::float_cmp, reason = "exact float equality in cache tests")]
mod menu_bar_cache_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_frame_after_the_first_does_not_ask_window_server_again() {
        // Display ids no real screen uses, so the shared cache can't clash.
        let (display, other) = (0xA5A5_0001, 0xA5A5_0002);
        let asked = Cell::new(0);
        let measure = || {
            asked.set(asked.get() + 1);
            Some(33.0)
        };
        assert_eq!(cached_menu_bar(display, measure), 33.0);
        for _ in 0..60 {
            assert_eq!(cached_menu_bar(display, measure), 33.0);
        }
        assert_eq!(asked.get(), 1, "a Viewer frame measured again");
        // No measurement, as off the main thread: the default, not kept.
        assert_eq!(cached_menu_bar(other, || None), 24.0);
        assert_eq!(cached_menu_bar(other, || Some(40.0)), 40.0);
        // The screens changed: measure once more.
        forget_menu_bars();
        assert_eq!(cached_menu_bar(display, || Some(37.0)), 37.0);
        assert_eq!(cached_menu_bar(display, measure), 37.0);
        assert_eq!(asked.get(), 1);
    }
}

#[cfg(test)]
mod svg_tint_tests {
    use super::*;

    #[test]
    fn apply_svg_tint_injects_fill_only_when_tinted() {
        let untinted = apply_svg_tint(ICON_WORKING, None);
        assert_eq!(untinted.as_ref(), ICON_WORKING);
        assert!(!untinted.contains("fill=\"#FF3B30\""));

        let yolo = apply_svg_tint(ICON_WORKING, Some("#FF3B30"));
        assert!(yolo.starts_with("<svg fill=\"#FF3B30\" xmlns="));
    }
}
