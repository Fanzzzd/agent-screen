use super::focus::display_of;
use super::routing::{Hit, hits, is_list, menu_pids_for, topmost_hit_in};
use super::stamping::{deliver_if, post_now, post_now_if, scroll_event, stamp_routing};
use super::worker::{PostedDown, Press, Worker};
use super::{Button, SSEventSetWindowLocation, activations, is_front};
use crate::mac::click_diagnostics::Event as ClickEvent;
use crate::mac::viewer_input::GESTURE;
use crate::mac::windows::Grab;
use crate::mac::{cg, click_diagnostics as diagnostics};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::{What, release_button};
use agent_screen_model::open_menu::press_reaches;
use agent_screen_model::shared_app::{bound_click_reaches, press_still_bound};
use agent_screen_model::viewer_gesture::{GrabProgress, Post, Token, global};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventType, CGWindowLevelForKey, CGWindowLevelKey,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) enum DragPath {
    Scripted { from: (f64, f64), to: (f64, f64) },
    Viewer((f64, f64)),
}

#[derive(Clone, Copy)]
pub(super) enum ViewerHit {
    Press,
    Hover,
}

/// Takeover stops queued agent input. The user's own Viewer input
/// must still get through.
#[derive(Clone, Copy)]
pub(super) enum PointerSource<'a> {
    Viewer,
    Press(Token),
    Release(Token),
    Agent(&'a AtomicBool),
}

impl PointerSource<'_> {
    pub(super) fn allowed(self) -> bool {
        match self {
            Self::Viewer => true,
            Self::Press(t) => GESTURE.lock().live(t),
            Self::Release(t) => GESTURE.lock().current(t),
            Self::Agent(stopped) => !stopped.load(Ordering::Relaxed),
        }
    }
}

pub(super) fn record_hit(hit: Option<Hit>) {
    diagnostics::emit(|| ClickEvent::Hit {
        target: hit.map(|h| h.target),
        host: hit.map(|h| h.host),
        layer: hit.map(|h| h.layer),
        bounds: hit.map(|h| h.bounds),
    });
}

/// AppKit and .appex menus ignore posted clicks outside their window
/// (#207). Cancel them first, even when the click hits empty space.
fn cancel_outside(
    windows: &[Hit],
    at: (f64, f64),
    within: Rect,
    popup_menu: i64,
    source: PointerSource<'_>,
) -> Option<WindowTarget> {
    let mut cancelled = None;
    for m in windows {
        if m.layer == popup_menu
            && m.bounds.intersects(&within)
            && !m.bounds.contains(at)
            && crate::mac::ax::cancel_menu_at(&menu_pids_for(m, windows), m.bounds.mid(), || {
                source.allowed()
            })
        {
            cancelled = Some(m.host);
        }
    }
    cancelled
}

fn opens_menu(hit: Hit, at: (f64, f64), button: Button, flags: CGEventFlags) -> bool {
    match button {
        Button::Right => true,
        Button::Left => {
            flags.contains(CGEventFlags::MaskControl)
                || (hit.layer == 0
                    && agent_screen_model::menu_guard::guards_click(
                        crate::mac::ax::menu_opener_at(hit.target.pid, at),
                    ))
        }
        Button::Middle => false,
    }
}

