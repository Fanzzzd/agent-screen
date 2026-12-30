mod element;

use super::{
    LoanAuth, Reporting, check_containment, held_element, resolve_user_display_target, unfit,
};
use crate::mac::real_input::{self, Outcome};
use crate::mac::{ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::direct_input::{
    EndpointPids, Lift, LiveObservation, TargetExpectation, verify_execution,
};
use agent_screen_model::input_queue::{Direct, DirectAction, HeldElement};
use agent_screen_model::{real_click, real_drag};
use element::execute_direct_element;
use std::cell::Cell;

fn observe_direct(
    display: DisplayId,
    area: Rect,
    point: Option<(f64, f64)>,
    to_point: Option<(f64, f64)>,
    target_window: Option<WindowTarget>,
    need_focus: bool,
) -> LiveObservation {
    let me = crate::num::own_pid();
    let (screen_locked, system_prompt, mut secure_input) = crate::mac::activity::live_guards();
    let front_pid = crate::mac::app::frontmost_pid();
    // A focused password field counts as Secure Input for keyboard steps:
    // web password fields don't always turn macOS Secure Input on.
    if need_focus && !secure_input {
        secure_input = front_pid.is_some_and(ax::focused_secure_field);
    }
    let front_self_ui = front_pid == Some(me);
    let front_protected = front_pid.is_some_and(crate::autonomy::is_protected_pid_raw);
    let hit_at = |at: (f64, f64)| {
        let hit = cg::user_display_hit_at(at);
        let window = hit.as_ref().map(|hit| hit.target.window_id);
        match hit {
            Some(hit) if hit.owner_known => {
                let (pids, protected) = resolve_user_display_target(at, hit.target);
                (window, Some(pids), protected, hit.is_self_ui, false)
            }
            Some(_) => (window, None, front_protected, front_self_ui, true),
            None => (None, None, false, false, true),
        }
    };
    let (hit_window, hit_pids, hit_protected, hit_self_ui, hit_unverified) =
        if let Some(target) = target_window {
            let on_screen = windows::on_user_display(display)
                .iter()
                .any(|w| w.target == target);
            let pids = on_screen.then_some(EndpointPids::host_only(target.pid));
            (
                on_screen.then_some(target.window_id),
                pids,
                pids.is_some_and(|p| p.involves(crate::autonomy::is_protected_pid_raw)),
                target.pid == me,
                false,
            )
        } else if let Some(at) = point {
            hit_at(at)
        } else {
            (None, None, false, false, false)
        };
    let (_, to_hit_pids, to_hit_protected, to_hit_self_ui, to_hit_unverified) =
        to_point.map_or((None, None, false, false, false), hit_at);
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
        hit_window,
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
    auth: LoanAuth<'_>,
    check: impl FnOnce() -> Option<&'static str>,
) -> bool {
    check_containment(display, area, auth, || {
        if !crate::autonomy::user_displays() {
            return Some("access to the user's screens was turned off");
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
        // Re-verify the access toggle and display geometry after `check()`
        // (which may have performed blocking AX/CG queries).
        if !crate::autonomy::user_displays() {
            return Some("access to the user's screens was turned off");
        }
        if cg::display_bounds(display) != area {
            return Some("the display geometry changed");
        }
        None
    })
    .inspect_err(|why| tracing::warn!("input queue containment: {why}"))
    .is_ok()
}

#[expect(
    clippy::too_many_arguments,
    reason = "pointer step guard checks display, targets, bounds, and cancellation flags"
)]
fn pointer_step(
    display: DisplayId,
    area: Rect,
    expected_area: Rect,
    point: (f64, f64),
    expect_pids: Option<EndpointPids>,
    expect_window: Option<u32>,
    user_allowed: bool,
    auth: LoanAuth<'_>,
) -> Option<Pressed> {
    let mut under = None;
    direct_containment_ok(display, area, user_allowed, auth, || {
        let live = observe_direct(display, area, Some(point), None, None, false);
        if let Err(why) = verify_execution(
            expected_area,
            TargetExpectation::Pointer { point, expect_pids },
            &live,
            lift(user_allowed),
        ) {
            return Some(why);
        }
        if expect_window.is_some()
            && (live.hit_window != expect_window || live.hit_unverified || live.hit_self_ui)
        {
            return Some("another window now covers the element");
        }
        under = Some(Pressed::by(&live, user_allowed));
        None
    })
    .then_some(under)
    .flatten()
}

