use super::returning::{self, Return};
use super::touched;
use super::turn::lock_turn;
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use agent_screen_model::pointer_turn::Grant;
use objc2_core_graphics::CGEvent;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

/// The pointer, front app and its focused window at grant start, to put
/// back when it ends normally.
#[derive(Debug)]
pub(crate) struct Saved {
    grant: Grant,
    pub front: Option<i32>,
    /// The front app's focused window. A loan in the same app, as the
    /// agent's Chrome window beside the user's, makes its own window main,
    /// and the user's typing would go there.
    pub window: Option<u32>,
    /// Its main window, which differs when a panel has focus: a panel
    /// can't become main, and the document window it serves must.
    pub main: Option<u32>,
    /// `armed_hold::stop_chords` at grant start.
    stop_chords: u64,
}

impl Drop for Saved {
    fn drop(&mut self) {
        lock_turn().end(self.grant);
    }
}

impl Saved {
    pub(crate) fn arm(&self) {
        lock_turn().arm(self.grant);
    }
    pub(crate) fn pointer(&self) -> Option<(f64, f64)> {
        let (change, users) = returning::user_displays();
        let point = lock_turn().saved_position(self.grant, &users)?;
        (change == crate::mac::cg::display_change_state()).then_some(point)
    }
}

/// The app element of `pid`, giving up on the app after 0.1 s.
fn brief_application(pid: i32) -> crate::mac::ax::Element {
    let app = crate::mac::ax::application(pid);
    // SAFETY: `app` is a live AXUIElement owned here, and the timeout is a plain float; the call only configures this element's messaging timeout.
    unsafe { app.set_messaging_timeout(0.1) };
    app
}

fn main_window_id(pid: i32) -> Option<u32> {
    let main = crate::mac::ax::element_attribute(&brief_application(pid), "AXMainWindow")?;
    crate::mac::ax::window_id(&main)
}

pub(crate) fn save() -> Option<Saved> {
    let stop_chords = crate::mac::armed_hold::stop_chords();
    let grant = {
        let (mut turn, portal_home) = super::portal_return::for_loan();
        let home = portal_home.or_else(cursor_location)?;
        turn.save(home)?
    };
    returning::grant_begins();
    let front = crate::mac::app::frontmost_pid();
    let theirs = front.filter(|&p| p != crate::num::own_pid());
    let window = theirs.and_then(crate::mac::ax::focused_window_id);
    let main = theirs.and_then(main_window_id);
    Some(Saved {
        grant,
        front,
        window,
        main,
        stop_chords,
    })
}

/// After the front app changes back, before held keys go out to it.
const REPLAY_SETTLE: Duration = Duration::from_millis(200);

/// Put the pointer and front app back. Not after the user took control:
/// that would undo what they just did.
pub(crate) fn restore(saved: &Saved) {
    let _ = restore_with(saved, false, touched);
}

/// A touch that ended a mode grant permits the initial return. The Stop
/// chord, pressed at any time since the grant began, an emergency unlock
/// during the return, or new input during a wait for the displays, ends it,
/// and new input cancels its retry. Held key downs require a confirmed
/// pointer and focus.
pub(crate) fn restore_by_mode(saved: &Saved) -> bool {
    let before = crate::mac::app::frontmost_pid();
    let Some(back) = restore_with(saved, true, || false) else {
        return false;
    };
    let Some(front) = saved.front else {
        return true;
    };
    // Agent Screen's own window, as its Settings, was in front: the loan
    // left its app there, so Agent Screen comes back itself.
    if front == crate::num::own_pid() {
        crate::mac::ime::return_front_unless(front, || back.taken_back());
    }
    // macOS names the app front before its window is key again; a text
    // field that becomes key then puts its caret back, and the first held
    // keys would land out of order.
    if before != Some(front) {
        thread::sleep(REPLAY_SETTLE);
    }
    !back.taken_back() && still_front(saved)
}

