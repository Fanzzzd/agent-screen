use super::cg;
use crate::model::Rect;
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType, NSColor,
    NSFloatingWindowLevel, NSPanel, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_foundation::{NSNotificationCenter, NSPoint, NSRect, NSSize};

#[derive(Clone, Copy)]
struct Screen {
    bounds: Rect,
    active_user: bool,
    mirrored: bool,
}

fn screens() -> Option<Vec<Screen>> {
    let ids = cg::active_displays();
    let online = cg::online();
    if online.is_empty() || online.len() >= 64 || !ids.iter().all(|id| online.contains(id)) {
        return None;
    }
    online
        .into_iter()
        .filter(|&id| !cg::is_closet(id))
        .map(|id| {
            let bounds = cg::display_bounds(id);
            valid(bounds).then(|| Screen {
                bounds,
                active_user: ids.contains(&id) && !cg::is_agent_screen(id),
                mirrored: cg::mirror_set(id) != cg::MirrorSet::NotMirrored,
            })
        })
        .collect()
}

fn valid(r: Rect) -> bool {
    r.x.is_finite()
        && r.y.is_finite()
        && r.max_x().is_finite()
        && r.max_y().is_finite()
        && r.max_x() > r.x
        && r.max_y() > r.y
}

fn sole_user_screen(frame: Rect, screens: &[Screen]) -> Option<Rect> {
    let mut hits = screens.iter().filter(|s| frame.intersects(&s.bounds));
    let screen = hits.next()?;
    (screen.active_user
        && !screen.mirrored
        && hits.next().is_none()
        && screen.bounds.width > 1.0
        && screen.bounds.height > 1.0)
        .then_some(screen.bounds)
}

fn exposed(frame: Rect, screens: &[Screen]) -> Option<Rect> {
    if frame.width <= 1.0 || frame.height <= 1.0 {
        return None;
    }
    let screen = sole_user_screen(frame, screens)?;
    let x = frame.x.max(screen.x);
    let y = frame.y.max(screen.y);
    let width = frame.max_x().min(screen.max_x()) - x;
    let height = frame.max_y().min(screen.max_y()) - y;
    (width <= 1.0 || height <= 1.0).then(|| Rect::new(x, y, width, height))
}

/// The only visible part of an existing window, in global CG points.
/// Any overlap with a second display disqualifies the entire window.
pub(crate) fn exposed_strip(frame: Rect) -> Option<Rect> {
    let state = cg::display_change_state();
    if !valid(frame) || state.reconfiguring {
        return None;
    }
    let strip = exposed(frame, &screens()?)?;
    (cg::display_change_state() == state).then_some(strip)
}

#[expect(clippy::float_cmp, reason = "only an exact screen edge can be covered")]
fn mask_screen(strip: Rect, screens: &[Screen]) -> Option<Rect> {
    if !valid(strip) {
        return None;
    }
    let s = sole_user_screen(strip, screens)?;
    if strip.x < s.x || strip.y < s.y || strip.max_x() > s.max_x() || strip.max_y() > s.max_y() {
        return None;
    }
    let outside = if strip.width <= 1.0 && strip.x == s.x {
        Rect::new(s.x - 1.0, strip.y, 1.0, strip.height)
    } else if strip.width <= 1.0 && strip.max_x() == s.max_x() {
        Rect::new(s.max_x(), strip.y, 1.0, strip.height)
    } else if strip.height <= 1.0 && strip.y == s.y {
        Rect::new(strip.x, s.y - 1.0, strip.width, 1.0)
    } else if strip.height <= 1.0 && strip.max_y() == s.max_y() {
        Rect::new(strip.x, s.max_y(), strip.width, 1.0)
    } else {
        return None;
    };
    (!screens
        .iter()
        .any(|other| outside.intersects(&other.bounds)))
    .then_some(s)
}

fn cocoa(r: Rect, primary_height: f64) -> NSRect {
    NSRect::new(
        NSPoint::new(r.x, primary_height - r.max_y()),
        NSSize::new(r.width, r.height),
    )
}

fn pixel_aligned(strip: Rect, screen: Rect, scale: f64) -> bool {
    scale.is_finite()
        && scale >= 1.0
        && [
            strip.x - screen.x,
            strip.y - screen.y,
            strip.width,
            strip.height,
        ]
        .into_iter()
        .all(|v| (v * scale).fract() == 0.0)
}

