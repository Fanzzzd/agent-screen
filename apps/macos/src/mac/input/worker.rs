use super::ViewerDragGuard;
use super::routing::{Hit, hits, topmost_hit_in};
use super::stamping::{deliver, stamp_routing};
use super::{Button, Refused, SSEventSetIntegerField};
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::Event as ClickEvent;
use crate::mac::windows::Grab;
use crate::model::WindowTarget;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
};
use std::time::{Duration, Instant};

pub(super) struct Gesture {
    pub(super) target: WindowTarget,
    pub(super) group: i64,
    /// Pressed by an agent's `left_mouse_down`, which holds it across calls.
    pub(super) agent: bool,
    /// Where the pointer last was in this gesture.
    pub(super) at: (f64, f64),
    /// Whether the button moved since the press.
    pub(super) moved: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is set by its own gesture step and read by the next"
)]
pub(super) struct Worker {
    pub(super) source: Option<CFRetained<CGEventSource>>,
    pub(super) focused: Option<WindowTarget>,
    /// `ACTIVATIONS` when `focused` was focused.
    pub(super) focused_at: u64,
    /// The window that last had a click, and `ACTIVATIONS` then.
    pub(super) woken: Option<(u32, u64)>,
    /// The user's window in a shared app whose key focus the agent's keys
    /// took, with its failed hand-backs; handed back when they are done.
    pub(super) restore: Vec<(WindowTarget, u8)>,
    /// When a failed hand-back runs again.
    pub(super) retry_at: Option<Instant>,
    /// The display's windows when keys last went out, to tell one a
    /// shortcut opened since.
    pub(super) known: Vec<u32>,
    /// File panels clicked since they opened: those take keys.
    pub(super) pressed_panels: Vec<u32>,
    /// Set when keys were refused, as their app's focused window was off
    /// the Agent Displays.
    pub(super) refused: Option<Refused>,

    pub(super) gesture: Option<Gesture>,
    /// The window the user holds by its title bar in the Viewer, and
    /// whether it has moved since the press.
    pub(super) grab: Option<Grab>,
    pub(super) grab_moved: bool,
    pub(super) grab_watch: bool,
    /// The window the user's press in the Viewer went to, as it was then.
    pub(super) pressed: Option<Grab>,
    pub(super) pressed_moved: bool,
    pub(super) last_escape_check: Option<Instant>,
    pub(super) drag_guard: Option<ViewerDragGuard>,
    pub(super) cache: Option<(Vec<Hit>, Instant)>,
    /// For a click that stands for an element's press: the element's own
    /// windows. A press whose window there, by the window its panels
    /// belong to, is another goes nowhere (`Center::of`).
    pub(super) expect: Option<Vec<u32>>,
    /// For an agent's click on an element (`Forwarder::click_in`): check
    /// the user's focus again as the press goes out.
    pub(super) check_front: bool,
    /// The window whose app's user window took focus as a click checked for
    /// it was about to go out, so nothing was sent.
    pub(super) front_took: Option<WindowTarget>,
    /// Set when a bound click's press was held back because the element's
    /// window was no longer at the point.
    pub(super) moved: bool,
    /// For an agent's press aimed at a pop-up its screenshot showed: that
    /// pop-up's window. A press that would hit another window goes nowhere
    /// (`open_menu::press_reaches`).
    pub(super) aim: Option<u32>,
    /// Set when a press was held back because the pop-up it was aimed at
    /// was no longer at the point.
    pub(super) closed: bool,
    seed: u64,
    /// When this display's last key went out, or a type call's readback
    /// saw its text: the next type call's first key waits
    /// `typing::KEY_SPACING_MS` after it.
    pub(super) last_key: Option<Instant>,
}

impl Worker {
    pub(super) fn new() -> Self {
        Self {
            source: CGEventSource::new(CGEventSourceStateID::HIDSystemState),
            focused: None,
            focused_at: 0,
            woken: None,
            restore: Vec::new(),
            retry_at: None,
            known: Vec::new(),
            pressed_panels: Vec::new(),
            refused: None,

            gesture: None,
            grab: None,
            grab_moved: false,
            grab_watch: false,
            pressed: None,
            pressed_moved: false,
            last_escape_check: None,
            drag_guard: None,
            cache: None,
            expect: None,
            check_front: false,
            aim: None,
            closed: false,
            front_took: None,
            moved: false,
            seed: u64::from(std::process::id()) ^ 0x9e37_79b9_7f4a_7c15,
            last_key: None,
        }
    }

