use super::BORDER_LEVEL;
use super::monitors::screen_number;
use agent_screen_model::glow;
use agent_screen_model::glow::Glow;
use agent_screen_model::glow::place::{Cover, Place};
use agent_screen_model::model::Rect;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSColor, NSWindow, NSWindowCollectionBehavior};
use objc2_foundation::{NSPoint, NSRect, NSString};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

// MARK: Red Glow

/// One user screen's glow window and the layers its state animates.
struct GlowScreen {
    display: u32,
    frame: NSRect,
    shape: agent_screen_model::screen_edge::Screen,
    window: Retained<NSWindow>,
    /// Holds the layers, hidden until the glow first shows.
    root: Retained<objc2_quartz_core::CALayer>,
    /// Carries the state and the breathing of the bands.
    pulse: Retained<objc2_quartz_core::CALayer>,
    /// The bands, rasterized once.
    bloom: Retained<objc2_quartz_core::CALayer>,
    /// The rim and the hairline.
    rims: Retained<objc2_quartz_core::CALayer>,
    outline: objc2_core_foundation::CFRetained<objc2_core_graphics::CGMutablePath>,
}

#[derive(Default)]
struct GlowWindows {
    screens: Vec<GlowScreen>,
    shown: Option<Glow>,
    /// Where it first showed since it was last off.
    began: Place,
    /// The screens changed since the windows were built.
    stale: bool,
}

thread_local! {
    static GLOW: RefCell<GlowWindows> = RefCell::new(GlowWindows::default());
}

/// Breathing, on `pulse`; and the fades, on `pulse` and `rims`.
const BREATH: &str = "breath";
const APPEAR: &str = "appear";
const CHANGE: &str = "change";

/// The screens changed while the glow shows: the next `show_glow` builds
/// its windows anew. Off, the next one compares the screens anyway.
pub(super) fn forget_glow_screens() {
    GLOW.with(|g| {
        let mut g = g.borrow_mut();
        if g.shown.is_some() {
            g.stale = true;
        }
    });
}

/// Where the glow may show now, and the screens it shows on there, by
/// display id and frame.
fn glow_screens() -> (Place, Vec<(u32, NSRect)>) {
    use crate::mac::{cg, glow_place};
    let Some(mtm) = MainThreadMarker::new().filter(|_| !debug_has_no_user_screen()) else {
        return (Place::Nowhere, Vec::new());
    };
    let mut screens: Vec<(u32, NSRect)> = objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| Some((screen_number(&screen)?, screen.frame())))
        .filter(|&(id, _)| !cg::is_closet(id))
        .collect();
    let simulated = glow_place::debug_lid_is_closed();
    let users = screens
        .iter()
        .map(|&(id, _)| id)
        .filter(|&id| !simulated && !cg::is_agent_screen(id))
        .collect();
    let place = Place::find(users, glow_place::agents_alone);
    let on = place.displays();
    let beside = simulated && place != Place::Nowhere;
    screens.retain(|(id, _)| on.contains(id) || beside && !cg::is_agent_screen(*id));
    (place, screens)
}

static DEBUG_NO_USER_SCREEN: AtomicBool = AtomicBool::new(false);

/// `debugAutonomy noUserScreen`, e2e instance only: read as with no screen
/// that can show the glow, as while the user's displays sleep.
pub(crate) fn debug_no_user_screen(on: bool) {
    DEBUG_NO_USER_SCREEN.store(on, Ordering::Relaxed);
}

pub(crate) fn debug_has_no_user_screen() -> bool {
    DEBUG_NO_USER_SCREEN.load(Ordering::Relaxed)
}

static DEBUG_LID_CLOSES: AtomicBool = AtomicBool::new(false);

/// `debugAutonomy lidCloses`, e2e instance only: the next
/// `can_glow` finds a screen, and from then on none can show the glow.
pub(crate) fn debug_lid_closes() {
    DEBUG_LID_CLOSES.store(true, Ordering::Relaxed);
}

/// Whether a screen is on that can show the Red Glow: one of the user's,
/// or with none connected, the Agent Displays. Main thread only; false
/// elsewhere.
pub(crate) fn can_glow() -> bool {
    if DEBUG_LID_CLOSES.swap(false, Ordering::Relaxed) {
        debug_no_user_screen(true);
        return true;
    }
    crate::mac::glow_place::watched() && glow_screens().0 != Place::Nowhere
}