define_class!(
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "AgentScreenEdgeMask"]
    #[ivars = ()]
    struct EdgePanel;

    impl EdgePanel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool { false }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool { false }
    }
);

/// Main-thread guard. Hold it only for the duration of the regather move.
#[must_use]
pub(crate) struct Mask(Retained<EdgePanel>);

impl Drop for Mask {
    fn drop(&mut self) {
        // SAFETY: This guard owns the registered observer until after removal.
        unsafe {
            NSNotificationCenter::defaultCenter().removeObserver_name_object(
                &self.0,
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
            );
        }
        self.0.orderOut(None);
        self.0.close();
    }
}

/// Cover only an exposed edge strip, in global CG points. Main thread only.
pub(crate) fn cover(strip: Rect) -> Option<Mask> {
    let mtm = MainThreadMarker::new()?;
    let state = cg::display_change_state();
    if state.reconfiguring {
        return None;
    }
    let screen = mask_screen(strip, &screens()?)?;
    let primary = cg::display_bounds(cg::main_display());
    if !valid(primary) {
        return None;
    }
    let frame = cocoa(strip, primary.height);
    let this = EdgePanel::alloc(mtm).set_ivars(());
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    // SAFETY: This initialises the fresh main-thread subclass with NSPanel's
    // designated initializer. An initialisation failure returns nil.
    let panel: Option<Retained<EdgePanel>> = unsafe {
        msg_send![super(this), initWithContentRect: frame, styleMask: style,
            backing: NSBackingStoreType::Buffered, defer: false]
    };
    let mask = Mask(panel?);
    let panel = &mask.0;
    // SAFETY: The guard retains the panel through close. AppKit must not release it twice.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setHidesOnDeactivate(false);
    panel.setIgnoresMouseEvents(true);
    panel.setMovable(false);
    panel.setHasShadow(false);
    panel.setOpaque(true);
    panel.setBackgroundColor(Some(&NSColor::blackColor()));
    panel.setLevel(NSFloatingWindowLevel);
    panel.setExcludedFromWindowsMenu(true);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::IgnoresCycle
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    let ns_screen = panel.screen()?;
    if ns_screen.frame() != cocoa(screen, primary.height)
        || !pixel_aligned(strip, screen, ns_screen.backingScaleFactor())
        || panel.frame() != frame
        || cg::display_change_state() != state
    {
        return None;
    }
    // SAFETY: AppKit posts this notification on the main thread. orderOut:
    // accepts an arbitrary sender. The guard unregisters the retained panel.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            panel,
            sel!(orderOut:),
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
        );
    }
    panel.orderFrontRegardless();
    (panel.isVisible() && panel.frame() == frame && cg::display_change_state() == state)
        .then_some(mask)
}

