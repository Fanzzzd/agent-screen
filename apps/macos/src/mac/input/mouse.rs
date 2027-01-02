use super::drag_keys::KeptKeys;
use super::drag_session::{Before, Carried};
use super::focus::{Stops, display_of};
use super::forwarder::AgentStop;
use super::hand_back::TakenBy;
use super::routing::{Hit, hits, menu_pids_for, topmost_hit_in};
use super::stamping::{deliver_if, post_now, post_now_if, scroll_event, stamp_routing};
use super::worker::{PostedDown, Press, Worker};
use super::{Button, SSEventSetWindowLocation, is_front};
use crate::mac::ax::{MenuPress, press_menu_item_at};
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::{What, release_button};
use agent_screen_model::open_menu::press_reaches;
use agent_screen_model::shared_app::{bound_click_reaches, press_still_bound};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEventFlags, CGEventType, CGWindowLevelForKey, CGWindowLevelKey};
use std::sync::atomic::Ordering;
use std::time::Duration;

const DRAG_STEPS: i32 = 20;

/// The point nearest `at` on the way `from` a drag's source `to` its target
/// that is a step away from both: a release at the source may act on it,
/// though still does inside a large one.
fn short_of(from: (f64, f64), to: (f64, f64), at: (f64, f64)) -> (f64, f64) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = dx.hypot(dy);
    if length == 0.0 {
        return from;
    }
    let step = 1.0 / f64::from(DRAG_STEPS);
    let gone = (at.0 - from.0).hypot(at.1 - from.1) / length;
    let t = gone.clamp(step, 1.0 - step);
    (from.0 + dx * t, from.1 + dy * t)
}

