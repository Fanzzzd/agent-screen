mod element;

use super::{containment_ok, resolve_user_display_target, take_direct_element};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::direct_input::{
    EndpointPids, Lift, LiveObservation, TargetExpectation, verify_execution,
};
use agent_screen_model::input_queue::{Direct, DirectAction};
use agent_screen_model::real_click;
use element::execute_direct_element;
use std::sync::atomic::{AtomicBool, Ordering};

fn observe_direct(
    display: DisplayId,
    area: Rect,
    point: Option<(f64, f64)>,
    to_point: Option<(f64, f64)>,
    target_window: Option<WindowTarget>,
    need_focus: bool,
) -> LiveObservation {
    let me = i32::try_from(std::process::id()).unwrap_or(i32::MAX);
    let (screen_locked, system_prompt, mut secure_input) = crate::mac::activity::live_guards();
    let front_pid = crate::mac::app::frontmost_pid();
    // A focused password field counts as Secure Input for keyboard steps:
    // web password fields don't always turn macOS Secure Input on.
    if need_focus && !secure_input {
        secure_input = front_pid.is_some_and(ax::focused_secure_field);
    }
    let front_self_ui = front_pid == Some(me);
    let front_protected = front_pid.is_some_and(crate::autonomy::is_protected_pid_raw);
    let (hit_pids, hit_protected, hit_self_ui, hit_unverified) = if let Some(target) = target_window
    {
        let on_screen = windows::on_user_display(display)
            .iter()
            .any(|w| w.target == target);
        let pids = on_screen.then_some(EndpointPids::host_only(target.pid));
        (
            pids,
            pids.is_some_and(|p| p.involves(crate::autonomy::is_protected_pid_raw)),
            target.pid == me,
            false,
        )
    } else if let Some(at) = point {
        match cg::user_display_hit_at(at) {
            Some(hit) if hit.owner_known => {
                let (pids, protected) = resolve_user_display_target(at, hit.target);
                (Some(pids), protected, hit.is_self_ui, false)
            }
            Some(_) => (None, front_protected, front_self_ui, true),
            None => (None, false, false, true),
        }
    } else {
        (None, false, false, false)
    };
    let (to_hit_pids, to_hit_protected, to_hit_self_ui, to_hit_unverified) = match to_point {
        Some(at) => match cg::user_display_hit_at(at) {
            Some(hit) if hit.owner_known => {
                let (pids, protected) = resolve_user_display_target(at, hit.target);
                (Some(pids), protected, hit.is_self_ui, false)
            }
            Some(_) => (None, front_protected, front_self_ui, true),
            None => (None, false, false, true),
        },
        None => (None, false, false, false),
    };
    // Require a confirmed AX focused window ID whose geometry belongs to this
    // User Display under the canonical arrangement rule (never guess from
    // window stacking order or pass on a 1-pixel edge overlap). Only queried
    // for keyboard input so pointer/element guards never block on foreground
    // app AX IPC.
    let focused_on_display = if need_focus {
        front_pid
            .and_then(ax::focused_window_id)
            .and_then(cg::window_bounds)
            .is_some_and(|bounds| {
                let others: Vec<Rect> = cg::active_displays()
                    .into_iter()
                    .filter(|&d| d != display)
                    .map(cg::display_bounds)
                    .collect();
                agent_screen_model::arrangement::window_belongs_to_area(&bounds, &area, &others)
            })
    } else {
        false
    };
    LiveObservation {
        area,
        hit_pids,
        hit_protected,
        hit_self_ui,
        hit_unverified,
        to_hit_pids,
        to_hit_protected,
        to_hit_self_ui,
        to_hit_unverified,
        front_pid,
        front_protected,
        front_self_ui,
        focused_on_display,
        screen_locked,
        system_prompt,
        secure_input,
    }
}