impl Worker {
    pub(super) fn mouse_down(
        &mut self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) -> Option<WindowTarget> {
        // A button an agent left held is released before anyone presses
        // again, such as the user taking over.
        if !self.ready_for_press() {
            return None;
        }
        let mut hit = self.hit(at, true);
        if matches!(source, PointerSource::Press(_)) {
            self.grab = None;
            self.grab_progress = GrabProgress::Stationary;
            if button == Button::Left
                && let Some(candidate) = hit
                && candidate.layer == 0
                && candidate.target == candidate.host
                && crate::mac::ax::in_title_strip(candidate.bounds, at)
            {
                record_hit(hit);
                if self.grab(candidate, at, source) {
                    return None;
                }
                // AX can block while the window under the press changes.
                hit = self.hit(at, true);
                if hit.is_none_or(|h| h.target != candidate.target || h.host != candidate.host) {
                    return None;
                }
            }
            if !source.allowed() {
                return None;
            }
        }
        let hit = hit.or_else(|| self.edge_hit(at));
        record_hit(hit);
        // A click for an element's press goes only to the element's own
        // window, checked here, as the press goes out: another window that
        // covers it since, or none, gets nothing.
        if let Some(own) = &self.expect
            && !bound_click_reaches(hit.map(|h| h.host.window_id), own)
        {
            tracing::info!(
                "input: press at {at:?} found {:?} there, not the element's window {own:?}; nothing sent",
                hit.map(|h| h.host.window_id)
            );
            self.moved = true;
            return None;
        }
        // A press aimed at a pop-up goes only onto it, checked here, as the
        // press goes out: once it closed, the window under it gets nothing.
        if let Some(aim) = self.aim
            && !press_reaches(aim, hit.map(|h| (h.target.window_id, h.host.window_id)))
        {
            tracing::info!(
                "input: press at {at:?} found {:?} there, not the pop-up {aim} it was aimed at; nothing sent",
                hit.map(|h| h.target.window_id)
            );
            self.closed = true;
            return None;
        }
        let popup_menu = i64::from(CGWindowLevelForKey(
            CGWindowLevelKey::PopUpMenuWindowLevelKey,
        ));
        let Some(hit) = hit else {
            // Clicking empty space on a display where an NSMenu (`layer == 101`)
            // is stuck open should still cancel that menu (#207).
            if matches!(button, Button::Left)
                && let Some(within) = cg::active_displays()
                    .into_iter()
                    .map(cg::display_bounds)
                    .find(|b| b.contains(at))
            {
                let windows = self.cache.as_ref().map_or_else(hits, |(l, _)| l.clone());
                if let Some(host) = cancel_outside(&windows, at, within, popup_menu, source) {
                    return Some(host);
                }
            }
            tracing::info!("input: no window at {at:?}");
            return None;
        };
        let target = hit.target;
        tracing::debug!("input: press at {at:?} goes to {target:?}");
        // The windows the press was hit-tested in, taken a moment ago.
        let windows = self.cache.as_ref().map_or_else(hits, |(l, _)| l.clone());
        let within_display = cg::active_displays()
            .into_iter()
            .map(cg::display_bounds)
            .find(|b| b.contains(at))
            .or_else(|| display_of(target.window_id));
        if hit.layer == popup_menu
            && matches!(button, Button::Left)
            && crate::mac::ax::press_menu_item_at(&menu_pids_for(&hit, &windows), at, || {
                source.allowed()
            })
        {
            // No posted: the release that follows has nothing to send.
            tracing::debug!("input: pressed the menu item at {at:?}");
            return Some(target);
        }
        if hit.layer != popup_menu
            && matches!(button, Button::Left)
            && let Some(within) = within_display
        {
            let _ = cancel_outside(&windows, at, within, popup_menu, source);
        }
        // The press and its release are this display's turn at the app.
        if !crate::mac::app_turn::take_while(target.pid, What::Pointer, || source.allowed()) {
            return None;
        }
        // A list of the front app takes the user's press as it is: making it key
        // would take key from the window it belongs to, and a list that
        // closes then closes before the press lands. An app in the
        // background drops a press on a window that isn't key, and a file
        // panel is another process's, so there the focus goes as before.
        // Only for the user's press: an agent's click focuses as before, so
        // the user's key window is remembered and handed back.
        if !matches!(source, PointerSource::Agent(_))
            && hit.target == hit.host
            && is_front(target.pid)
            && is_list(&windows, at)
        {
            tracing::debug!("input: press on a list of the front app at {at:?}, focus kept");
        } else {
            // The turn can wait for another display's input to the app:
            // check an element's click again before the focus goes out.
            if !self.still_goes(at, hit) {
                return None;
            }
            self.focus_waking_checked(target, hit.host, true, &|| !source.allowed());
        }
        if !source.allowed() || !self.send_press(hit, at, button, clicks, flags, source) {
            return None;
        }
        if hit.target != hit.host {
            self.pressed_panels.push(target.window_id);
        }
        // Keys go to the window clicked, not to one that opened earlier.
        if let Some(within) = within_display {
            self.known = windows
                .iter()
                .filter(|h| h.layer == 0 && within.contains(h.bounds.mid()))
                .map(|h| h.host.window_id)
                .collect();
        }
        self.woken = Some((target.window_id, activations()));
        Some(target)
    }

