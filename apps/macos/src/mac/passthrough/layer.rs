//! The cursor layer: a click-through panel above the Red Glow that draws
//! the system cursor's own image with its hot spot at `drawn`, on a device
//! pixel. The stream still captures without the cursor (ADR 0029).

use agent_screen_model::passthrough::Point;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSCursor, NSImageView, NSPanel, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::time::{Duration, Instant};

/// Above the Red Glow and the Input Bar, so `cg::viewer_window` never takes it
/// for a window over the picture.
const LEVEL: isize = crate::mac::native::BORDER_LEVEL + 10;

/// How often the image is read again when SkyLight has no cursor seed.
const REREAD_EVERY: Duration = Duration::from_millis(100);

struct Slot {
    at: Option<Point>,
    tapped: Option<Instant>,
    pending: bool,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot {
    at: None,
    tapped: None,
    pending: false,
});

struct Layer {
    panel: Retained<NSPanel>,
    view: Retained<NSImageView>,
    seed: Option<i32>,
    read_at: Option<Instant>,
    hot: NSPoint,
    size: NSSize,
}

thread_local! {
    static LAYER: RefCell<Option<Layer>> = const { RefCell::new(None) };
}

/// What the layer last drew: the hot spot in global top-left points, the
/// hot spot in the image, the image's size, the backing scale.
#[derive(Clone, Copy, Default)]
pub(super) struct Drawn {
    pub(super) at: Option<Point>,
    pub(super) hot: (f64, f64),
    pub(super) size: (f64, f64),
    pub(super) scale: f64,
}

pub(super) static DRAWN: Mutex<Drawn> = Mutex::new(Drawn {
    at: None,
    hot: (0.0, 0.0),
    size: (0.0, 0.0),
    scale: 0.0,
});

/// Draw at `at` (None: stop drawing) from any thread. Moves coalesce: the
/// main thread draws the latest.
pub(super) fn schedule(at: Option<Point>, tapped: Instant) {
    let mut slot = SLOT.lock();
    slot.at = at;
    slot.tapped = Some(tapped);
    if slot.pending {
        return;
    }
    slot.pending = true;
    crate::mac::native::main_async(run);
}

fn run() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let (at, tapped) = {
        let mut slot = SLOT.lock();
        slot.pending = false;
        (slot.at, slot.tapped.take())
    };
    draw(at, mtm);
    if let (Some(_), Some(tapped)) = (at, tapped) {
        let ms = tapped.elapsed().as_secs_f64() * 1000.0;
        let mut s = super::shared();
        let latency = &mut s.stats.latency_ms;
        latency.push(ms);
        if latency.len() > 4096 {
            latency.remove(0);
        }
        if s.stats.awaiting_enter_layer {
            s.stats.awaiting_enter_layer = false;
            s.stats.enter_layer = DRAWN.lock().at;
        }
    }
}

/// Draw the system cursor's image with its hot spot at `at`, or hide.
pub(super) fn draw(at: Option<Point>, mtm: MainThreadMarker) {
    LAYER.with(|l| {
        let mut l = l.borrow_mut();
        let Some(at) = at else {
            if let Some(layer) = l.as_ref() {
                layer.panel.orderOut(None);
            }
            DRAWN.lock().at = None;
            return;
        };
        let layer = l.get_or_insert_with(|| build(mtm));
        refresh_image(layer);
        let scale = layer.panel.backingScaleFactor().max(1.0);
        // The hot spot on a device pixel.
        let snap = |v: f64| (v * scale).round() / scale;
        let left = snap(at.x - layer.hot.x);
        let top = snap(at.y - layer.hot.y);
        let cocoa_y = crate::mac::native::primary_height() - top - layer.size.height;
        layer
            .panel
            .setFrame_display(NSRect::new(NSPoint::new(left, cocoa_y), layer.size), false);
        if !layer.panel.isVisible() {
            layer.panel.orderFrontRegardless();
        }
        *DRAWN.lock() = Drawn {
            at: Some(Point::new(left + layer.hot.x, top + layer.hot.y)),
            hot: (layer.hot.x, layer.hot.y),
            size: (layer.size.width, layer.size.height),
            scale,
        };
    });
}

fn build(mtm: MainThreadMarker) -> Layer {
    let size = NSSize::new(32.0, 32.0);
    let frame = NSRect::new(NSPoint::ZERO, size);
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(LEVEL);
    panel.setHidesOnDeactivate(false);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    // SAFETY: the panel is retained by `Layer` for the app's life; it must not release itself on close.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    let view = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
    panel.setContentView(Some(&view));
    Layer {
        panel,
        view,
        seed: None,
        read_at: None,
        hot: NSPoint::ZERO,
        size,
    }
}

/// The cursor's seed, which WindowServer changes with the cursor's image.
/// None when SkyLight has no such call: the image is read again every
/// `REREAD_EVERY` instead.
fn seed() -> Option<i32> {
    type Seed = unsafe extern "C" fn() -> i32;
    static CALL: std::sync::OnceLock<Option<Seed>> = std::sync::OnceLock::new();
    let call = CALL.get_or_init(|| {
        let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
        // SAFETY: `path` is a NUL-terminated C string literal.
        let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
        if lib.is_null() {
            return None;
        }
        // SAFETY: `lib` is the live handle `dlopen` returned and is never closed; the name is NUL-terminated.
        let f = unsafe { libc::dlsym(lib, c"SLSCurrentCursorSeed".as_ptr()) };
        // SAFETY: a non-null `SLSCurrentCursorSeed` is SkyLight's `int (void)` function.
        (!f.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, Seed>(f) })
    });
    // SAFETY: the call was looked up from SkyLight with this signature and takes no arguments.
    call.map(|f| unsafe { f() })
}

fn refresh_image(layer: &mut Layer) {
    let seed = seed();
    let stale = match seed {
        Some(seed) => layer.seed != Some(seed),
        None => layer.read_at.is_none_or(|t| t.elapsed() > REREAD_EVERY),
    };
    if !stale {
        return;
    }
    if layer.seed.is_some() {
        super::shared().stats.seed_changes += 1;
    }
    layer.seed = seed;
    layer.read_at = Some(Instant::now());
    // The system-wide cursor, which the app under the hidden pointer sets;
    // `currentCursor` is only this app's.
    #[expect(
        deprecated,
        reason = "the only call that reads the cursor another app set"
    )]
    let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
    let image = cursor.image();
    let size = image.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return;
    }
    layer.view.setFrame(NSRect::new(NSPoint::ZERO, size));
    layer.view.setImage(Some(&image));
    layer.hot = cursor.hotSpot();
    layer.size = size;
}