/// What lifts the blocks for this loan now: No restrictions is read live,
/// so turning it off stops the next step.
fn lift(user_allowed: bool) -> Lift {
    Lift {
        unrestricted: crate::autonomy::unrestricted(),
        user_allowed,
    }
}

fn direct_containment_ok(
    display: DisplayId,
    area: Rect,
    user_allowed: bool,
    ok: &AtomicBool,
    check: impl FnOnce() -> Option<&'static str>,
) -> bool {
    let check_live = || {
        if !ok.load(Ordering::SeqCst) {
            return Some("the loan was cancelled");
        }
        if !crate::autonomy::user_displays() {
            return Some("access to the user's screens was turned off");
        }
        if cg::display_bounds(display) != area {
            return Some("the display geometry changed");
        }
        None
    };
    containment_ok(display, area, ok, || {
        if let Some(why) = check_live() {
            return Some(why);
        }
        let (locked, prompt, secure) = crate::mac::activity::live_guards();
        if locked {
            return Some("the Mac's screen is locked");
        }
        let lift = lift(user_allowed);
        if prompt && !lift.unrestricted && !lift.user_allowed {
            return Some("a macOS system prompt is on screen");
        }
        if secure && !lift.unrestricted {
            return Some("Secure Input is active");
        }
        if let Some(why) = check() {
            return Some(why);
        }
        // Re-verify cancellation, access toggle, and display geometry after
        // `check()` (which may have performed blocking AX/CG queries).
        check_live()
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "pointer step guard checks display, targets, bounds, and cancellation flags"
)]
fn pointer_step_ok(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    point: (f64, f64),
    expect_pids: Option<EndpointPids>,
    expect_window: Option<u32>,
    user_allowed: bool,
    ok: &AtomicBool,
) -> bool {
    direct_containment_ok(display, area, user_allowed, ok, || {
        let live = observe_direct(display, area, Some(point), None, None, false);
        if let Err(why) = verify_execution(
            expected_area,
            TargetExpectation::Pointer { point, expect_pids },
            &live,
            lift(user_allowed),
        ) {
            return Some(why);
        }
        if let Some(wid) = expect_window {
            let matches_window = cg::user_display_hit_at(point)
                .is_some_and(|h| h.owner_known && !h.is_self_ui && h.target.window_id == wid);
            if !matches_window {
                return Some("another window now covers the element");
            }
        }
        None
    })
}

/// Where a drag ends: the window or desktop under the drop when it was
/// verified, which a release must still match.
#[derive(Clone, Copy)]
struct Destination {
    at: (f64, f64),
    window: Option<u32>,
    desktop: bool,
}

impl Destination {
    fn new(at: (f64, f64)) -> Self {
        let hit = cg::user_display_hit_at(at);
        Self {
            at,
            window: hit
                .as_ref()
                .filter(|h| h.owner_known && !h.is_self_ui)
                .map(|h| h.target.window_id),
            desktop: hit.is_none(),
        }
    }

    /// Whether letting go at `p` drops nothing on the destination and
    /// nothing protected.
    fn is_safe_abort_point(&self, p: (f64, f64)) -> bool {
        // Re-sample the live destination window on every check so a
        // window moving onto `p` during the scan can never pass.
        let live_hit = cg::user_display_hit_at(self.at);
        let live_window = live_hit
            .as_ref()
            .filter(|h| h.owner_known && !h.is_self_ui)
            .map(|h| h.target.window_id);
        let to_desktop = self.desktop || live_hit.is_none();
        let is_destination_window = |wid: u32| self.window == Some(wid) || live_window == Some(wid);
        match cg::user_display_hit_at(p) {
            Some(hit) => {
                if hit.is_self_ui || !hit.owner_known || is_destination_window(hit.target.window_id)
                {
                    return false;
                }
                let (_, protected) = resolve_user_display_target(p, hit.target);
                !protected
            }
            None => !to_desktop,
        }
    }

    /// The first safe point of a 5x5 grid over `rect`. Two passes: first an
    /// empty desktop point (a fast CG-only check), then the first verified
    /// non-destination unprotected point, without caching a stale candidate
    /// across subsequent hit tests.
    fn scan_rect(&self, rect: Rect) -> Option<(f64, f64)> {
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return None;
        }
        let grid = || {
            (0..25).map(move |i| {
                let fx = (f64::from(i % 5) + 0.5) / 5.0;
                let fy = (f64::from(i / 5) + 0.5) / 5.0;
                (rect.x + rect.width * fx, rect.y + rect.height * fy)
            })
        };
        if !self.desktop && cg::user_display_hit_at(self.at).is_some() {
            let empty = grid().find(|&p| {
                p != self.at && cg::user_display_hit_at(p).is_none() && self.is_safe_abort_point(p)
            });
            if empty.is_some() {
                return empty;
            }
        }
        grid().find(|&p| p != self.at && self.is_safe_abort_point(p))
    }

    /// Where to put a pointer down that a failed drag must release: the
    /// start, else where it is now, else a safe point on any display.
    fn find_abort_point(
        &self,
        display: DisplayId,
        area: Rect,
        from: (f64, f64),
        current_at: (f64, f64),
    ) -> Option<(f64, f64)> {
        let live_area = cg::display_bounds(display);
        let search_area = if live_area.width > 0.0 && live_area.height > 0.0 {
            live_area
        } else {
            area
        };
        if search_area.contains(from) && self.is_safe_abort_point(from) {
            return Some(from);
        }
        if current_at != self.at
            && search_area.contains(current_at)
            && self.is_safe_abort_point(current_at)
        {
            return Some(current_at);
        }
        if let Some(p) = self.scan_rect(search_area) {
            return Some(p);
        }
        cg::active_displays()
            .into_iter()
            .filter(|&d| d != display)
            .find_map(|other| self.scan_rect(cg::display_bounds(other)))
    }
}