#[derive(Clone, Copy)]
pub(super) struct PointerSource<'a>(pub(super) &'a AgentStop);
impl PointerSource<'_> {
    pub(super) fn allowed(self) -> bool {
        !self.0.is_set()
    }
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
        let hit = self.press_hit(at);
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
        if let Some(hit) = hit
            && !self.may_reach(at, hit, Some(hit))
        {
            return None;
        }
        // A press aimed at a pop-up goes only onto it, checked here, as the
        // press goes out: once it closed or moved, nothing is sent.
        if !self.still_aimed(at, hit) {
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
        if hit.layer == popup_menu && matches!(button, Button::Left) {
            let pids = menu_pids_for(&hit, &windows);
            let allowed = || source.allowed();
            match press_menu_item_at(&pids, at, allowed, || {
                self.still_there(at) && self.still_reaches(at, hit)
            }) {
                // No posted: the release that follows has nothing to send.
                MenuPress::Pressed => {
                    tracing::debug!("input: pressed the menu item at {at:?}");
                    return Some(target);
                }
                MenuPress::Held => return None,
                MenuPress::NoItem => {}
            }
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
        // The turn can wait for another display's input to the app:
        // check an element's click again before the focus goes out.
        if !self.still_goes(at, hit) {
            return None;
        }
        let stopped = || !source.allowed();
        let stops = Stops::flag(&stopped);
        let wakes = hit.needs_wake(&self.pressed_panels);
        let _ = self.reach(target, hit.host, wakes, TakenBy::Agent, stops);
        if !source.allowed() || !self.send_press(hit, at, button, clicks, flags, source) {
            return None;
        }
        if hit.target != hit.host {
            self.pressed_panels.push(target.window_id);
        }
        // Keys go to the window clicked, not to one that opened earlier.
        if let Some(within) = within_display {
            let on = windows
                .iter()
                .filter(|h| h.layer == 0 && within.contains(h.bounds.mid()));
            self.known = Some(on.map(|h| h.host.window_id).collect());
            self.named = None;
        }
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
        if !is_front(target.pid) && opens_menu(hit, at, button, flags) && source.allowed() {
            crate::mac::menu_guard::before_menu(target.pid);
        }
        if !self.still_goes(at, hit) || !source.allowed() {
            return false;
        }
        if let Some(moved) = moved {
            post_now(&moved, target.pid, false);
            self.leave_for(Some(target));
            if let Some(hover) = &mut self.hover {
                hover.at = at;
            }
        }
        // Noting the press can wait on WindowServer.
        let goes = || self.still_there(at) && self.still_reaches(at, hit) && source.allowed();
        if !post_now_if(&down, target.pid, false, goes) {
            return false;
        }
        self.posted = Some(PostedDown {
            target,
            group,
            press: Press::SingleCall,
            at,
            moved: false,
            drop: None,
            carried: None,
            before: None,
            keys: None,
        });
        true
    }

    /// Whether a press at `at`, which hits `hit`, may go out: it is aimed at
    /// no pop-up, or at one that is still there (`press_reaches`). On a miss it
    /// records why, and nothing is sent.
    pub(super) fn still_aimed(&mut self, at: (f64, f64), hit: Option<Hit>) -> bool {
        let Some(aim) = self.aim else { return true };
        let now = hit.map(Hit::windows);
        if press_reaches(aim, now) {
            return true;
        }
        tracing::info!(
            "input: press at {at:?} finds {now:?} there, not the pop-up {aim:?} it was aimed at; nothing sent"
        );
        self.closed = true;
        // After a first press, a pop-up that is there but moved leaves the
        // click unfinished; one that closed took it.
        self.moved = now.is_some_and(|now| now.iter().any(|(window, _)| *window == aim.0));
        false
    }

    /// Whether a press at `at` that goes to `hit` may, when it finds `now`
    /// there: `hit` belongs to the window it is bound to (`only`) and is
    /// still what the point shows. On a miss it records why.
    fn may_reach(&mut self, at: (f64, f64), hit: Hit, now: Option<Hit>) -> bool {
        let Some(only) = &self.only else { return true };
        let ids = |h: Hit| (h.target.window_id, h.host.window_id);
        if press_still_bound(ids(hit), now.map(ids), &[only.host]) {
            return true;
        }
        tracing::info!(
            "input: press at {at:?} finds {:?} there, not {:?} of window {}; nothing sent",
            now.map(ids),
            ids(hit),
            only.host
        );
        only.missed.store(true, Ordering::Relaxed);
        self.moved = true;
        false
    }

    /// `may_reach` by the windows there now.
    fn still_reaches(&mut self, at: (f64, f64), hit: Hit) -> bool {
        if self.only.is_none() {
            return true;
        }
        let now = self.press_hit(at);
        self.may_reach(at, hit, now)
    }

    /// `still_aimed` by the windows there now.
    fn still_there(&mut self, at: (f64, f64)) -> bool {
        self.aim.is_none() || self.still_aimed(at, topmost_hit_in(&hits(), at))
    }

    /// Whether an element's click (`Forwarder::click_in`) may still press
    /// `hit` at `at`, after a wait: hit-tested again, the point shows the
    /// same window, one of the element's own (`press_still_bound`), and
    /// posted input reaches no window of the user's (`posts_to`). On a miss
    /// it records why, and nothing is sent. Any other click goes on.
    fn still_goes(&mut self, at: (f64, f64), hit: Hit) -> bool {
        // A press aimed at a pop-up: the pop-up may have closed during the
        // wait, as when the grant that held its app in front ended.
        if !self.still_there(at) {
            return false;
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
        if !self.still_reaches(at, hit) {
            return false;
        }
        if self.check_front && !crate::mac::shared_app::posts_to(hit.host) {
            tracing::info!(
                "input: press at {at:?}: the user's window of its app has focus now; nothing sent"
            );
            self.front_took = Some(hit.host);
            return false;
        }
        if self.admit.as_ref().is_some_and(|admit| !admit()) {
            tracing::info!(
                "input: press at {at:?}: the element may show another view; nothing sent"
            );
            self.moved = true;
            return false;
        }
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
        self.drop_agents_hand_backs();
        self.leave_for(None);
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

    /// Move the held button from `from` to `to`, or until a system drag
    /// session takes it there, and wait for drop targets to see it arrive.
    /// Where to let go once `allowed` says the user took over.
    pub(super) fn drag_along(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        flags: CGEventFlags,
        allowed: &dyn Fn() -> bool,
    ) -> Option<(f64, f64)> {
        let held = (Button::Left, flags);
        for step in 1..=DRAG_STEPS {
            let t = f64::from(step) / f64::from(DRAG_STEPS);
            let at = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
            self.mouse_dragged_while(at, Button::Left, flags, allowed);
            let carried = self.pause_in_drag(Duration::from_millis(16), to, held, allowed);
            if carried || !allowed() {
                break;
            }
        }
        let ended = |w: &Self| w.posted.as_ref().and_then(|g| g.carried);
        if ended(self).is_none() && allowed() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let over = matches!(ended(self), Some(Carried::Taken | Carried::Unkept));
        let at = self.posted.as_ref().map_or(from, |g| g.at);
        (!over && !allowed()).then(|| short_of(from, to, at))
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
        let sent = self.move_drag(to, button, flags, &allowed);
        // The next move of a gesture whose end isn't known is another call,
        // which may never come.
        if let Some(g) = &mut self.posted
            && g.drop.is_none()
            && let Some(keys) = &mut g.keys
        {
            keys.let_keys_go();
        }
        sent
    }

    fn move_drag(
        &mut self,
        to: (f64, f64),
        button: Button,
        flags: CGEventFlags,
        allowed: &dyn Fn() -> bool,
    ) -> bool {
        let Some(from) = self.posted.as_ref().map(|g| g.at) else {
            return false;
        };
        let Some(g) = &self.posted else { return false };
        if let Some(ended) = g.carried {
            return ended != Carried::Unkept;
        }
        let first = !g.moved;
        let (target, group) = (g.target, g.group);
        if !crate::mac::app_turn::take_while(target.pid, What::Pointer, allowed) {
            return false;
        }
        let mut sent = false;
        // AppKit starts a resize, or a drag in an app, once the pointer
        // has gone 3 to 5 points from the press, and loses a move that jumps
        // past that at once. A hand's first moves are a point or so each: so
        // are these, up to 8 points, before the agent's move.
        if first {
            let kept = KeptKeys::during_drag_of(target.pid);
            if let Some(g) = &mut self.posted {
                g.before = Some(Before::now());
                let Ok(keys) = kept else {
                    g.carried = Some(Carried::Unkept);
                    return false;
                };
                g.keys = keys;
            }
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
                if !self.post_drag(step, (target, group), button, flags, allowed) {
                    return sent;
                }
                sent = true;
                let pause = Duration::from_millis(16);
                if self.pause_in_drag(pause, to, (button, flags), allowed) {
                    return true;
                }
            }
            // The resize takes a moment to start: a move sent sooner is lost.
            let pause = Duration::from_millis(100);
            if self.pause_in_drag(pause, to, (button, flags), allowed) {
                return true;
            }
        } else if !self.keep_keys() {
            return false;
        }
        sent |= self.post_drag(to, (target, group), button, flags, allowed);
        // A session this move opens has the user's keyboard until it ends.
        if self
            .posted
            .as_ref()
            .is_some_and(|g| g.drop.is_none() && g.keys.is_some())
        {
            self.pause_in_drag(Duration::from_millis(60), to, (button, flags), allowed);
        }
        sent
    }

    /// One move of the held button, and where the gesture then is.
    pub(super) fn post_drag(
        &mut self,
        at: (f64, f64),
        (target, group): (WindowTarget, i64),
        button: Button,
        flags: CGEventFlags,
        allowed: &dyn Fn() -> bool,
    ) -> bool {
        if !allowed() {
            return false;
        }
        let Some(event) = self.mouse_event(button.dragged(), at, target, button, 1, group, flags)
        else {
            return false;
        };
        if !post_now_if(&event, target.pid, false, allowed) {
            return false;
        }
        if let Some(g) = &mut self.posted {
            g.at = at;
            g.moved = true;
        }
        if let Some(hover) = &mut self.hover {
            hover.at = at;
        }
        self.keep_active(target.pid);
        true
    }

    pub(super) fn mouse_up(
        &mut self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
    ) -> bool {
        self.mouse_up_while(at, button, clicks, flags, &|| true)
    }

    /// Release `from` a drag's source at its target `to`. Where it let go
    /// instead when the user took over before the release went out.
    pub(super) fn drop_at(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        flags: CGEventFlags,
        allowed: &dyn Fn() -> bool,
    ) -> Option<(f64, f64)> {
        if self.mouse_up_while(to, Button::Left, 1, flags, allowed) || self.posted.is_none() {
            return None;
        }
        let at = short_of(from, to, to);
        self.mouse_up(at, Button::Left, 1, flags);
        Some(at)
    }

    /// The release is still owed when `allowed` held it back.
    fn mouse_up_while(
        &mut self,
        at: (f64, f64),
        button: Button,
        clicks: i64,
        flags: CGEventFlags,
        allowed: &dyn Fn() -> bool,
    ) -> bool {
        let Some(g) = &self.posted else { return false };
        let pid = g.target.pid;
        let event = self.mouse_event(button.up(), at, g.target, button, clicks, g.group, flags);
        let retryable = g.press.split();
        let held_back = std::cell::Cell::new(false);
        let sent = release_button(&mut self.posted, |press| {
            let Some(event) = event else { return false };
            deliver_if(&event, press.target.pid, false, || {
                held_back.set(!allowed());
                !held_back.get()
            })
        });
        if !sent && held_back.get() {
            return false;
        }
        if sent {
            self.keep_active(pid);
        }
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

    /// The window that got the move.
    pub(super) fn mouse_moved(
        &mut self,
        to: (f64, f64),
        flags: CGEventFlags,
        source: PointerSource<'_>,
    ) -> Option<WindowTarget> {
        if self.posted.is_some() {
            return None;
        }
        let hit = self.hit(to, false)?;
        let event = self.mouse_event(
            CGEventType::MouseMoved,
            to,
            hit.target,
            Button::Left,
            0,
            0,
            flags,
        )?;
        if !deliver_if(&event, hit.target.pid, false, || source.allowed()) {
            return None;
        }
        self.keep_active(hit.target.pid);
        Some(hit.target)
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
            let stopped = || !source.allowed();
            let stops = Stops::flag(&stopped);
            let wakes = hit.needs_wake(&self.pressed_panels);
            let _ = self.reach(hit.target, hit.host, wakes, TakenBy::Agent, stops);
        } else {
            self.keep_active(hit.target.pid);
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