    /// Resolve the menu control and route both events before the last
    /// check. Only a posted down gets a gesture and a matching up.
    fn send_press(
        &mut self,
        hit: Hit,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) -> bool {
        let target = hit.target;
        let group = self.next_group();
        let moved = self.mouse_event(CGEventType::MouseMoved, at, target, button, 0, group, flags);
        let Some(down) = self.mouse_event(button.down(), at, target, button, clicks, group, flags)
        else {
            return false;
        };
        if matches!(source, PointerSource::Agent(_))
            && !is_front(target.pid)
            && opens_menu(hit, at, button, flags)
            && source.allowed()
        {
            crate::mac::menu_guard::before_menu(target.pid);
        }
        if !self.still_goes(at, hit) || !source.allowed() {
            return false;
        }
        if let Some(moved) = moved {
            post_now(&moved, target.pid, false);
        }
        if !post_now_if(&down, target.pid, false, || source.allowed()) {
            return false;
        }
        if let PointerSource::Press(token) = source {
            crate::mac::real_input::release_log::posted(
                token,
                true,
                CGEvent::timestamp(Some(&down)),
            );
        }
        self.posted = Some(PostedDown {
            target,
            group,
            press: match source {
                PointerSource::Press(t) | PointerSource::Release(t) => Press::Viewer(t),
                _ => Press::SingleCall,
            },
            at,
            moved: false,
        });
        true
    }

    /// Whether an element's click (`Forwarder::click_in`) may still press
    /// `hit` at `at`, after a wait: hit-tested again, the point shows the
    /// same window, one of the element's own (`press_still_bound`), and
    /// posted input reaches no window of the user's (`posts_to`). On a miss
    /// it records why, and nothing is sent. Any other click goes on.
    fn still_goes(&mut self, at: (f64, f64), hit: Hit) -> bool {
        // A press aimed at a pop-up: the pop-up may have closed during the
        // wait, as when the grant that held its app in front ended.
        if let Some(aim) = self.aim {
            let now = topmost_hit_in(&hits(), at).map(|h| (h.target.window_id, h.host.window_id));
            if !press_reaches(aim, now) {
                tracing::info!(
                    "input: press at {at:?} now finds {now:?} there, not the pop-up {aim} it was aimed at; nothing sent"
                );
                self.closed = true;
                return false;
            }
        }
        if let Some(own) = &self.expect {
            let ids = |h: &Hit| (h.target.window_id, h.host.window_id);
            let now = topmost_hit_in(&hits(), at).map(|h| ids(&h));
            if !press_still_bound(ids(&hit), now, own) {
                tracing::info!(
                    "input: press at {at:?} now finds {now:?} there, not {:?} of the element's windows {own:?}; nothing sent",
                    ids(&hit)
                );
                self.moved = true;
                return false;
            }
        }
        if self.check_front && !crate::mac::shared_app::posts_to(hit.host) {
            tracing::info!(
                "input: press at {at:?}: the user's window of its app has focus now; nothing sent"
            );
            self.front_took = Some(hit.host);
            return false;
        }
        true
    }

    pub(super) fn posted_for(&self, token: Token) -> bool {
        self.posted
            .as_ref()
            .is_some_and(|p| p.press == Press::Viewer(token))
    }

    /// Hold the window whose title bar the user pressed in the Viewer, to
    /// move it as they drag. The window gets key focus as a click would
    /// give it; nothing is posted until the release.
    fn grab(&mut self, hit: Hit, at: (f64, f64), source: PointerSource<'_>) -> bool {
        let Some(display) = cg::active_displays()
            .into_iter()
            .find(|&id| cg::display_bounds(id).contains(at))
        else {
            return false;
        };
        let Some(grab) = Grab::title_bar(hit.target, hit.bounds, at, display) else {
            return false;
        };
        if !crate::mac::app_turn::take_while(hit.target.pid, What::Pointer, || source.allowed()) {
            return false;
        }
        self.focus_waking_checked(hit.target, hit.host, false, &|| !source.allowed());
        tracing::debug!(
            "input: holding window {} by its title bar",
            hit.target.window_id
        );
        self.grab = Some(grab);
        true
    }