/// Whether `saved`'s front app and focused window are still in front, so
/// what an armed hold kept may go out with nothing put back: the grant
/// ended before any loan moved them (#342).
pub(crate) fn still_front(saved: &Saved) -> bool {
    let Some(front) = saved.front else {
        return false;
    };
    agent_screen_model::autonomy::replay_confirmed(
        front,
        saved.window,
        crate::mac::app::frontmost_pid(),
        saved
            .window
            .and_then(|_| crate::mac::ax::focused_window_id(front)),
    )
}

/// The current global cursor position in top-left display points.
pub(crate) fn cursor_location() -> Option<(f64, f64)> {
    CGEvent::new(None).map(|e| {
        let p = CGEvent::location(Some(&e));
        (p.x, p.y)
    })
}

/// None when the pointer stayed where it was.
fn restore_with(saved: &Saved, by_mode: bool, touched: fn() -> bool) -> Option<Return> {
    if touched() {
        return None;
    }
    let back = Return::begin(by_mode, saved.stop_chords);
    let touched = || touched() || back.taken_back();
    if !returning::grant(saved.grant, by_mode, &back) {
        tracing::warn!("input queue: pointer return failed or interrupted");
        return None;
    }
    if !touched()
        && let Some(front) = saved.front.filter(|&p| p != crate::num::own_pid())
    {
        // Their windows first, so the app comes forward with them main
        // and focused, and their keys go back there. The main window, then
        // a focused panel apart from it, which can't become main but can
        // take focus.
        let target = |window_id| WindowTarget {
            pid: front,
            window_id,
        };
        if let Some(main) = saved.main
            && !crate::mac::ax::make_main(target(main))
        {
            tracing::info!("input queue: window {main} could not be made main again");
        }
        if let Some(focused) = saved.window.filter(|&w| Some(w) != saved.main) {
            let focused_again = crate::mac::ax::window_element(target(focused)).is_some_and(|w| {
                crate::mac::ax::set_attribute(
                    &w,
                    "AXFocused",
                    objc2_core_foundation::CFBoolean::new(true),
                ) || crate::mac::ax::set_attribute(
                    &w,
                    "AXMain",
                    objc2_core_foundation::CFBoolean::new(true),
                )
            });
            if !focused_again {
                tracing::info!("input queue: window {focused} could not be focused again");
            }
        }
        // Some apps take AXFrontmost and stay behind, as Dia did behind
        // the loan's app; the user's touch stops the wait.
        crate::mac::ime::return_front_unless(front, touched);
    }
    Some(back)
}

/// Whether `target`'s app is in front with `target` (or the host window of a
/// modal sheet `target`) its main window.
fn already_forward(target: WindowTarget) -> bool {
    if crate::mac::app::frontmost_pid() != Some(target.pid) {
        return false;
    }
    let Some(main_id) = main_window_id(target.pid) else {
        return false;
    };
    main_id == target.window_id
        || crate::mac::ax::host_window_element(target)
            .and_then(|w| crate::mac::ax::window_id(&w))
            .is_some_and(|host_id| host_id == main_id)
}

/// Whether the app itself says it is active: macOS names it frontmost
/// before the app has handled its activation, which can make another of its
/// windows key.
fn took_activation(pid: i32) -> bool {
    crate::mac::ax::attribute(&brief_application(pid), "AXFrontmost").is_some_and(|v| {
        v.downcast_ref::<objc2_core_foundation::CFBoolean>()
            .is_some_and(objc2_core_foundation::CFBoolean::as_bool)
    })
}

fn write_main(
    target: WindowTarget,
    go: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let key = objc2_core_foundation::CFString::from_static_str("AXMain");
    let yes = objc2_core_foundation::CFBoolean::new(true);
    if let Some(window) = crate::mac::ax::host_window_element(target) {
        go()?;
        // SAFETY: `window` is a live AXUIElement, and the key and value are live CoreFoundation objects borrowed for the call.
        unsafe { window.set_attribute_value(&key, yes) };
    }
    Ok(())
}