/// What a press on a User Display goes down on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Pressed {
    window: Option<u32>,
    pids: Option<EndpointPids>,
    user_allowed: bool,
}

impl Pressed {
    fn by(live: &LiveObservation, user_allowed: bool) -> Self {
        Self {
            window: live.hit_window,
            pids: live.hit_pids,
            user_allowed,
        }
    }

    /// Its app, if input may reach it now.
    fn app(&self) -> Option<i32> {
        let pids = self.pids?;
        let allowed = crate::autonomy::unrestricted()
            || self.user_allowed
            || !pids.involves(crate::autonomy::is_protected_pid_raw);
        allowed.then_some(pids.host)
    }

    /// Where a click that has to stop lets go, from the screen as it is now:
    /// never over Agent Screen or an unapproved Protected App, unless the
    /// mode has no restrictions.
    fn release_point(&self, held: real_drag::Held) -> Option<(f64, f64)> {
        let over = cg::user_display_hit_at(held.at).map(|hit| {
            let clear = crate::autonomy::unrestricted() || {
                let (pids, protected) = resolve_user_display_target(held.at, hit.target);
                let approved = self.user_allowed && Some(pids) == self.pids;
                hit.owner_known && !hit.is_self_ui && (approved || !protected)
            };
            (hit.target.window_id, clear)
        });
        self.lets_go(held, over)
    }

    /// At its own point while the loan holds the pointer, else where the user
    /// took it, on the window it pressed. `over` is the window there and
    /// whether a button may go up over it.
    fn lets_go(&self, held: real_drag::Held, over: Option<(u32, bool)>) -> Option<(f64, f64)> {
        let same = over.map(|(window, _)| window) == self.window;
        let clear = over.is_none_or(|(_, clear)| clear);
        ((held.may_move || same) && clear).then_some(held.at)
    }
}

/// What a click's presses went down on: what the look right before each saw,
/// which another window of the same app can have changed since the last.
#[derive(Default)]
struct Presses {
    seen: Cell<Option<Pressed>>,
    last: Cell<Option<Pressed>>,
}

impl Presses {
    fn look(&self, under: Option<Pressed>) -> bool {
        self.seen.set(under);
        under.is_some()
    }

    /// The button goes down now. True for the first press.
    fn press(&self) -> bool {
        self.last.replace(self.seen.get()).is_none()
    }
}

/// Click what `step` finds at `at` before each event. `pressing` gets the
/// window of the first press right before it.
fn click_seen(
    at: (f64, f64),
    click: real_click::Click,
    flags: u64,
    auth: LoanAuth<'_>,
    step: impl Fn() -> Option<Pressed>,
    pressing: impl Fn(Option<u32>),
) -> Outcome {
    let presses = Presses::default();
    let last = || presses.last.get();
    real_input::direct_click(
        at,
        click,
        objc2_core_graphics::CGEventFlags(flags),
        auth,
        || presses.look(step()),
        || {
            if presses.press() {
                pressing(last().and_then(|on| on.window));
            }
        },
        |held| last()?.release_point(held),
        || last()?.app(),
    )
}

#[test]
fn a_stopped_click_goes_by_the_window_its_own_press_hit() {
    let on = |window| {
        Some(Pressed {
            window: Some(window),
            pids: Some(EndpointPids::host_only(42)),
            user_allowed: false,
        })
    };
    let presses = Presses::default();
    // Another window of the app comes up while the pointer rests there.
    assert!(presses.look(on(7)));
    assert!(presses.look(on(8)));
    assert!(presses.press());
    assert_eq!(presses.last.get(), on(8));
    // The look before the button goes up is no press, nor is one that failed.
    assert!(presses.look(on(9)));
    assert!(!presses.look(None));
    assert_eq!(presses.last.get(), on(8));
    // The second press of a double click.
    assert!(presses.look(on(9)));
    assert!(!presses.press());
    assert_eq!(presses.last.get(), on(9));
}