    /// A new press must not overwrite an agent's still-pending release.
    pub(super) fn ready_for_press(&mut self) -> bool {
        self.release_agent_button();
        !self.posted.as_ref().is_some_and(|g| g.press.split())
    }

    /// Let go of a button an agent left held, where its pointer was, not
    /// where the user now presses: an agent's drag drops where it was.
    pub(super) fn release_agent_button(&mut self) {
        if let Some(g) = self.posted.as_ref().filter(|g| g.press.split()) {
            self.mouse_up(g.at, Button::Left, 1, CGEventFlags::empty());
        }
    }

    /// Only a Takeover hands recovery of the agent's release to the Viewer.
    pub(super) fn release_for_takeover(&mut self) {
        self.release_agent_button();
        if let Some(g) = self.posted.as_mut().filter(|g| g.press.split()) {
            g.press = Press::TakeoverRelease;
        }
    }

    /// Movement can retry an outstanding up, but must not end a live drag.
    pub(super) fn ready_for_move(&mut self) -> bool {
        if self
            .posted
            .as_ref()
            .is_some_and(|g| matches!(g.press, Press::ReleaseOnly | Press::TakeoverRelease))
        {
            self.release_agent_button();
            return self.posted.is_none();
        }
        true
    }

    pub(super) fn mouse_dragged(&mut self, to: (f64, f64), button: Button, flags: CGEventFlags) {
        self.mouse_dragged_while(to, button, flags, || true);
    }

    /// A drag split across calls takes a new App Turn for each move.
    /// Takeover releases at the last point we actually posted. Return
    /// whether any part of this move went out.
    pub(super) fn mouse_dragged_while(
        &mut self,
        to: (f64, f64),
        button: Button,
        flags: CGEventFlags,
        allowed: impl Fn() -> bool,
    ) -> bool {
        let Some(from) = self.posted.as_ref().map(|g| g.at) else {
            return false;
        };
        self.drag_steps(
            DragPath::Scripted { from, to },
            button,
            flags,
            allowed,
            Some,
        )
    }