/// Whether the glow, shown now, would cover every screen macOS draws on
/// there, by CoreGraphics' list too. Main thread only; false elsewhere.
pub(crate) fn glow_would_cover() -> bool {
    let (place, screens) = glow_screens();
    let frames = global_frames(screens.iter().map(|&(_, frame)| frame));
    crate::mac::glow_place::covered_change(&place, &frames).is_some()
}

/// Whether a screen of the user's own is on that can show the Red Glow, as
/// a front hold needs. Main thread only; false elsewhere.
pub(crate) fn user_screen_can_glow() -> bool {
    matches!(glow_screens().0, Place::Users(_))
}

/// The name macOS shows for each active screen, by display id. Main
/// thread only; empty elsewhere.
pub(crate) fn screen_names() -> HashMap<u32, String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return HashMap::default();
    };
    objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| Some((screen_number(&screen)?, screen.localizedName().to_string())))
        .collect()
}

#[expect(
    clippy::float_cmp,
    reason = "a frame is unchanged only when AppKit hands back the exact values it was given"
)]
fn same_frame(a: NSRect, b: NSRect) -> bool {
    a.origin.x == b.origin.x
        && a.origin.y == b.origin.y
        && a.size.width == b.size.width
        && a.size.height == b.size.height
}

/// Result of syncing the Red Glow windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlowShown {
    pub cover: Cover,
    /// Whether the glow windows were rebuilt or any window newly appeared.
    pub fresh: bool,
}

impl GlowShown {
    const OFF: Self = Self {
        cover: Cover::Missing,
        fresh: false,
    };

    pub(crate) fn covered(self) -> bool {
        matches!(self.cover, Cover::Users | Cover::Agents)
    }
}

/// Show the Red Glow in `state` on every user screen at once, or none for
/// Off, at once. With no screen of the user's connected, it shows on every
/// Agent Display instead (`glow::place`); never on the closet. Clicks pass
/// through. The windows are kept and reused, and built anew when the
/// screens change. Reports which screens it covers, and whether any glow
/// window was rebuilt or newly appeared.
pub(crate) fn show_glow(state: Glow) -> GlowShown {
    use crate::mac::glow_place;
    let Some(mtm) = MainThreadMarker::new() else {
        return GlowShown::OFF;
    };
    GLOW.with(|g| {
        let mut g = g.borrow_mut();
        let Some(look) = glow::look(state) else {
            glow_place::replace(None, None, || {
                for screen in &g.screens {
                    screen.window.orderOut(None);
                    screen.root.removeAllAnimations();
                    screen.pulse.removeAllAnimations();
                    screen.rims.removeAllAnimations();
                }
            });
            g.shown = None;
            g.began = Place::Nowhere;
            return GlowShown::OFF;
        };
        let (place, now) = glow_screens();
        glow_place::leave_for(&place);
        let built = g.screens.len() == now.len()
            && g.screens
                .iter()
                .zip(&now)
                .all(|(s, &(id, frame))| s.display == id && same_frame(s.frame, frame));
        let mut fresh = g.stale || !built;
        let mut replaced = Vec::new();
        if fresh {
            replaced = std::mem::take(&mut g.screens);
            g.screens = screen_shapes()
                .into_iter()
                .filter(|(id, _, _)| now.iter().any(|(on, _)| on == id))
                .filter_map(|(id, frame, shape)| build_glow(mtm, id, frame, shape))
                .collect();
            g.stale = false;
            g.shown = None;
            tracing::info!("red glow: built for {} screen(s)", g.screens.len());
        }
        let calm =
            objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        let changed = g.shown != Some(state);
        for screen in &g.screens {
            let appearing = !screen.window.isVisible();
            if appearing {
                fresh = true;
            }
            if appearing || changed {
                set_look(screen, state, look, appearing, calm);
            }
            if appearing {
                // The look is committed and flushed first, so the window's
                // first frame already shows the rims. Input waits for the
                // window, never for the fade.
                objc2_quartz_core::CATransaction::flush();
                screen.window.orderFrontRegardless();
            }
        }
        g.shown = Some(state);
        let mut expected = place.displays();
        expected.extend(now.iter().map(|(id, _)| *id));
        let shown: Vec<(u32, bool)> = g
            .screens
            .iter()
            .map(|s| (s.display, s.window.isVisible()))
            .collect();
        if g.began == Place::Nowhere {
            g.began = place.clone();
        }
        let windows = g.screens.iter().filter(|s| s.window.isVisible());
        let frames = global_frames(windows.map(|s| s.window.frame()));
        let everywhere = glow::covers_all(&expected, &shown);
        let covered = glow_place::covered_change(&place, &frames).filter(|_| everywhere);
        let cover = place.cover(&g.began, covered.is_some());
        let shown = GlowShown { cover, fresh };
        glow_place::replace(shown.covered().then_some(place), covered, || {
            for screen in replaced {
                screen.window.orderOut(None);
            }
        });
        shown
    })
}

