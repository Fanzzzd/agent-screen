use super::buttons::LEFT;
use super::{
    AFTER_RELEASE, HOVER, Outcome, PRESS_HOLD, PostError, Poster, Release, SESSION_WAIT, STEP_GAP,
    begin_poster, secure_blocked, touched,
};
use super::{come_forward, cursor_location};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::menu_press::point_off_menus;
use agent_screen_model::open_menu::Listed;
use agent_screen_model::real_click;
use agent_screen_model::real_click::Event;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventType, CGMouseButton};
use std::thread;
use std::time::Duration;

/// How many drags the system drag pasteboard has carried: a source that
/// starts a system drag session writes its items there first. The loan's
/// thread has no autorelease pool of its own, so the read gets one.
fn drag_board() -> isize {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: `NSPasteboardNameDrag` is AppKit's constant name for the drag pasteboard, and the lookup is thread-safe; the pasteboard is retained.
        unsafe {
            objc2_app_kit::NSPasteboard::pasteboardWithName(objc2_app_kit::NSPasteboardNameDrag)
        }
        .changeCount()
    })
}

/// One move of a drag, checked and posted. A display change between the two
/// only stops this event: `check` waits for the glow and reads everything
/// again before the move is tried anew.
fn checked_move(
    check: impl Fn() -> Result<(), &'static str>,
    post: impl Fn() -> Result<(), PostError>,
    goes_on: impl Fn() -> bool,
) -> Result<(), &'static str> {
    loop {
        check()?;
        match post() {
            Err(PostError::Cancelled) if goes_on() => {}
            posted => {
                return posted.map_err(|err| err.reason("a drag event could not be created"));
            }
        }
    }
}

struct Travel {
    stopped: Option<&'static str>,
    at: (f64, f64),
    over: Option<std::time::Instant>,
    session: Option<Duration>,
}

struct Glide<'a, F> {
    poster: &'a Poster<'a>,
    target_pid: i32,
    points: &'a [(f64, f64)],
    drop_frame: Rect,
    /// The drag pasteboard's count before the press, for a drag between windows.
    board: Option<isize>,
    /// The move after which a drag between windows waits for its session.
    wait_after: Option<usize>,
    began: std::time::Instant,
    pressed: Duration,
    allowed: &'a F,
}

impl<F: Fn((f64, f64)) -> Result<(), &'static str>> Glide<'_, F> {
    fn run(&self, release: &mut Release, from: (f64, f64)) -> Travel {
        let mut over: Option<std::time::Instant> = None;
        let mut session: Option<Duration> = None;
        let mut at = from;
        let mut stopped = None;
        for (i, &next) in self.points.iter().enumerate() {
            if let Err(why) = self.step(next) {
                stopped = Some(why);
                break;
            }
            at = next;
            release.at = at;
            if over.is_none() && self.drop_frame.contains(at) {
                over = Some(std::time::Instant::now());
            }
            thread::sleep(STEP_GAP);
            if session.is_none()
                && let Some(board) = self.board
            {
                // Past the threshold, the rest of the travel waits for the
                // session, which may take the source a moment to start.
                let limit = if self.wait_after == Some(i) {
                    SESSION_WAIT
                } else {
                    Duration::ZERO
                };
                session = self.wait_for_session(board, limit);
            }
        }
        Travel {
            stopped,
            at,
            over,
            session,
        }
    }