fn write_front(
    pid: i32,
    go: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let key = objc2_core_foundation::CFString::from_static_str("AXFrontmost");
    let yes = objc2_core_foundation::CFBoolean::new(true);
    let app = crate::mac::ax::application(pid);
    go()?;
    crate::mac::catch::note_ours(pid);
    // SAFETY: the application element, key and value are live CoreFoundation objects borrowed for the call.
    unsafe { app.set_attribute_value(&key, yes) };
    Ok(())
}

/// Make the loan's window main and its app frontmost, and keep the window
/// where it was. The caller holds the process's input gate, so the writes
/// here skip it.
///
/// The AX writes focus this window only: `NSRunningApplication` activation
/// can make a window manager bring the app onto the user's workspace. Even
/// so, AeroSpace refreshes when an app activates, and that refresh lays
/// out the user's workspaces before it reads the claim file. An app it has
/// never seen in front, such as an accessory app, gets its focused window
/// filed in the user's focused workspace there, and laid out on their
/// screen before AeroSpace lets go of it as claimed (issue #121). Touching
/// the claim file starts a refresh that reads the claims first, and that
/// one replaces the refresh for the activation. If the window moves all
/// the same, it goes back to where it was before anything is pressed;
/// claimed, AeroSpace leaves it alone from then on.
///
/// Some apps take the `AXFrontmost` write and stay behind, as Dia does
/// (issue #255). After 200 ms the loan activates such an app through
/// `NSRunningApplication`, with the loan's window already main, and touches
/// the claim file again for that activation.
///
/// macOS makes the window that was key last key again as an app activates,
/// often the user's, whatever was main before, and a click on a window that
/// isn't key only makes it key. So once the app has handled its activation,
/// the loan's window is made main once more if another one is.
///
/// A window already main in the app in front, as after an earlier loan of
/// the same grant, needs none of this: nothing activates, so no window
/// manager lays anything out.
pub(crate) fn come_forward(
    target: WindowTarget,
    loan_ok: impl Fn() -> Result<(), &'static str>,
    target_ok: impl Fn() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    use agent_screen_model::real_click::{
        FRONT_ACTIVATE_WAIT, ForwardChecks, ForwardStep, SettleStep, TOUCHING, forward_step,
    };
    if already_forward(target) {
        return target_ok();
    }
    let home = crate::mac::cg::window_bounds(target.window_id);
    let aerospace = crate::mac::app::is_running("bobko.aerospace");
    let element = crate::mac::ax::window_element(target);
    let checks = ForwardChecks {
        aerospace,
        loan_ok: &loan_ok,
        target_ok: &target_ok,
    };
    write_main(target, || checks.activation_ok())?;
    write_front(target.pid, || checks.activation_ok())?;
    let asked = std::time::Instant::now();
    let mut still = asked;
    // From the last request to come forward: the AX write, then an
    // activation if the app took the write and stayed behind.
    let mut since = asked;
    let mut activated = false;
    let mut settled_main = false;
    loop {
        if aerospace && since.elapsed() < TOUCHING {
            crate::mac::claims::touch();
        }
        if crate::mac::app::frontmost_pid() != Some(target.pid) {
            checks.activation_ok()?;
            match forward_step(asked.elapsed(), activated) {
                ForwardStep::Wait => {}
                ForwardStep::Activate => {
                    // Dia takes AXFrontmost and stays behind (#255). AXMain
                    // came first, so the activation brings the agent's
                    // window, not one of the user's.
                    activated = true;
                    since = std::time::Instant::now();
                    tracing::info!(
                        "input queue: pid {} ignored AXFrontmost; activating it",
                        target.pid
                    );
                    if !crate::mac::app::activate(target.pid) {
                        return Err("macOS refused to bring the app to the front");
                    }
                }
                ForwardStep::GiveUp => {
                    return Err("the app didn't come to the front");
                }
            }
        } else if !settled_main {
            // An app that never answers gets its click as it is.
            if took_activation(target.pid) || since.elapsed() > FRONT_ACTIVATE_WAIT {
                settled_main = true;
                if !already_forward(target) {
                    write_main(target, || checks.activation_ok())?;
                    still = std::time::Instant::now();
                }
            }
        } else {
            let moved_from = || {
                home.filter(|&frame| {
                    aerospace && crate::mac::cg::window_bounds(target.window_id) != Some(frame)
                })
            };
            match checks.settle(moved_from, since.elapsed(), still.elapsed())? {
                SettleStep::Ready => return Ok(()),
                SettleStep::Wait => {}
                SettleStep::PutBack(frame) => {
                    if !element
                        .as_ref()
                        .is_some_and(|w| crate::mac::ax::set_frame_holding_gate(w, frame))
                    {
                        return Err(
                            "the window moved off the Agent Display and couldn't be put back",
                        );
                    }
                    still = std::time::Instant::now();
                    tracing::info!(
                        "input queue: put window {} back after activation",
                        target.window_id
                    );
                }
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// A loan's focus step alone, for `debugLoanFocus`: whether the window
/// moved while its app came forward, whether it was back once the step
/// returned and stayed for `watch`, and whether other windows moved. The
/// app that was in front comes back afterwards. Refused, with nothing
/// sent, when another display kept its App Turn.
pub(crate) fn debug_forward(
    target: WindowTarget,
    watch: Duration,
) -> Result<serde_json::Value, &'static str> {
    let Ok(_turn) = crate::mac::app_turn::hold(target.pid, 0, What::Loan) else {
        return Err("another Agent Display kept sending input to the app; nothing was sent");
    };
    let before = crate::mac::cg::window_bounds(target.window_id);
    let others = |frames: Vec<(u32, i64, crate::model::Rect)>| {
        frames
            .into_iter()
            .filter(|(id, layer, _)| *layer == 0 && *id != target.window_id)
            .map(|(id, _, frame)| (id, frame))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let others_before = others(crate::mac::cg::on_screen_frames());
    let front = crate::mac::app::frontmost_pid();
    let start = std::time::Instant::now();
    let moved = parking_lot::Mutex::new((None::<u64>, 0_u32));
    let watcher = std::sync::atomic::AtomicBool::new(true);
    let (came, ready_at, moved_after) = thread::scope(|scope| {
        scope.spawn(|| {
            let mut away = false;
            while watcher.load(Ordering::Relaxed) {
                let off = crate::mac::cg::window_bounds(target.window_id) != before;
                if off && !away {
                    let mut m = moved.lock();
                    m.0.get_or_insert_with(|| crate::num::elapsed_ms(start));
                    m.1 += 1;
                }
                away = off;
                thread::sleep(Duration::from_millis(2));
            }
        });
        let came = come_forward(target, || Ok(()), || Ok(()));
        let ready_at = crate::num::elapsed_ms(start);
        let mut moved_after = None;
        while start.elapsed() < watch {
            if moved_after.is_none() && crate::mac::cg::window_bounds(target.window_id) != before {
                moved_after = Some(crate::num::elapsed_ms(start));
            }
            thread::sleep(Duration::from_millis(5));
        }
        watcher.store(false, Ordering::Relaxed);
        (came, ready_at, moved_after)
    });
    let after = crate::mac::cg::window_bounds(target.window_id);
    let mut others_after = others(crate::mac::cg::on_screen_frames());
    let changed: Vec<u32> = others_before
        .iter()
        .filter(|(id, frame)| others_after.remove(*id).is_some_and(|f| f != **frame))
        .map(|(id, _)| *id)
        .collect();
    if let Some(front) = front.filter(|&p| p != target.pid) {
        write_front(front, || Ok(()))?;
    }
    let (moved_at, trips) = *moved.lock();
    Ok(serde_json::json!({
        "before": before.map(|r| [r.x, r.y, r.width, r.height]),
        "after": after.map(|r| [r.x, r.y, r.width, r.height]),
        "came": came.err(),
        "readyAtMs": ready_at,
        "movedAtMs": moved_at,
        "trips": trips,
        "movedAfterReadyMs": moved_after,
        "othersChanged": changed,
    }))
}