/// `frames`, AppKit's, in CoreGraphics' global coordinates. None off the
/// main thread.
fn global_frames(frames: impl Iterator<Item = NSRect>) -> Vec<Rect> {
    let main =
        MainThreadMarker::new().and_then(|mtm| objc2_app_kit::NSScreen::screens(mtm).firstObject());
    let height = main.map_or(0.0, |screen| screen.frame().size.height);
    frames
        .map(|f| {
            let top = height - f.origin.y - f.size.height;
            Rect::new(f.origin.x, top, f.size.width, f.size.height)
        })
        .collect()
}

fn number(value: f64) -> Retained<AnyObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(
        objc2_foundation::NSNumber::new_f64(value),
    )))
}

/// A fade of `layer`'s opacity from what shows now to `to`, `seconds`
/// long. The model value is set already.
fn fade(layer: &objc2_quartz_core::CALayer, from: f64, to: f64, seconds: f64, key: &str) {
    use objc2_quartz_core::{CABasicAnimation, CAMediaTiming};
    let animation = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    // SAFETY: `number(..)` is an `NSNumber`, which `CABasicAnimation` takes as an opacity value, and the setters retain it.
    unsafe {
        animation.setFromValue(Some(&number(from)));
        animation.setToValue(Some(&number(to)));
    }
    animation.setDuration(seconds);
    layer.addAnimation_forKey(&animation, Some(&NSString::from_str(key)));
}

/// What `layer` shows now, mid-animation too.
fn shown_opacity(layer: &objc2_quartz_core::CALayer) -> f64 {
    // SAFETY: `presentationLayer` takes no arguments, only reads the layer's rendered copy, and returns nil when there is none.
    let now = unsafe { layer.presentationLayer() };
    f64::from(now.as_deref().unwrap_or(layer).opacity())
}

fn set_look(screen: &GlowScreen, state: Glow, look: glow::Look, appearing: bool, calm: bool) {
    use objc2_quartz_core::CATransaction;
    let (pulse_was, rims_was) = (shown_opacity(&screen.pulse), shown_opacity(&screen.rims));
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    for layer in [&screen.root, &screen.pulse, &screen.rims] {
        layer.removeAllAnimations();
    }
    screen.root.setOpacity(1.0);
    screen.pulse.setOpacity(crate::num::to_f32(look.pulse));
    screen.rims.setOpacity(crate::num::to_f32(look.rims));
    let delay = if appearing {
        // The rims are at full strength with the window, before any input
        // goes out; only the bloom fades in.
        fade(&screen.pulse, 0.0, look.pulse, glow::APPEAR_S, APPEAR);
        glow::APPEAR_S
    } else {
        fade(&screen.pulse, pulse_was, look.pulse, glow::CHANGE_S, CHANGE);
        fade(&screen.rims, rims_was, look.rims, glow::CHANGE_S, CHANGE);
        glow::CHANGE_S
    };
    if state == Glow::Live && !calm {
        breathe(&screen.pulse, delay);
    }
    CATransaction::commit();
}

/// Live's breathing on `pulse`, from the top of its breath, starting
/// `delay` seconds from now.
fn breathe(pulse: &objc2_quartz_core::CALayer, delay: f64) {
    use objc2_quartz_core::{
        CABasicAnimation, CAMediaTiming, CAMediaTimingFunction, kCAMediaTimingFunctionEaseInEaseOut,
    };
    let breath = CABasicAnimation::animationWithKeyPath(Some(&NSString::from_str("opacity")));
    // SAFETY: `number(..)` is an `NSNumber`, which `CABasicAnimation` takes as an opacity value, and the setters retain it.
    unsafe {
        breath.setFromValue(Some(&number(glow::LIVE.pulse)));
        breath.setToValue(Some(&number(glow::BREATH_LOW)));
    }
    breath.setDuration(glow::BREATH_S / 2.0);
    breath.setAutoreverses(true);
    breath.setRepeatCount(f32::INFINITY);
    // SAFETY: `kCAMediaTimingFunctionEaseInEaseOut` is an immutable constant Core Animation initialises at load.
    breath.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
        kCAMediaTimingFunctionEaseInEaseOut
    })));
    if delay > 0.0 {
        breath.setBeginTime(objc2_quartz_core::CACurrentMediaTime() + delay);
    }
    pulse.addAnimation_forKey(&breath, Some(&NSString::from_str(BREATH)));
}