    fn step(&self, next: (f64, f64)) -> Result<(), &'static str> {
        checked_move(
            || {
                (self.allowed)(next)?;
                check_front(self.target_pid)
            },
            || self.poster.post_gated(CGEventType::LeftMouseDragged, next),
            || self.poster.gate.goes_on(),
        )
    }

    fn wait_for_session(&self, board: isize, limit: Duration) -> Option<Duration> {
        let waiting = std::time::Instant::now();
        loop {
            if drag_board() != board {
                return Some(self.began.elapsed().saturating_sub(self.pressed));
            }
            if waiting.elapsed() >= limit || touched() {
                return None;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

fn abort_release(
    poster: &Poster<'_>,
    target_pid: i32,
    release: &mut Release,
    from: (f64, f64),
    find_safe_release: &impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_escape: &impl Fn() -> bool,
) {
    super::press_escape(poster, target_pid, can_escape);
    let live_at = if touched() {
        cursor_location().unwrap_or(release.at)
    } else {
        release.at
    };
    if let Some(safe_at) = find_safe_release(live_at) {
        if !touched() && safe_at != release.at {
            let _ = poster.post_abort(CGEventType::LeftMouseDragged, safe_at);
        }
        release.at = safe_at;
        return;
    }
    release.abort_to_source(Some(target_pid), from, can_escape);
    tracing::warn!(
        "input queue: drag abort found no unprotected release point on the Agent Display; avoiding global mouse-up over protected destination"
    );
}

pub(super) fn check_input(containment: Result<(), &'static str>) -> Result<(), &'static str> {
    if let Some(why) = super::interruption() {
        return Err(why);
    }
    containment?;
    if secure_blocked() {
        return Err("Secure Input is active");
    }
    Ok(())
}

pub(super) fn check_front(pid: i32) -> Result<(), &'static str> {
    if crate::mac::app::frontmost_pid() == Some(pid) {
        Ok(())
    } else {
        Err("the foreground app changed")
    }
}

pub(crate) struct Checks<L, V> {
    pub loan: L,
    pub veto: V,
}

impl<L: Fn() -> Result<(), &'static str>, V> Checks<L, V> {
    pub(super) fn loan_ok(&self) -> Result<(), &'static str> {
        check_input((self.loan)())
    }

    pub(super) fn target_ok<A>(&self, at: A) -> Result<(), &'static str>
    where
        V: Fn(A) -> Option<&'static str>,
    {
        check_input((self.loan)().and_then(|()| match (self.veto)(at) {
            Some(why) => Err(why),
            None => Ok(()),
        }))
    }
}

/// Drag from `from` to `to`, global points, with the user's pointer, from
/// `target`'s window to `drop`, framed `drop_frame`, which may be a window
/// of another app. The pointer is over the drop window for
/// `real_drag::OVER_DROP_MS` before the release, so a web page there has
/// heard the drag and answered. The target
/// is checked before every event, with the user's touch: a loan the queue
/// stopped, or a window that left the display, ends it. It gets exactly
/// `from` at the press and exactly `to` at the release. The button goes up
/// before this returns, however it ends.
#[expect(
    clippy::too_many_arguments,
    reason = "real_input::drag takes target, drop, endpoints, and drag gesture callbacks explicitly"
)]
pub(crate) fn drag(
    target: WindowTarget,
    drop: WindowTarget,
    drop_frame: Rect,
    from: (f64, f64),
    to: (f64, f64),
    flags: CGEventFlags,
    gate: crate::mac::armed_hold::LoanGate<'_>,
    guards: &Checks<
        impl Fn() -> Result<(), &'static str>,
        impl Fn((f64, f64)) -> Option<&'static str>,
    >,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
) -> Outcome {
    let (_session, poster) = match begin_poster(Some(target.pid), flags, gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let began = std::time::Instant::now();
    let checks = std::cell::Cell::new((0u32, Duration::ZERO));
    let allowed = |at| {
        let t = std::time::Instant::now();
        let ok = guards.target_ok(at);
        let (n, spent) = checks.get();
        checks.set((n + 1, spent + t.elapsed()));
        ok
    };
    if let Err(why) = allowed(from) {
        return Outcome::Refused(why);
    }
    // A click on an app in the background only brings it forward, and the
    // page never sees the press: the app comes to the front first. The
    // grant's end puts the user's app back.
    if let Err(why) = come_forward(target, || guards.loan_ok(), || allowed(from)) {
        return Outcome::Refused(why);
    }
    let forward = began.elapsed();
    if let Err(err) = poster.post_gated(CGEventType::MouseMoved, from) {
        return err.outcome(false, "the mouse event could not be created");
    }
    thread::sleep(HOVER);
    let Some(up) = poster.event(CGEventType::LeftMouseUp, from) else {
        return Outcome::Refused("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up,
        at: from,
        pressed: false,
        button: LEFT,
    };
    // Only a drag between windows needs a system drag session.
    let between = drop != target;
    let board = between.then(drag_board);
    if let Err(why) = allowed(from).and_then(|()| check_front(target.pid)) {
        return Outcome::Refused(why);
    }
    if let Err(err) = poster.post_gated(CGEventType::LeftMouseDown, from) {
        return err.outcome(false, "the press could not be created");
    }
    release.pressed = true;
    let pressed = began.elapsed();
    thread::sleep(PRESS_HOLD);
    let points = agent_screen_model::real_drag::travel(from, to, drop_frame);
    let wait_after = between
        .then(|| agent_screen_model::real_drag::session_step(from, &points))
        .flatten();
    let glide = Glide {
        poster: &poster,
        target_pid: target.pid,
        points: &points,
        drop_frame,
        board,
        wait_after,
        began,
        pressed,
        allowed: &allowed,
    };
    let Travel {
        mut stopped,
        at,
        over,
        session,
    } = glide.run(&mut release, from);
    let travelled = began.elapsed();
    if stopped.is_none() {
        let so_far = over.map_or(0, crate::num::elapsed_ms);
        let rest = agent_screen_model::real_drag::rest_before_release(so_far);
        thread::sleep(Duration::from_millis(rest));
    }
    if stopped.is_none() {
        stopped = allowed(at).and_then(|()| check_front(target.pid)).err();
    }
    // If the drag aborted, cancel any active drag session with Escape directed
    // ONLY to `target.pid` via `CGEvent::post_to_pid` while `!touched()`,
    // `!secure_blocked()`, and `can_escape()`. Then ALWAYS pick a verified
    // unprotected release point — even if `touched()` fired (the user may have
    // moved the pointer over a Protected App or pressed a key while the pointer
    // sat over a newly protected destination). If the Agent Display is
    // covered by unapproved Protected Apps, deliver the release only directly to
    // `target.pid` when unprotected, or suppress global HID release.
    if stopped.is_some() {
        abort_release(
            &poster,
            target.pid,
            &mut release,
            from,
            &find_safe_release,
            &can_escape,
        );
    }
    std::mem::drop(release);
    let released = began.elapsed();
    let over_ms = over.map_or(0, |t| t.elapsed().as_millis());
    thread::sleep(AFTER_RELEASE);
    let (count, spent) = checks.get();
    let ms = |d: Duration| d.as_millis();
    tracing::info!(
        "input queue: drag of {:.0} pt took {} ms: window forward {} ms, press at {} ms, {} moves until {} ms, release at {} ms after {over_ms} ms over the drop window; {count} checks took {} ms; {}",
        (to.0 - from.0).hypot(to.1 - from.1),
        ms(began.elapsed()),
        ms(forward),
        ms(pressed),
        points.len(),
        ms(travelled),
        ms(released),
        ms(spent),
        match (between, session) {
            (false, _) => "within one window".to_string(),
            (true, Some(after)) => format!("drag session began {} ms after the press", ms(after)),
            (true, None) => "no drag session seen".to_string(),
        }
    );
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

fn abort_click(
    poster: &Poster<'_>,
    pid: i32,
    held: &mut Release,
    (dragged, button): (CGEventType, CGMouseButton),
    find_safe_release: &impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: &impl Fn() -> bool,
) {
    let live_at = if touched() {
        cursor_location().unwrap_or(held.at)
    } else {
        held.at
    };
    if let Some(safe_at) = find_safe_release(live_at) {
        if !touched() && safe_at != held.at {
            let _ = Poster::send_abort(poster.mouse(dragged, safe_at, button, 1));
        }
        held.at = safe_at;
        return;
    }
    if !secure_blocked() && can_post_to_target() {
        crate::mac::ime::note_posted();
        CGEvent::post_to_pid(pid, Some(&held.event));
    }
    held.pressed = false;
    tracing::warn!(
        "input queue: click abort found no safe release point on the Agent Display; avoiding a global mouse-up"
    );
}

/// One complete click at `at`, global points, with the user's pointer
/// (ADR 0013, "Clicks"): the window comes forward as for a drag, the
/// pointer goes to the point, and each press is released before the next.
/// The target is checked before every event, with the user's touch, secure input
/// and the app still in front; `still`, that the element at the point is
/// the one the agent aimed at, once the window is forward. Every button
/// pressed goes up before this returns, however it ends. A press that has
/// to stop goes up where `find_safe_release` says, never over Agent
/// Screen's own windows or a Protected App; with no such point, the
/// release goes to the target's process alone when `can_post_to_target`.
#[expect(
    clippy::too_many_arguments,
    reason = "real_input::click_at takes target, coordinates, flags, and fallback hooks explicitly"
)]
pub(crate) fn click_at(
    target: WindowTarget,
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    gate: crate::mac::armed_hold::LoanGate<'_>,
    guards: &Checks<
        impl Fn() -> Result<(), &'static str>,
        impl Fn(Option<&[Listed]>) -> Option<&'static str>,
    >,
    still: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
) -> Outcome {
    let (_session, poster) = match begin_poster(Some(target.pid), flags, gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let (button, bit, down, up, dragged) = super::direct::direct_button(click.button);
    let pid = target.pid;
    let allowed = |before: Option<&[Listed]>| guards.target_ok(before);
    if let Err(why) = allowed(None) {
        return Outcome::Refused(why);
    }
    // An app in the background takes a click as a click on its window to
    // bring it forward: the app comes to the front first. The grant's end
    // puts the user's app back.
    if let Err(why) = come_forward(target, || guards.loan_ok(), || allowed(None)) {
        return Outcome::Refused(why);
    }
    // Under AeroSpace the window takes a second to settle: a list could
    // reorder meanwhile. The element at the point is checked once more.
    if !still() {
        return Outcome::Refused(real_click::CONTENT_CHANGED);
    }
    let mut release: Option<Release> = None;
    let mut pressed = false;
    let mut before_right_down = None;
    for event in click.events() {
        // A menu may open over the point on rightMouseDown. Only the
        // matching up may see it in place of the original hit.
        let before = match event {
            Event::Down(_) if click.button == real_click::Button::Right => {
                before_right_down = Some(crate::mac::popups::before());
                None
            }
            Event::Up(_) => before_right_down.take(),
            _ => None,
        };
        if let Err(why) = allowed(before.as_deref()).and_then(|()| check_front(pid)) {
            if let Some(held) = release.as_mut().filter(|held| held.pressed) {
                abort_click(
                    &poster,
                    pid,
                    held,
                    (dragged, button),
                    &find_safe_release,
                    &can_post_to_target,
                );
            }
            drop(release.take());
            return Outcome::fail(pressed, why);
        }
        match event {
            Event::Move => {
                if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
                    return err.outcome(pressed, "the mouse event could not be created");
                }
                thread::sleep(Duration::from_millis(60));
            }
            Event::Down(state) => {
                let Some(event) = poster.mouse(up, at, button, state) else {
                    let why = "the release event could not be created before pressing";
                    return Outcome::fail(pressed, why);
                };
                let held = release.insert(Release {
                    event,
                    at,
                    pressed: false,
                    button: bit,
                });
                if let Err(err) = poster.send_gated(poster.mouse(down, at, button, state)) {
                    return err.outcome(pressed, "the press could not be created");
                }
                held.pressed = true;
                pressed = true;
                thread::sleep(Duration::from_millis(real_click::HOLD_MS));
            }
            Event::Up(_) => {
                drop(release.take());
                thread::sleep(Duration::from_millis(real_click::GAP_MS));
            }
        }
    }
    Outcome::Done
}

/// From where the pointer is and the menus to stay off, where a button may
/// go up.
type FindRelease<'a> = &'a dyn Fn((f64, f64), &[Rect]) -> Option<(f64, f64)>;

/// How a menu click that has to stop while its button is down ends.
pub(super) struct Abort<'a> {
    pub(super) pid: i32,
    /// The Agent Display's bounds now, None once it is gone.
    pub(super) area_now: &'a dyn Fn() -> Option<Rect>,
    /// Closes the open menu, and gives the frames of the menus that may
    /// still be on screen: a release there could choose an item.
    pub(super) close: &'a dyn Fn() -> Vec<Rect>,
    pub(super) find_safe_release: FindRelease<'a>,
    pub(super) can_post_to_target: &'a dyn Fn() -> bool,
}