/// One direct action's loan: where it runs and what its request approved.
struct Run<'a> {
    display: DisplayId,
    area: Rect,
    direct_area: Rect,
    target_pids: Option<EndpointPids>,
    to_pids: Option<EndpointPids>,
    ok: &'a AtomicBool,
    user_allowed: bool,
}

impl Run<'_> {
    fn contained(&self, check: impl FnOnce() -> Option<&'static str>) -> bool {
        direct_containment_ok(self.display, self.area, self.user_allowed, self.ok, check)
    }

    fn observe(
        &self,
        point: Option<(f64, f64)>,
        to_point: Option<(f64, f64)>,
        target_window: Option<WindowTarget>,
        need_focus: bool,
    ) -> LiveObservation {
        observe_direct(
            self.display,
            self.area,
            point,
            to_point,
            target_window,
            need_focus,
        )
    }

    /// The refusal when `live` doesn't match what the request approved.
    fn refusal(&self, expectation: TargetExpectation, live: &LiveObservation) -> Option<Outcome> {
        verify_execution(self.direct_area, expectation, live, lift(self.user_allowed))
            .err()
            .map(Outcome::Refused)
    }

    fn pointer_step_ok(&self, at: (f64, f64)) -> bool {
        pointer_step_ok(
            self.display,
            self.area,
            self.direct_area,
            at,
            self.target_pids,
            None,
            self.user_allowed,
            self.ok,
        )
    }

    /// A click, move or scroll at `at`: verified first, then rechecked at
    /// every step `act` takes.
    fn pointer(&self, at: (f64, f64), act: impl FnOnce(&dyn Fn() -> bool) -> Outcome) -> Outcome {
        let live = self.observe(Some(at), None, None, false);
        let expectation = TargetExpectation::Pointer {
            point: at,
            expect_pids: self.target_pids,
        };
        if let Some(refused) = self.refusal(expectation, &live) {
            return refused;
        }
        act(&|| self.pointer_step_ok(at))
    }

    fn keyboard_step_ok(&self, expected_front: Option<i32>) -> bool {
        self.contained(|| {
            let live = self.observe(None, None, None, true);
            verify_execution(
                self.direct_area,
                TargetExpectation::Keyboard {
                    expect_pid: expected_front,
                },
                &live,
                lift(self.user_allowed),
            )
            .err()
        }) && !real_input::touched()
    }

    /// Typing or keys: verified against the app in front, then rechecked at
    /// every step `act` takes.
    fn keyboard(&self, act: impl FnOnce(&dyn Fn() -> bool) -> Outcome) -> Outcome {
        let target_pid = self.target_pids.map(|p| p.host);
        let live = self.observe(None, None, None, true);
        let expectation = TargetExpectation::Keyboard {
            expect_pid: target_pid,
        };
        if let Some(refused) = self.refusal(expectation, &live) {
            return refused;
        }
        let verified_front = target_pid.or(live.front_pid);
        act(&|| self.keyboard_step_ok(verified_front))
    }

    /// Whether a drag's pointer at `pt` still matches what the request
    /// approved, for the phase it is in.
    fn drag_step_ok(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        pt: (f64, f64),
        phase: real_input::DragPhase,
    ) -> bool {
        self.contained(|| match phase {
            real_input::DragPhase::Start => {
                let live = self.observe(Some(from), Some(to), None, false);
                let expectation = TargetExpectation::Drag {
                    from,
                    to,
                    expect_pids: self.target_pids,
                    expect_to_pids: self.to_pids,
                };
                verify_execution(
                    self.direct_area,
                    expectation,
                    &live,
                    lift(self.user_allowed),
                )
                .err()
            }
            real_input::DragPhase::Step => {
                let live = self.observe(Some(pt), None, None, false);
                let pid_allowed = live.hit_pids.is_some()
                    && (live.hit_pids == self.target_pids || live.hit_pids == self.to_pids);
                let step_lift = Lift {
                    unrestricted: crate::autonomy::unrestricted(),
                    user_allowed: self.user_allowed && pid_allowed,
                };
                let expect_pids = if pid_allowed { live.hit_pids } else { None };
                verify_execution(
                    self.direct_area,
                    TargetExpectation::Pointer {
                        point: pt,
                        expect_pids,
                    },
                    &live,
                    step_lift,
                )
                .err()
            }
            real_input::DragPhase::Release => {
                let live = self.observe(Some(pt), None, None, false);
                // At the destination release point, require the exact
                // approved destination host + hosted pair (`to_pids`),
                // never accepting a swapped host sharing the same hosted
                // PID or `target_pids`.
                let pid_allowed = self.to_pids.is_some() && live.hit_pids == self.to_pids;
                let step_lift = Lift {
                    unrestricted: crate::autonomy::unrestricted(),
                    user_allowed: self.user_allowed && pid_allowed,
                };
                verify_execution(
                    self.direct_area,
                    TargetExpectation::Pointer {
                        point: pt,
                        expect_pids: self.to_pids,
                    },
                    &live,
                    step_lift,
                )
                .err()
            }
        })
    }

    /// Whether the app the drag starts in may be dragged from.
    fn source_allowed(&self, source_pid: Option<i32>, source_pids: Option<EndpointPids>) -> bool {
        let Some(src_pid) = source_pid else {
            return false;
        };
        if crate::autonomy::unrestricted() {
            return true;
        }
        let approved_src = self.user_allowed && source_pids.is_some_and(|p| p.host == src_pid);
        let src_protected = source_pids.map_or_else(
            || crate::autonomy::is_protected_pid_raw(src_pid),
            |p| p.involves(crate::autonomy::is_protected_pid_raw),
        );
        approved_src || !src_protected
    }

    fn drag(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        button: real_click::Button,
        flags: u64,
    ) -> Outcome {
        let live = self.observe(Some(from), Some(to), None, false);
        let expectation = TargetExpectation::Drag {
            from,
            to,
            expect_pids: self.target_pids,
            expect_to_pids: self.to_pids,
        };
        if let Some(refused) = self.refusal(expectation, &live) {
            return refused;
        }
        let source_pid = self
            .target_pids
            .map(|p| p.host)
            .or_else(|| live.hit_pids.map(|p| p.host));
        let source_pids = self.target_pids.or(live.hit_pids);
        let destination = Destination::new(to);
        real_input::direct_drag(
            from,
            to,
            button,
            objc2_core_graphics::CGEventFlags(flags),
            source_pid,
            |pt, phase| self.drag_step_ok(from, to, pt, phase),
            || self.source_allowed(source_pid, source_pids),
            |current_at| destination.find_abort_point(self.display, self.area, from, current_at),
            |p| destination.is_safe_abort_point(p),
        )
    }

    fn element(
        &self,
        token: u64,
        window: WindowTarget,
        action: &str,
        value: Option<&str>,
    ) -> Outcome {
        let Some(elem) = take_direct_element(token) else {
            return Outcome::Refused(
                "the element reference expired while waiting; call get_window_state again",
            );
        };
        let secure_field = ax::is_secure_field(elem.get());
        let expectation = || TargetExpectation::Element {
            expect_pid: window.pid,
            secure_field,
        };
        let live = self.observe(None, None, Some(window), false);
        if let Some(refused) = self.refusal(expectation(), &live) {
            return refused;
        }
        if !self.contained(|| None) || real_input::touched() {
            return Outcome::Stopped("the user took the mouse or keyboard back");
        }
        if ax::belongs(elem.get(), window, true) != Some(true) {
            return Outcome::Refused(
                "the element is no longer in this window; call get_window_state again",
            );
        }
        // Re-verify live guards and cancellation right after blocking AX
        // verification and immediately before mutating UI state.
        let live_now = self.observe(None, None, Some(window), false);
        if let Some(refused) = self.refusal(expectation(), &live_now) {
            return refused;
        }
        if !self.contained(|| None) || real_input::touched() {
            return Outcome::Stopped("the user took the mouse or keyboard back");
        }
        execute_direct_element(
            self.display,
            self.area,
            self.direct_area,
            window,
            elem.get(),
            action,
            value,
            secure_field,
            self.user_allowed,
            self.ok,
        )
    }
}