/// The Red Glow's window for screen `id`, ordered out, its layers at
/// opacity 0 until `set_look`.
fn build_glow(
    mtm: MainThreadMarker,
    id: u32,
    frame: NSRect,
    shape: agent_screen_model::screen_edge::Screen,
) -> Option<GlowScreen> {
    use objc2_app_kit::{NSBackingStoreType, NSView, NSWindowStyleMask};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{CGLineCap, CGLineJoin, CGPath};
    use objc2_quartz_core::{CALayer, CAShapeLayer, CATransaction};
    // SAFETY: `mtm` proves the main thread, `alloc` gives a fresh uninitialised `NSWindow` that
    // `init` consumes, and the style mask and backing store are valid values.
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            frame,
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
    window.setLevel(BORDER_LEVEL);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    let view = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), frame.size),
    );
    view.setWantsLayer(true);
    let host = view.layer()?;
    let bounds = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(frame.size.width, frame.size.height),
    );
    let (r, g, b) = glow::RED_P3;
    let red = NSColor::colorWithDisplayP3Red_green_blue_alpha(r, g, b, 1.0).CGColor();
    let outline = edge_path(shape);
    // The glass: a fresh layer for each mask, with no superlayer, as a
    // mask must be.
    let glass = || {
        let glass = CAShapeLayer::new();
        glass.setFrame(bounds);
        glass.setPath(Some(&outline));
        glass
    };
    let layer = || {
        let layer = CALayer::new();
        layer.setFrame(bounds);
        layer
    };
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    let (root, pulse, bloom, rims) = (layer(), layer(), layer(), layer());
    // The bands: each casts the shadow of the outline stroked at its
    // width, centred on the glass's edge; the glass keeps the inner half,
    // which has no hard inner edge, as a blurred visible stroke would.
    let u = glow::scale(frame.size.width, frame.size.height);
    for band in glow::BANDS.iter().rev() {
        let (width, radius) = band.at(u);
        // SAFETY: `outline` is a live path, the null transform is the identity, and the width and limits are plain numbers.
        let path = unsafe {
            CGPath::new_copy_by_stroking_path(
                Some(&outline),
                std::ptr::null(),
                width,
                CGLineCap::Round,
                CGLineJoin::Round,
                10.0,
            )
        }?;
        let cast = layer();
        cast.setShadowPath(Some(&path));
        cast.setShadowColor(Some(&red));
        cast.setShadowRadius(radius);
        cast.setShadowOpacity(crate::num::to_f32(band.opacity));
        cast.setShadowOffset(CGSize::new(0.0, 0.0));
        bloom.addSublayer(&cast);
    }
    // SAFETY: `glass()` returns a live layer, which the masked layer retains, and the masked layer is live.
    unsafe { bloom.setMask(Some(&glass())) };
    // The bands hold only low frequencies: drawn once, at a pixel a point,
    // so the breathing animates one opacity and never draws them again.
    bloom.setShouldRasterize(true);
    bloom.setRasterizationScale(1.0);
    pulse.addSublayer(&bloom);
    // The rim and the hairline: the outline stroked twice as wide as what
    // shows and clipped to the glass, so the width holds along every curve
    // and around the notch. The rim lies over the hairline's outer part.
    let stroke = |color: &objc2_core_graphics::CGColor, width: f64| {
        let line = CAShapeLayer::new();
        line.setFrame(bounds);
        line.setPath(Some(&outline));
        line.setFillColor(None);
        line.setStrokeColor(Some(color));
        line.setLineWidth(width);
        line
    };
    let white = NSColor::colorWithWhite_alpha(1.0, glow::HAIRLINE_ALPHA).CGColor();
    rims.addSublayer(&stroke(&white, glow::hairline_stroke()));
    rims.addSublayer(&stroke(&red, glow::rim_stroke()));
    // SAFETY: `glass()` returns a live layer, which the masked layer retains, and the masked layer is live.
    unsafe { rims.setMask(Some(&glass())) };
    root.addSublayer(&pulse);
    root.addSublayer(&rims);
    root.setOpacity(0.0);
    host.addSublayer(&root);
    CATransaction::commit();
    window.setContentView(Some(&view));
    Some(GlowScreen {
        display: id,
        frame,
        shape,
        window,
        root,
        pulse,
        bloom,
        rims,
        outline,
    })
}