#[test]
fn a_stopped_click_lets_go_only_on_what_it_pressed() {
    let pressed = Pressed {
        window: Some(7),
        pids: None,
        user_allowed: false,
    };
    let at = (3.0, 4.0);
    let up = |may_move, over| pressed.lets_go(real_drag::Held { at, may_move }, over);
    for may_move in [true, false] {
        assert_eq!(up(may_move, Some((7, true))), Some(at));
        assert_eq!(up(may_move, Some((7, false))), None);
    }
    // The user took the pointer to another window, or off every window.
    assert_eq!(up(false, Some((8, true))), None);
    assert_eq!(up(false, None), None);
    assert_eq!(up(true, Some((8, true))), Some(at));
}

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

    fn abort_spot(&self, p: (f64, f64), from: (f64, f64)) -> Option<real_drag::Spot> {
        if p == self.at {
            return None;
        }
        // Re-sample the live destination window on every check so a
        // window moving onto `p` during the scan can never pass.
        let live_hit = cg::user_display_hit_at(self.at);
        let live_window = live_hit
            .as_ref()
            .filter(|h| h.owner_known && !h.is_self_ui)
            .map(|h| h.target.window_id);
        let to_desktop = self.desktop || live_hit.is_none();
        let is_destination_window = |wid: u32| self.window == Some(wid) || live_window == Some(wid);
        let empty = match cg::user_display_hit_at(p) {
            Some(hit) => {
                if hit.is_self_ui || !hit.owner_known || is_destination_window(hit.target.window_id)
                {
                    return None;
                }
                let (_, protected) = resolve_user_display_target(p, hit.target);
                if protected {
                    return None;
                }
                false
            }
            None if to_desktop => return None,
            None => true,
        };
        Some(real_drag::Spot {
            source: p == from,
            drop: false,
            empty,
        })
    }

    fn find_abort_point(
        &self,
        display: DisplayId,
        from: (f64, f64),
        held: real_drag::Held,
    ) -> Option<(f64, f64)> {
        real_drag::release_point(abort_area(display)?, (from, self.at), held, |p| {
            self.abort_spot(p, from)
        })
    }
}

fn abort_area(display: DisplayId) -> Option<Rect> {
    target_bounds(display, &cg::physical_displays(), cg::display_bounds)
}

fn target_bounds(
    display: DisplayId,
    physical: &[DisplayId],
    bounds: impl FnOnce(DisplayId) -> Rect,
) -> Option<Rect> {
    physical.contains(&display).then(|| bounds(display))
}

#[test]
fn abort_uses_only_the_live_target_in_the_physical_display_list() {
    let (target, other, closet) = (1, 2, 3);
    let physical = [other, target];
    let area = Rect::new(-800.0, 0.0, 800.0, 600.0);
    assert_eq!(
        target_bounds(target, &physical, |id| {
            assert_eq!(id, target);
            area
        }),
        Some(area)
    );
    for (id, displays) in [
        (target, &[][..]),
        (target, &[other][..]),
        (closet, &physical[..]),
    ] {
        assert_eq!(target_bounds(id, displays, |_| area), None);
    }
}

struct Run<'a> {
    display: DisplayId,
    area: Rect,
    direct_area: Rect,
    target_pids: Option<EndpointPids>,
    to_pids: Option<EndpointPids>,
    auth: LoanAuth<'a>,
    user_allowed: bool,
    report: &'a Reporting,
}