    /// A click group id: coalesces the events of one gesture.
    pub(super) fn next_group(&mut self) -> i64 {
        // xorshift; any non-zero 31-bit number will do.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        let range = u64::from(i32::MAX.unsigned_abs()) - 1;
        i64::try_from(self.seed % range).unwrap_or(0) + 1
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "SkyLight pointer event poster takes target, coordinates, event type, and flags"
    )]
    pub(super) fn post(
        &self,
        kind: CGEventType,
        at: (f64, f64),
        target: WindowTarget,
        button: Button,
        click_state: i64,
        group: i64,
        flags: CGEventFlags,
    ) {
        if let Some(event) = self.mouse_event(kind, at, target, button, click_state, group, flags) {
            // One route only: posting through SkyLight and the public API
            // both delivers every event twice to AppKit targets.
            deliver(&event, target.pid, false);
        }
    }

    /// The mouse event `post` sends, stamped for `target`, not sent.
    #[expect(
        clippy::too_many_arguments,
        reason = "CGEvent builder takes target, coordinates, event type, button, click count, and flags"
    )]
    pub(super) fn mouse_event(
        &self,
        kind: CGEventType,
        at: (f64, f64),
        target: WindowTarget,
        button: Button,
        click_state: i64,
        group: i64,
        flags: CGEventFlags,
    ) -> Option<CFRetained<CGEvent>> {
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            CGPoint::new(at.0, at.1),
            button.cg(),
        )?;
        CGEvent::set_flags(Some(&event), flags);
        // SAFETY: `event` is a live CGEvent owned here; the fields and values are
        // plain integers, and the native side checks SkyLight's symbols.
        unsafe {
            SSEventSetIntegerField(&event, 1, click_state); // kCGMouseEventClickState
            SSEventSetIntegerField(&event, 3, i64::from(button.cg().0)); // kCGMouseEventButtonNumber
            SSEventSetIntegerField(&event, 7, 3); // kCGMouseEventSubtype: touch
            if group != 0 {
                SSEventSetIntegerField(&event, 58, group); // click group: coalesces one gesture
            }
        }
        let (bounds, local) = stamp_routing(&event, at, target);
        if matches!(
            kind,
            CGEventType::LeftMouseDown
                | CGEventType::LeftMouseUp
                | CGEventType::RightMouseDown
                | CGEventType::RightMouseUp
                | CGEventType::OtherMouseDown
                | CGEventType::OtherMouseUp
        ) {
            diagnostics::emit(|| ClickEvent::Stamp {
                event_type: kind.0,
                target,
                global: at,
                bounds,
                local,
            });
        }
        Some(event)
    }

    /// The topmost resizable window whose edge is just outside a point:
    /// macOS takes a press there as the start of a resize. Follows visual
    /// Z-order so the Viewer never clicks through a visible window onto one
    /// hidden below (`M2`).
    pub(super) fn edge_hit(&mut self, at: (f64, f64)) -> Option<Hit> {
        const MARGIN: f64 = 4.0;
        let hit = self
            .cache
            .as_ref()?
            .0
            .iter()
            .find(|h| h.layer == 0 && h.bounds.inset(-MARGIN, -MARGIN).contains(at))
            .copied()?;
        crate::mac::ax::window_element(hit.target)
            .is_some_and(|w| crate::mac::ax::settable(&w, "AXSize"))
            .then_some(hit)
    }

    /// Topmost window at a global point in visual Z-order (`M2`). Moves and
    /// scrolls reuse a list up to 100 ms old; clicks always query WindowServer.
    pub(super) fn hit(&mut self, at: (f64, f64), fresh: bool) -> Option<Hit> {
        let now = Instant::now();
        let reuse = !fresh
            && self
                .cache
                .as_ref()
                .is_some_and(|(_, t)| now - *t < Duration::from_millis(100));
        if !reuse {
            self.cache = Some((hits(), now));
        }
        topmost_hit_in(&self.cache.as_ref()?.0, at)
    }
}