    /// Only scripted drags need a lead-in. Resolve a live Viewer sample
    /// against the current display after waiting for the App Turn.
    pub(super) fn drag_steps(
        &mut self,
        path: DragPath,
        button: Button,
        flags: CGEventFlags,
        allowed: impl Fn() -> bool,
        global: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    ) -> bool {
        let Some(g) = &self.posted else { return false };
        let first = !g.moved;
        let (target, group) = (g.target, g.group);
        if !crate::mac::app_turn::take_while(target.pid, What::Pointer, &allowed) {
            return false;
        }
        let mut post = |at| {
            if !allowed() {
                return false;
            }
            let Some(at) = global(at) else {
                return false;
            };
            let Some(event) =
                self.mouse_event(button.dragged(), at, target, button, 1, group, flags)
            else {
                return false;
            };
            if !post_now_if(&event, target.pid, false, &allowed) {
                return false;
            }
            if let Some(g) = &mut self.posted {
                g.at = at;
                g.moved = true;
            }
            true
        };
        let (from, to) = match path {
            DragPath::Scripted { from, to } => (from, to),
            DragPath::Viewer(at) => return post(at),
        };
        let mut sent = false;
        // AppKit starts a resize, or a drag in an app, once the pointer
        // has gone 3 to 5 points from the press, and loses a move that jumps
        // past that at once. A hand's first moves are a point or so each: so
        // are these, up to 8 points, before the agent's move.
        if first {
            let (dx, dy) = (to.0 - from.0, to.1 - from.1);
            let length = dx.hypot(dy);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the length is clamped to at most 9.0 before the cast"
            )]
            let eased_steps = length.ceil().min(9.0) as i32;
            for k in 1..eased_steps {
                let t = f64::from(k) / length;
                let step = (from.0 + dx * t, from.1 + dy * t);
                if !post(step) {
                    return sent;
                }
                sent = true;
                thread::sleep(Duration::from_millis(16));
            }
            // The resize takes a moment to start: a move sent sooner is lost.
            thread::sleep(Duration::from_millis(100));
        }
        post(to) || sent
    }

    pub(super) fn mouse_up(
        &mut self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
    ) -> bool {
        self.finish_up(at, button, clicks, flags, None)
    }

    pub(super) fn finish_up(
        &mut self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        viewer: Option<Post>,
    ) -> bool {
        let Some(g) = &self.posted else { return false };
        let event = self.mouse_event(button.up(), at, g.target, button, clicks, g.group, flags);
        // Only a split agent press has a retry path. The Viewer has
        // already ended its gesture and must be free to hover again.
        let retryable = g.press.split();
        let sent = release_button(&mut self.posted, |press| {
            let Some(event) = event else { return false };
            let posted = if let Some(post) = viewer.filter(|p| p.button == 0) {
                super::stamping::viewer_post(&event, press.target, post)
            } else {
                super::stamping::deliver(&event, press.target.pid, false)
            };
            if let Press::Viewer(token) = press.press {
                crate::mac::real_input::stop_tracking(token);
                if posted {
                    crate::mac::real_input::release_log::posted(
                        token,
                        false,
                        CGEvent::timestamp(Some(&event)),
                    );
                }
            }
            posted
        });
        if !retryable {
            self.posted = None;
        } else if let Some(press) = &mut self.posted
            && press.press == Press::AgentHeld
        {
            // A refused release still owes an up, never another drag step.
            press.press = Press::ReleaseOnly;
        }
        sent
    }

    /// Resolve the Viewer point only after any pending release. A display
    /// can move or go offline while the previous app holds its turn.
    pub(super) fn viewer_hit_point(
        &mut self,
        local: (f64, f64),
        action: ViewerHit,
        bounds: impl FnOnce() -> Rect,
    ) -> Option<(f64, f64)> {
        let ready = match action {
            ViewerHit::Press => self.ready_for_press(),
            // Hover alone is not Takeover (ADR 0004).
            ViewerHit::Hover => {
                if self
                    .posted
                    .as_ref()
                    .is_some_and(|g| g.press == Press::TakeoverRelease)
                {
                    self.release_agent_button();
                    self.cache = None;
                }
                self.posted.is_none()
            }
        };
        if !ready {
            return None;
        }
        let current = bounds();
        global(local, current).filter(|&at| current.contains(at))
    }

    pub(super) fn mouse_moved(
        &mut self,
        to: (f64, f64),
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) -> bool {
        if self.posted.is_some() {
            return false;
        }
        let Some(hit) = self.hit(to, false) else {
            return false;
        };
        let Some(event) = self.mouse_event(
            CGEventType::MouseMoved,
            to,
            hit.target,
            Button::Left,
            0,
            0,
            flags,
        ) else {
            return false;
        };
        deliver_if(&event, hit.target.pid, false, || source.allowed())
    }

    pub(super) fn scroll(
        &mut self,
        at: (f64, f64),
        delta: (f64, f64),
        continuous: bool,
        (phase, momentum): (i64, i64),
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) -> bool {
        let Some(hit) = self.hit(at, false) else {
            return false;
        };
        // On a Mac the window under the pointer takes the scroll, focused
        // or not. Apps here see events posted to them, and some hand those
        // to their focused view, so focus the window under the pointer when
        // a gesture starts, as a click would. Wheel ticks have no phase.
        let starts = matches!(phase, 1 | 128) || (phase == 0 && momentum == 0);
        if starts && self.focused.target() != Some(hit.target) {
            if !crate::mac::app_turn::take_while(hit.target.pid, What::Pointer, || source.allowed())
            {
                return false;
            }
            self.focus_waking_checked(hit.target, hit.host, true, &|| !source.allowed());
        }
        let Some(event) = scroll_event(
            self.source.as_deref(),
            at,
            delta,
            continuous,
            phase,
            momentum,
            flags,
        ) else {
            return false;
        };
        let (routed, _) = stamp_routing(&event, at, hit.target);
        // AppKit routes a scroll by its location in the window, and drops it
        // when that point misses: give it relative to the window that draws it.
        let local = hit.scroll_location(at, routed);
        // SAFETY: `event` is a live CGEvent borrowed for the call, and the point is passed by value; the native side checks SkyLight's symbols.
        unsafe { SSEventSetWindowLocation(&event, CGPoint::new(local.0, local.1)) };
        deliver_if(&event, hit.target.pid, false, || source.allowed())
    }
}