impl Run<'_> {
    fn contained(&self, check: impl FnOnce() -> Option<&'static str>) -> bool {
        direct_containment_ok(self.display, self.area, self.user_allowed, self.auth, check)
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

    fn refusal(&self, expectation: TargetExpectation, live: &LiveObservation) -> Option<Outcome> {
        verify_execution(self.direct_area, expectation, live, lift(self.user_allowed))
            .err()
            .map(Outcome::Refused)
    }

    fn pointer(
        &self,
        at: (f64, f64),
        act: impl FnOnce(&dyn Fn() -> Option<Pressed>) -> Outcome,
    ) -> Outcome {
        let live = self.observe(Some(at), None, None, false);
        let expectation = TargetExpectation::Pointer {
            point: at,
            expect_pids: self.target_pids,
        };
        if let Some(refused) = self.refusal(expectation, &live) {
            return refused;
        }
        act(&|| {
            pointer_step(
                self.display,
                self.area,
                self.direct_area,
                at,
                self.target_pids,
                None,
                self.user_allowed,
                self.auth,
            )
        })
    }

    fn click(&self, at: (f64, f64), click: real_click::Click, flags: u64) -> Outcome {
        self.pointer(at, |step| {
            click_seen(at, click, flags, self.auth, step, |on| {
                self.report.lands(on);
            })
        })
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

    fn drag_step_ok(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        pt: (f64, f64),
        phase: real_input::DragPhase,
        source: &Cell<Option<Pressed>>,
    ) -> bool {
        self.contained(|| match phase {
            real_input::DragPhase::Start => {
                let live = self.observe(Some(from), Some(to), None, false);
                source.set(Some(Pressed::by(&live, self.user_allowed)));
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
        // The look before the press is the last one to set it.
        let source = Cell::new(None::<Pressed>);
        let destination = Destination::new(to);
        real_input::direct_drag(
            from,
            to,
            button,
            objc2_core_graphics::CGEventFlags(flags),
            self.auth,
            |pt, phase| self.drag_step_ok(from, to, pt, phase, &source),
            || source.get()?.app(),
            |held| destination.find_abort_point(self.display, from, held),
            |p| {
                destination.abort_spot(p, from).is_some()
                    && abort_area(self.display).is_some_and(|area| area.contains(p))
            },
        )
    }

    fn element(
        &self,
        held: &HeldElement,
        window: WindowTarget,
        action: &str,
        value: Option<&str>,
    ) -> Outcome {
        let named = held_element(held).delivering();
        let secure_field = ax::is_secure_field(named.element());
        let expectation = || TargetExpectation::Element {
            expect_pid: window.pid,
            secure_field,
        };
        let live = self.observe(None, None, Some(window), false);
        if let Some(refused) = self.refusal(expectation(), &live) {
            return refused;
        }
        if !self.contained(|| None) || real_input::touched() {
            return element::aborted();
        }
        match named.look(None) {
            Ok(now) => self.report.element(action, &now),
            Err(why) => return Outcome::Refused(unfit(why)),
        }
        // Re-verify live guards and cancellation right after blocking AX
        // verification and immediately before mutating UI state.
        let live_now = self.observe(None, None, Some(window), false);
        if let Some(refused) = self.refusal(expectation(), &live_now) {
            return refused;
        }
        if !self.contained(|| None) || real_input::touched() {
            return element::aborted();
        }
        let outcome = execute_direct_element(
            self.display,
            self.area,
            self.direct_area,
            window,
            &named,
            action,
            value,
            secure_field,
            self.user_allowed,
            self.auth,
            self.report,
        );
        self.report
            .finish(action, window, &outcome, || named.edited());
        outcome
    }
}

pub(super) fn execute_direct(
    display: DisplayId,
    area: Rect,
    direct: Direct,
    auth: LoanAuth<'_>,
    user_allowed: bool,
    report: &Reporting,
) -> Outcome {
    let run = Run {
        display,
        area,
        direct_area: direct.area,
        target_pids: direct.target_pids,
        to_pids: direct.to_pids,
        auth,
        user_allowed,
        report,
    };
    match direct.action {
        DirectAction::Click { at, click, flags } => run.click(at, click, flags),
        DirectAction::Move { at, flags } => run.pointer(at, |step| {
            let step = || step().is_some();
            real_input::direct_move(at, objc2_core_graphics::CGEventFlags(flags), auth, step)
        }),
        DirectAction::Drag {
            from,
            to,
            button,
            flags,
        } => run.drag(from, to, button, flags),
        DirectAction::Scroll { at, delta, flags } => run.pointer(at, |step| {
            real_input::direct_scroll(
                at,
                delta,
                objc2_core_graphics::CGEventFlags(flags),
                auth,
                || step().is_some(),
            )
        }),
        DirectAction::Type { text } => {
            run.keyboard(|step| real_input::direct_type(&text, auth, step))
        }
        DirectAction::Key { chords, .. } => {
            run.keyboard(|step| real_input::direct_key(&chords, auth, step))
        }
        DirectAction::HoldKey {
            chord, duration_ms, ..
        } => run.keyboard(|step| real_input::direct_hold_key(chord, duration_ms, auth, step)),
        DirectAction::Element {
            held,
            window,
            action,
            value,
            ..
        } => run.element(&held, window, &action, value.as_deref()),
    }
}