/// Why a menu click stopped, and whether its button had gone down.
pub(super) struct Halt {
    pub(super) why: &'static str,
    pub(super) pressed: bool,
}

/// One click at `at`. The button goes up however this ends: at `at` when
/// the point is still allowed and `still_there` finds the target under it
/// after the hold, else as `abort` says.
pub(super) fn click(
    poster: &Poster<'_>,
    at: (f64, f64),
    still_there: &dyn Fn() -> Result<(), &'static str>,
    allowed: &dyn Fn((f64, f64)) -> Result<(), &'static str>,
    abort: &Abort,
) -> Result<(), Halt> {
    let unpressed = |why| Halt {
        why,
        pressed: false,
    };
    allowed(at).map_err(unpressed)?;
    let Some(up) = poster.event(CGEventType::LeftMouseUp, at) else {
        return Err(unpressed(
            "the release event could not be created before pressing",
        ));
    };
    let mut release = Release {
        event: up,
        at,
        pressed: false,
        button: LEFT,
    };
    if let Err(err) = poster.post_gated(CGEventType::LeftMouseDown, at) {
        return Err(unpressed(err.reason("the press could not be created")));
    }
    release.pressed = true;
    thread::sleep(Duration::from_millis(50));
    // The point may have gone under Agent Screen's own window or a
    // Protected App, or the approval ended, while the button was down.
    if let Err(stopped) = still_there().and_then(|()| allowed(at)) {
        let menus = (abort.close)();
        let live_at = if touched() {
            cursor_location().unwrap_or(at)
        } else {
            at
        };
        if let Some(safe_at) = (abort.find_safe_release)(live_at, &menus) {
            if !touched() && safe_at != at {
                let _ = poster.post_abort(CGEventType::LeftMouseDragged, safe_at);
            }
            release.at = safe_at;
        } else {
            if let Some(off) = (abort.area_now)().and_then(|area| point_off_menus(area, &menus))
                && !secure_blocked()
                && (abort.can_post_to_target)()
            {
                CGEvent::set_location(Some(&release.event), CGPoint::new(off.0, off.1));
                crate::mac::ime::note_posted();
                CGEvent::post_to_pid(abort.pid, Some(&release.event));
            }
            release.pressed = false;
            tracing::warn!(
                "input queue: menu click abort found no safe release point on the Agent Display; avoiding a global mouse-up"
            );
        }
        drop(release);
        return Err(Halt {
            why: stopped,
            pressed: true,
        });
    }
    drop(release);
    thread::sleep(Duration::from_millis(30));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Checks and posts of one move whose first post is refused, in a loan
    /// that `goes_on` or not, and whose checks pass `passes` times.
    fn refused_once(goes_on: bool, passes: u32) -> (Result<(), &'static str>, u32, u32) {
        let (checks, posts) = (Cell::new(0), Cell::new(0));
        let moved = checked_move(
            || {
                checks.set(checks.get() + 1);
                (checks.get() <= passes).then_some(()).ok_or("changed")
            },
            || {
                posts.set(posts.get() + 1);
                (posts.get() > 1).then_some(()).ok_or(PostError::Cancelled)
            },
            || goes_on,
        );
        (moved, checks.get(), posts.get())
    }

    #[test]
    fn a_move_a_display_change_held_back_is_checked_again_before_it_goes_out() {
        assert_eq!(refused_once(true, 2), (Ok(()), 2, 2));
        assert_eq!(refused_once(true, 1), (Err("changed"), 2, 1));
        assert_eq!(
            refused_once(false, 2),
            (Err("the loan was cancelled"), 1, 1)
        );
    }
}