/// Short, passive `debugShow` sample. The caller owns the dismissal timer.
pub(crate) fn preview() -> Option<Mask> {
    let _mtm = MainThreadMarker::new()?;
    if !cfg!(debug_assertions) || agent_screen_mcp::endpoint::instance().as_deref() != Some("e2e") {
        return None;
    }
    let screens = screens()?;
    for screen in &screens {
        let s = screen.bounds;
        for x in [s.x, s.max_x() - 1.0] {
            let strip = Rect::new(x, s.mid().1.floor() - 24.0, 1.0, 48.0);
            if mask_screen(strip, &screens).is_some() {
                return cover(strip);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Screen = Screen {
        bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
        active_user: true,
        mirrored: false,
    };
    const LEFT: Screen = Screen {
        bounds: Rect::new(-1280.0, -300.0, 1280.0, 720.0),
        ..MAIN
    };

    #[test]
    fn clips_all_edges_and_the_corner_without_moving_the_window() {
        for (x, y, strip) in [
            (-99.0, 30.0, Rect::new(0.0, 30.0, 1.0, 60.0)),
            (1439.0, 40.0, Rect::new(1439.0, 40.0, 1.0, 60.0)),
            (220.0, -59.0, Rect::new(220.0, 0.0, 100.0, 1.0)),
            (300.0, 899.0, Rect::new(300.0, 899.0, 100.0, 1.0)),
            (1439.0, 899.0, Rect::new(1439.0, 899.0, 1.0, 1.0)),
        ] {
            assert_eq!(exposed(Rect::new(x, y, 100.0, 60.0), &[MAIN]), Some(strip));
            assert_eq!(mask_screen(strip, &[MAIN]), Some(MAIN.bounds));
        }
    }

    #[test]
    fn checks_the_whole_window_even_across_a_gap_and_rechecks_the_seam() {
        let frame = Rect::new(-99.0, 20.0, 100.0, 50.0);
        let strip = exposed(frame, &[MAIN]).expect("outer edge");
        for neighbor in [
            LEFT,
            Screen {
                active_user: false,
                ..LEFT
            },
        ] {
            assert_eq!(exposed(frame, &[MAIN, neighbor]), None);
            assert_eq!(mask_screen(strip, &[MAIN, neighbor]), None);
            let across_gap = Screen {
                bounds: neighbor.bounds.offset(-10.0, 0.0),
                ..neighbor
            };
            assert_eq!(exposed(frame, &[across_gap, MAIN]), None);
        }
        assert_eq!(
            exposed(frame.offset(0.0, 400.0), &[MAIN, LEFT]),
            Some(strip.offset(0.0, 400.0))
        );
    }

    #[test]
    fn rejects_mirrors_virtual_targets_and_ambiguous_ownership() {
        let frame = Rect::new(1439.0, 20.0, 300.0, 200.0);
        let strip = exposed(frame, &[MAIN]).expect("outer edge");
        for screens in [
            vec![],
            vec![MAIN, MAIN],
            vec![Screen {
                mirrored: true,
                ..MAIN
            }],
            vec![Screen {
                active_user: false,
                ..MAIN
            }],
        ] {
            assert_eq!(exposed(frame, &screens), None);
            assert_eq!(mask_screen(strip, &screens), None);
        }
    }

    #[test]
    fn invalid_frames_fail_before_reading_displays() {
        for frame in [
            Rect::new(f64::NAN, 10.0, 300.0, 200.0),
            Rect::new(10.0, f64::NEG_INFINITY, 300.0, 200.0),
            Rect::new(1439.0, 10.0, f64::INFINITY, 200.0),
            Rect::new(1439.0, 10.0, 300.0, 0.0),
            Rect::new(1439.0, 10.0, 300.0, -1.0),
        ] {
            assert_eq!(exposed_strip(frame), None);
        }
    }

    #[test]
    fn rejects_invalid_interior_or_oversized_coverage() {
        for r in [
            MAIN.bounds,
            Rect::new(0.0, 10.0, 1.01, 200.0),
            Rect::new(10.0, 10.0, 1.0, 100.0),
            Rect::new(0.0, 10.0, 0.0, 5.0),
            Rect::new(0.0, 10.0, -0.5, 5.0),
            Rect::new(0.0, f64::NAN, 1.0, 20.0),
            Rect::new(0.0, 0.0, 1.0, f64::INFINITY),
            Rect::new(-100.0, 20.0, 100.0, 30.0),
            Rect::new(-98.5, 20.0, 100.0, 30.0),
        ] {
            assert_eq!(exposed(r, &[MAIN]), None);
            assert_eq!(mask_screen(r, &[MAIN]), None);
        }
        assert_eq!(mask_screen(Rect::new(0.0, -1.0, 1.0, 20.0), &[MAIN]), None);
    }

    #[test]
    fn retina_uses_global_points_and_refuses_rounding_to_more_pixels() {
        let frame = Rect::new(-1379.5, -280.0, 100.0, 60.0);
        let strip = exposed(frame, &[MAIN, LEFT]).expect("half-point on left");
        assert_eq!(mask_screen(strip, &[MAIN, LEFT]), Some(LEFT.bounds));
        assert_eq!(
            cocoa(strip, MAIN.bounds.height),
            NSRect::new(NSPoint::new(-1280.0, 1120.0), NSSize::new(0.5, 60.0))
        );
        assert!(pixel_aligned(strip, LEFT.bounds, 2.0));
        assert!(!pixel_aligned(strip, LEFT.bounds, 1.0));
        assert!(!pixel_aligned(strip, LEFT.bounds, f64::NAN));
        assert!(!pixel_aligned(strip.offset(0.0, 0.25), LEFT.bounds, 2.0));
    }

    #[test]
    fn mask_entry_points_refuse_background_threads_before_contacting_appkit() {
        std::thread::spawn(|| {
            assert!(cover(Rect::new(0.0, 5.0, 1.0, 48.0)).is_none());
            assert!(preview().is_none());
        })
        .join()
        .expect("main thread gate");
    }
}