/// What `debugGlow` reads of one glow window.
pub(crate) struct GlowProbe {
    pub display: u32,
    pub window: u32,
    pub frame: Rect,
    pub visible: bool,
    pub ignores_mouse: bool,
    pub level: isize,
    pub scale: f64,
    pub backing: f64,
    pub rasterized: bool,
    pub animations: Vec<String>,
    /// Where to read each sample, in the window's points from its top-left
    /// corner: (place, d, point). `d` is the contract row's, at scale 1.
    pub samples: Vec<(&'static str, f64, (f64, f64))>,
}

/// A line `debugGlow` reads along: its place, where it starts outside the
/// glass, and its direction.
type Ray = (&'static str, (f64, f64), (f64, f64));

/// The glow windows as they are, with where `debugGlow` reads the
/// contract (`glow::CONTRACT`): on the perpendicular at the middle of each
/// edge, under the notch, on the 45° line into each top corner, and the
/// centre. Each ray starts outside the glass and the reading starts where
/// it enters it.
pub(crate) fn glow_probe() -> Vec<GlowProbe> {
    GLOW.with(|g| {
        let g = g.borrow();
        g.screens
            .iter()
            .map(|s| {
                let (w, h) = (s.frame.size.width, s.frame.size.height);
                let diagonal = std::f64::consts::FRAC_1_SQRT_2;
                let top_x = s.shape.notch.map_or(w / 2.0, |n| n.left / 2.0);
                let mut rays: Vec<Ray> = vec![
                    ("left", (0.0, h / 2.0), (1.0, 0.0)),
                    ("right", (w, h / 2.0), (-1.0, 0.0)),
                    ("top", (top_x, 0.0), (0.0, 1.0)),
                    ("bottom", (w / 2.0, h), (0.0, -1.0)),
                    ("corner", (0.0, 0.0), (diagonal, diagonal)),
                    ("cornerRight", (w, 0.0), (-diagonal, diagonal)),
                ];
                if s.shape.notch.is_some() {
                    rays.push(("notch", (w / 2.0, 0.0), (0.0, 1.0)));
                }
                // SAFETY: `s.outline` is a live path, the null transform is the identity, and the point is plain numbers.
                let inside = |(x, y): (f64, f64)| unsafe {
                    objc2_core_graphics::CGPath::contains_point(
                        Some(&s.outline),
                        std::ptr::null(),
                        objc2_core_foundation::CGPoint::new(x, h - y),
                        false,
                    )
                };
                let mut samples = Vec::new();
                for (place, from, (dx, dy)) in rays {
                    let at = |t: f64| (from.0 + dx * t, from.1 + dy * t);
                    let Some(edge) = (0..2000)
                        .map(|i| f64::from(i) * 0.25)
                        .find(|&t| inside(at(t)))
                    else {
                        continue;
                    };
                    for (d, _, _) in glow::CONTRACT {
                        samples.push((place, d, at(edge + glow::distance(d, w, h))));
                    }
                }
                samples.push(("centre", 0.0, (w / 2.0, h / 2.0)));
                // Running ones: Core Animation takes a finished fade off
                // only at a later commit.
                let animations = s
                    .pulse
                    .animationKeys()
                    .map(|keys| {
                        keys.iter()
                            .filter(|key| running(&s.pulse, key))
                            .map(|k| k.to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                GlowProbe {
                    display: s.display,
                    window: super::window_number(&s.window),
                    frame: Rect::new(s.frame.origin.x, s.frame.origin.y, w, h),
                    visible: s.window.isVisible(),
                    ignores_mouse: s.window.ignoresMouseEvents(),
                    level: s.window.level(),
                    scale: glow::scale(w, h),
                    backing: s.window.backingScaleFactor(),
                    rasterized: s.bloom.shouldRasterize(),
                    animations,
                    samples,
                }
            })
            .collect()
    })
}

/// Whether `layer`'s animation `key` still runs.
fn running(layer: &objc2_quartz_core::CALayer, key: &NSString) -> bool {
    use objc2_quartz_core::CAMediaTiming;
    // SAFETY: `layer` and `key` are live; the call only reads the layer's animations.
    let Some(animation) = (unsafe { layer.animationForKey(key) }) else {
        return false;
    };
    if animation.repeatCount().is_infinite() {
        return true;
    }
    let turns = if animation.autoreverses() { 2.0 } else { 1.0 };
    let now = layer.convertTime_fromLayer(objc2_quartz_core::CACurrentMediaTime(), None);
    animation.beginTime() + animation.duration() * turns > now
}

/// Hold Live's breath at its top while `debugGlow` reads the windows, or
/// let it breathe again.
pub(crate) fn glow_hold_breath(hold: bool) {
    use objc2_quartz_core::CATransaction;
    GLOW.with(|g| {
        let g = g.borrow();
        if g.shown != Some(Glow::Live) {
            return;
        }
        let calm =
            objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion();
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        for s in &g.screens {
            if hold {
                s.pulse.removeAnimationForKey(&NSString::from_str(BREATH));
            } else if !calm {
                breathe(&s.pulse, 0.0);
            }
        }
        CATransaction::commit();
    });
}

/// Each screen with its frame and shape: its camera notch where `NSScreen`
/// reports one, and a built-in panel's measured rounding.
fn screen_shapes() -> Vec<(u32, NSRect, agent_screen_model::screen_edge::Screen)> {
    use agent_screen_model::screen_edge::{Bezel, Notch, Screen};
    let Some(mtm) = MainThreadMarker::new() else {
        return Vec::new();
    };
    objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| {
            let id = screen_number(&screen)?;
            if crate::mac::cg::is_closet(id) {
                return None;
            }
            let frame = screen.frame();
            let builtin = objc2_core_graphics::CGDisplayIsBuiltin(id);
            // The areas either side of the notch, on a screen that has one.
            let (left, right) = (
                screen.auxiliaryTopLeftArea(),
                screen.auxiliaryTopRightArea(),
            );
            let depth = screen.safeAreaInsets().top;
            let notch = (builtin && depth > 0.0 && left.size.width > 0.0 && right.size.width > 0.0)
                .then(|| {
                    Notch::from_areas(
                        frame.size.width,
                        left.origin.x + left.size.width - frame.origin.x,
                        right.origin.x - frame.origin.x,
                        depth,
                    )
                });
            let panel = builtin
                .then(|| crate::mac::display::native_pixels(id))
                .flatten();
            let bezel = panel.map_or(Bezel::SQUARE, |p| Bezel::of_builtin(p, notch.is_some()));
            let shape = Screen {
                width: frame.size.width,
                height: frame.size.height,
                scale: panel.map_or_else(
                    || screen.backingScaleFactor(),
                    |(w, _)| f64::from(w) / frame.size.width,
                ),
                bezel,
                notch,
            };
            if builtin {
                tracing::info!(
                    "red glow: display {id}, panel {panel:?}, {}x{} pt, {bezel:?}, {notch:?}",
                    frame.size.width,
                    frame.size.height
                );
            }
            Some((id, frame, shape))
        })
        .collect()
}

/// The screen's glass outline in the view's coordinates, y up.
fn edge_path(
    shape: agent_screen_model::screen_edge::Screen,
) -> objc2_core_foundation::CFRetained<objc2_core_graphics::CGMutablePath> {
    use agent_screen_model::screen_edge::{Segment, outline};
    use objc2_core_graphics::CGMutablePath;
    let path = CGMutablePath::new();
    let up = |(x, y): (f64, f64)| (x, shape.height - y);
    let outline = outline(shape);
    let none = std::ptr::null();
    let start = up(outline.start);
    // SAFETY: `path` is a live mutable path, `none` is the documented null transform, and the coordinates are plain finite numbers.
    unsafe { CGMutablePath::move_to_point(Some(&path), none, start.0, start.1) };
    for segment in outline.segments {
        match segment {
            Segment::Line(to) => {
                let to = up(to);
                // SAFETY: as for `move_to_point` above.
                unsafe { CGMutablePath::add_line_to_point(Some(&path), none, to.0, to.1) };
            }
            Segment::Curve(first, second, to) => {
                let (first, second, to) = (up(first), up(second), up(to));
                // SAFETY: as for `move_to_point` above.
                unsafe {
                    CGMutablePath::add_curve_to_point(
                        Some(&path),
                        none,
                        first.0,
                        first.1,
                        second.0,
                        second.1,
                        to.0,
                        to.1,
                    );
                };
            }
        }
    }
    CGMutablePath::close_subpath(Some(&path));
    path
}