pub(super) fn execute_direct(
    display: DisplayId,
    area: Rect,
    direct: Direct,
    ok: &AtomicBool,
    user_allowed: bool,
) -> Outcome {
    let run = Run {
        display,
        area,
        direct_area: direct.area,
        target_pids: direct.target_pids,
        to_pids: direct.to_pids,
        ok,
        user_allowed,
    };
    match direct.action {
        DirectAction::Click { at, click, flags } => run.pointer(at, |step| {
            real_input::direct_click(at, click, objc2_core_graphics::CGEventFlags(flags), step)
        }),
        DirectAction::Move { at, flags } => run.pointer(at, |step| {
            real_input::direct_move(at, objc2_core_graphics::CGEventFlags(flags), step)
        }),
        DirectAction::Drag {
            from,
            to,
            button,
            flags,
        } => run.drag(from, to, button, flags),
        DirectAction::Scroll { at, delta, flags } => run.pointer(at, |step| {
            real_input::direct_scroll(at, delta, objc2_core_graphics::CGEventFlags(flags), step)
        }),
        DirectAction::Type { text } => run.keyboard(|step| real_input::direct_type(&text, step)),
        DirectAction::Key { chords, .. } => {
            run.keyboard(|step| real_input::direct_key(&chords, step))
        }
        DirectAction::HoldKey {
            chord, duration_ms, ..
        } => run.keyboard(|step| real_input::direct_hold_key(chord, duration_ms, step)),
        DirectAction::Element {
            token,
            window,
            action,
            value,
            ..
        } => run.element(token, window, &action, value.as_deref()),
    }
}
