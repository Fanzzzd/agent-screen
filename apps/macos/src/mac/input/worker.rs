use super::activation::Lease;
use super::drag_keys::KeptKeys;
use super::drag_session::{Before, Carried};
use super::forwarder::AgentStop;
use super::hand_back::Restore;
use super::held_chord::HeldKey;
use super::hover::Hover;
use super::routing::{Hit, hits, reordered_since, topmost_hit_in};
use super::stamping::stamp_routing;
use super::{Admit, Button, Only, Refused, SSEventSetIntegerField};
use crate::model::WindowTarget;
use agent_screen_model::key_window::{Focus, Lost};
use agent_screen_model::open_menu::Framed;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Press {
    SingleCall,
    AgentHeld,
    ReleaseOnly,
    TakeoverRelease,
}

impl Press {
    pub(super) fn split(self) -> bool {
        matches!(
            self,
            Self::AgentHeld | Self::ReleaseOnly | Self::TakeoverRelease
        )
    }
}

pub(super) struct PostedDown {
    pub(super) target: WindowTarget,
    pub(super) group: i64,
    pub(super) press: Press,
    /// Where the pointer last was in this gesture.
    pub(super) at: (f64, f64),
    /// Whether the button moved since the press.
    pub(super) moved: bool,
    /// Where the whole drag ends, when known at the press.
    pub(super) drop: Option<(f64, f64)>,
    /// Set once a system drag session took the gesture over and ended.
    pub(super) carried: Option<Carried>,
    /// From its first move on.
    pub(super) before: Option<Before>,
    pub(super) keys: Option<KeptKeys>,
}

pub(super) struct Worker {
    pub(super) source: Option<CFRetained<CGEventSource>>,
    pub(super) focused: Focus,
    pub(super) lost: Option<Lost>,
    /// The user's windows whose key focus keys here took, one per app;
    /// handed back when the keys are done.
    pub(super) restore: Vec<Restore>,
    /// When the hand-backs that are `owed` run again, and what stops the
    /// agent's: a Takeover since the first try, too.
    pub(super) retry: Option<(Instant, AgentStop)>,
    /// The display's windows when keys last went out, to tell one a
    /// shortcut opened since. None before the first keys to a window that
    /// was picked by itself: then no other counts as opened since.
    pub(super) known: Option<Vec<u32>>,
    /// The window a call named for its keys, until `keys_done`: once it
    /// closes, they go to no other.
    pub(super) named: Option<WindowTarget>,
    /// The app told that it is active.
    pub(super) active: Option<Lease>,
    /// File panels clicked since they opened: those take keys.
    pub(super) pressed_panels: Vec<u32>,
    /// Set when keys were refused, as their app's focused window was off
    /// the Agent Displays.
    pub(super) refused: Option<Refused>,

    pub(super) posted: Option<PostedDown>,
    /// Where an agent left its pointer.
    pub(super) hover: Option<Hover>,
    /// Chords an agent holds down, each owed its release.
    pub(super) held_keys: Vec<HeldKey>,
    /// The id the last held chord got.
    pub(super) last_held: u64,
    pub(super) cache: Option<(Vec<Hit>, Instant)>,
    /// For a click that stands for an element's press: the element's own
    /// windows. A press whose window there, by the window its panels
    /// belong to, is another goes nowhere (`Center::of`).
    pub(super) expect: Option<Vec<u32>>,
    /// For a press that names its window: a point over no window still
    /// closes a menu, and any other window gets nothing.
    pub(super) only: Option<Only>,
    /// For an agent's click on an element (`Forwarder::click_in`): check
    /// the user's focus again as the press goes out.
    pub(super) check_front: bool,
    /// For an agent's click on a numbered element: the last look at it,
    /// which holds the press back unless it still is what the agent saw.
    pub(super) admit: Option<Admit>,
    /// The window whose app's user window took focus as a click checked for
    /// it was about to go out, so nothing was sent.
    pub(super) front_took: Option<WindowTarget>,
    /// Set when a click's press was held back because the element's window
    /// was no longer at the point, or the pop-up there moved.
    pub(super) moved: bool,
    /// For an agent's press aimed at a pop-up its screenshot showed: that
    /// pop-up. A press that would hit another window, or this one elsewhere,
    /// goes nowhere (`open_menu::press_reaches`).
    pub(super) aim: Option<Framed>,
    /// Set when a press was held back because the pop-up it was aimed at
    /// was no longer at the point.
    pub(super) closed: bool,
    seed: u64,
    /// When this display's last key went out, or a type call's readback
    /// saw its text: the next type call's first key waits
    /// `typing::KEY_SPACING_MS` after it.
    pub(super) last_key: Option<Instant>,
    /// When this display's last typed space went out (`stamping::space_flags`).
    pub(super) last_space: Option<Instant>,
}

impl Worker {
    pub(super) fn new() -> Self {
        Self {
            source: CGEventSource::new(CGEventSourceStateID::HIDSystemState),
            focused: Focus::Never,
            lost: None,
            restore: Vec::new(),
            retry: None,
            known: None,
            named: None,
            active: None,
            pressed_panels: Vec::new(),
            refused: None,

            posted: None,
            hover: None,
            held_keys: Vec::new(),
            last_held: 0,
            cache: None,
            expect: None,
            only: None,
            check_front: false,
            admit: None,
            aim: None,
            closed: false,
            front_took: None,
            moved: false,
            seed: u64::from(std::process::id()) ^ 0x9e37_79b9_7f4a_7c15,
            last_key: None,
            last_space: None,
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

    /// Build a mouse event stamped for `target` without sending it.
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
        // SAFETY: `event` is a live CGEvent owned here; the fields and values are plain integers, and the native side checks SkyLight's symbols.
        unsafe {
            SSEventSetIntegerField(&event, 1, click_state); // kCGMouseEventClickState
            SSEventSetIntegerField(&event, 3, i64::from(button.cg().0)); // kCGMouseEventButtonNumber
            SSEventSetIntegerField(&event, 7, 3); // kCGMouseEventSubtype: touch
            if group != 0 {
                SSEventSetIntegerField(&event, 58, group); // click group: coalesces one gesture
            }
        }
        stamp_routing(&event, at, target);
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

    /// What a press at a point goes to, read afresh.
    pub(super) fn press_hit(&mut self, at: (f64, f64)) -> Option<Hit> {
        self.hit(at, true).or_else(|| self.edge_hit(at))
    }

    /// Topmost window at a global point in visual Z-order (`M2`). Moves and
    /// scrolls reuse a list up to 100 ms old, unless windows were raised
    /// since; clicks always query WindowServer.
    pub(super) fn hit(&mut self, at: (f64, f64), fresh: bool) -> Option<Hit> {
        let now = Instant::now();
        let reuse = !fresh
            && self.cache.as_ref().is_some_and(|(_, t)| {
                now - *t < Duration::from_millis(100) && !reordered_since(*t)
            });
        if !reuse {
            self.cache = Some((hits(), now));
        }
        topmost_hit_in(&self.cache.as_ref()?.0, at)
    }
}
