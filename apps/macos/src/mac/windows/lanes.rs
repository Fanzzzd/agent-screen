use super::presence::physically_on_display;
use super::recovery::Recovered;
use super::{all, confirmed_on_user_display, place_if, recover_if, space_eligible_owner};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::placement::{
    Forward, RaiseStep, bring_forward, raise_step, user_window_below,
};
use agent_screen_model::stranding::{Placement, Return};
/// What Agent Screen knows of windows the user took back, and a lane per
/// window for the OS calls that move it. A move for the agent, a frame
/// write and a move home of one window take its lane in turn, so one
/// decided before a Take Back can't put the window on the display again
/// after it went home. The state lock is held only to read or change the
/// state, never across an OS call: the main thread reads it, and windows
/// never wait for each other.
#[derive(Default)]
pub(crate) struct Lanes {
    state: parking_lot::Mutex<Returns>,
    lanes:
        parking_lot::Mutex<std::collections::HashMap<u32, std::sync::Arc<parking_lot::Mutex<()>>>>,
}

#[derive(Default)]
struct Returns {
    /// Taken back and not handed over since.
    returned: std::collections::BTreeSet<u32>,
    /// Moves home so far, by window.
    count: std::collections::HashMap<u32, u64>,
}

impl Lanes {
    fn state(&self) -> parking_lot::MutexGuard<'_, Returns> {
        self.state.lock()
    }

    /// Run `f` in the window's lane, after the window's earlier OS calls.
    fn in_lane<T>(&self, window: u32, f: impl FnOnce() -> T) -> T {
        let lane = self.lanes.lock().entry(window).or_default().clone();
        let held = lane.lock();
        let out = f();
        drop(held);
        // Nobody else waits on it: let it go.
        let mut lanes = self.lanes.lock();
        if lanes
            .get(&window)
            .is_some_and(|l| std::sync::Arc::strong_count(l) == 2)
        {
            lanes.remove(&window);
        }
        out
    }

    /// Non-blocking version of `in_lane`: acquires the per-window lane only if
    /// no move is currently holding it, so main-thread model updates can check
    /// live location and commit `keep_reopened_with_user` atomically without
    /// ever blocking or deadlocking (#413).
    fn try_in_lane<T>(&self, window: u32, f: impl FnOnce() -> T) -> Option<T> {
        let lane = self.lanes.lock().entry(window).or_default().clone();
        let held = lane.try_lock()?;
        let out = f();
        drop(held);
        let mut lanes = self.lanes.lock();
        if lanes
            .get(&window)
            .is_some_and(|l| std::sync::Arc::strong_count(l) == 2)
        {
            lanes.remove(&window);
        }
        Some(out)
    }

    /// Whether the user took the window back and nobody handed it over
    /// since. Never waits for an OS call.
    pub(crate) fn taken_back(&self, window: u32) -> bool {
        self.state().returned.contains(&window)
    }

    /// How many times a window went home so far. Never waits for an OS call.
    pub(crate) fn times_returned(&self, window: u32) -> u64 {
        self.state().count.get(&window).copied().unwrap_or(0)
    }

    /// Move for the agent, unless the user took the window back.
    pub(crate) fn agent_move<T>(
        &self,
        window: u32,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.in_lane(window, || {
            if self.state().returned.contains(&window) {
                return Err("the user took the window back".into());
            }
            f()
        })
    }

    /// Mark the window as the user's, then send it home with `home`. A
    /// window `home` couldn't move off the display is the agent's to move
    /// again.
    pub(crate) fn home(&self, window: u32, home: impl FnOnce() -> bool) -> bool {
        self.in_lane(window, || {
            let was_returned = {
                let mut state = self.state();
                *state.count.entry(window).or_default() += 1;
                !state.returned.insert(window)
            };
            let left = home();
            if !left && !was_returned {
                self.state().returned.remove(&window);
            }
            left
        })
    }

    /// Run `f`, for a hand-over or a frame write decided when the window had
    /// gone home `seen` times, unless it went home again since. With
    /// `handed_over`, the window is the agent's to move from now on.
    pub(crate) fn unless_returned_since<T>(
        &self,
        window: u32,
        seen: u64,
        handed_over: bool,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.in_lane(window, || {
            if self.times_returned(window) != seen {
                return Err("the user took the window back meanwhile".into());
            }
            let result = f()?;
            if handed_over {
                self.state().returned.remove(&window);
            }
            Ok(result)
        })
    }
}

static LANES: std::sync::LazyLock<Lanes> = std::sync::LazyLock::new(Lanes::default);

/// Move a window onto a display for the agent, unless the user took it
/// back. Blocking.
pub(crate) fn place_for_agent(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
) -> Result<(), String> {
    place_for_agent_if(target, display, screen_name, || true)
}

/// Move a window onto a display for the agent inside the per-window move lane,
/// aborting before any native move if `still_valid()` turns false (e.g. the
/// display ended or was replaced). Blocking.
pub(crate) fn place_for_agent_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.agent_move(target.window_id, || {
        if !still_valid() {
            return Err("the display ended".into());
        }
        place_if(target, display, screen_name, &still_valid)
    })
}

/// Have AeroSpace file an agent's window under the monitor `screen_name`
/// names, where it already is, inside its move lane. Blocking.
pub(crate) fn file_for_agent_if(
    target: WindowTarget,
    screen_name: &str,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.agent_move(target.window_id, || {
        super::placement::file_if(target, screen_name, &still_valid)
    })
}

/// Move a recorded window from Review Display `from` onto `display` inside
/// the per-window move lane (#414). Verifies `physically_on_display(from)`
/// once before `AXPosition` (never inside `still_valid`, which AX re-checks
/// before `AXSize` after the window has already left `from`), then checks
/// `still_valid()` right after the blocking source lookup and before the
/// native write.
pub(crate) fn place_from_review_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    from: DisplayId,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.agent_move(target.window_id, || {
        if !physically_on_display(from, target) {
            return Err(format!("display {from} no longer has the window"));
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        place_if(target, display, screen_name, &still_valid)
    })
}

/// Recover a window physically stranded on an ended Review Display `from`
/// inside the per-window move lane (#414). Runs even if an earlier return
/// left `window` marked in `LANES.returned`, verifies `physically_on_display`
/// first and `still_valid()` right after (atomically in the lane before the
/// native write), and clears `LANES.returned` once the move lands so settling
/// retries succeed.
pub(crate) fn place_stranded_on_review_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    from: DisplayId,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.in_lane(target.window_id, || {
        if !physically_on_display(from, target) {
            return Err(format!("display {from} no longer has the window"));
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        let result = place_if(target, display, screen_name, &still_valid);
        if result.is_ok() || physically_on_display(display, target) {
            LANES.state().returned.remove(&target.window_id);
        }
        result
    })
}

/// Put a window that fell off its display back into `bounds` after the
/// displays changed (#291), decided when it had gone home `seen` times,
/// unless it went home since: a Take Back, in the same lane, always wins.
/// Blocking.
pub(crate) fn put_back_unless_returned(
    target: WindowTarget,
    bounds: Rect,
    seen: u64,
) -> Result<(), String> {
    put_back_unless_returned_if(target, bounds, None, seen, || true)
}

/// `put_back_unless_returned`, aborting inside the move lane before any AX
/// lookup, App Turn wait, or native write if `still_valid()` turns false
/// (#413). Blocking.
pub(crate) fn put_back_unless_returned_if(
    target: WindowTarget,
    bounds: Rect,
    frame: Option<Rect>,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.unless_returned_since(target.window_id, seen, false, || {
        if !still_valid() {
            return Err("cancelled".into());
        }
        if let Some(frame) = frame
            && ax::set_frame_repark_if(target, frame, 0.25, &still_valid).is_ok()
            && cg::routing_window_bounds(target).is_some_and(|b| bounds.contains(b.mid()))
        {
            return Ok(());
        }
        ax::move_into_if(target, bounds, &still_valid).map_err(|e| format!("{e:?}"))
    })
}

/// Run `f` serialized on `window`'s per-window move lane so background frame
/// writes (such as repark shifts) never race Take Back or `keep_reopened_with_user`
/// commits (#413). Blocking.
pub(crate) fn in_window_lane<T>(window: u32, f: impl FnOnce() -> T) -> T {
    LANES.in_lane(window, f)
}

/// Non-blocking per-window lane guard for main-thread ownership commits:
/// returns `None` if a background move currently holds `window`'s lane (#413).
pub(crate) fn try_in_window_lane<T>(window: u32, f: impl FnOnce() -> T) -> Option<T> {
    LANES.try_in_lane(window, f)
}

/// Whether `window` (belonging to `expected_pid`) is still off `expected_space`
/// according to a fresh SkyLight Space snapshot (#413). Blocking.
pub(crate) fn still_stray_on_space(
    window: u32,
    expected_pid: i32,
    display_uuid: &str,
    expected_space: u64,
) -> bool {
    use agent_screen_model::spaces::{self, Candidate};
    if cg::listed(window).is_none_or(|w| w.pid != expected_pid) {
        return false;
    }
    let Some(displays) = cg::display_spaces() else {
        return false;
    };
    let Some(window_spaces) = cg::window_spaces(window) else {
        return false;
    };
    spaces::stray_moves(
        &displays,
        &[Candidate {
            window,
            display_uuid: display_uuid.to_string(),
            window_spaces,
        }],
    ) == [(window, expected_space)]
}

/// Move a reopened window back off `from_display` to the user's screen
/// inside the per-window move lane if an aborted placement landed on
/// `from_display`, gated on `still_ours()` before and after the AX write so an
/// in-flight or committed Hand Over is never touched. Returns `true` only when
/// the window is positively confirmed on-screen on a physical User Display (and
/// off `from_display` and every Agent Display) AND `still_ours()` holds right
/// after (#413). Blocking.
pub(crate) fn return_reopened_if(
    target: WindowTarget,
    from_display: DisplayId,
    still_ours: impl Fn() -> bool,
) -> bool {
    LANES.in_lane(target.window_id, || {
        if !still_ours() {
            return false;
        }
        if !physically_on_display(from_display, target) {
            return confirmed_on_user_display(target) && still_ours();
        }
        // Never onto an Agent Display macOS made main, and never claimed.
        let placement = Placement::Centered {
            size: ax::return_size(target),
            near: None,
        };
        let Return::Placed { frame, .. } = cg::return_to(placement) else {
            return false;
        };
        let _returning = crate::mac::claims::returning();
        if let Err(error) = ax::set_frame_into_if(target, frame, &still_ours) {
            tracing::debug!("return reopened: move to the user's screen: {error:?}");
        }
        !physically_on_display(from_display, target)
            && confirmed_on_user_display(target)
            && still_ours()
    })
}

/// Outcome of attempting to move a stray window back to its display's Space
/// inside the per-window move lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpaceMove {
    /// Submitted to SkyLight.
    Moved,
    /// Skipped because Take Back, Takeover, display end, or a Space switch
    /// made the move stale before submission.
    Skipped,
    /// This macOS lacks the bridged Space move operation.
    Unavailable,
}

/// Move a recorded window back to its Agent Display's Space inside the
/// per-window move lane: serialized with Take Back (`seen`), and re-validated
/// against canonical live/non-takeover ownership, the Space-change epoch,
/// `still_valid()`, and a fresh SkyLight Space snapshot immediately before
/// submission (#413). Blocking.
#[expect(
    clippy::too_many_arguments,
    reason = "lane window move threads window, target space, cancellation predicate, and restore state"
)]
pub(crate) fn move_to_space_unless_returned_if(
    window: u32,
    expected_display: DisplayId,
    expected_pid: i32,
    display_uuid: &str,
    expected_space: u64,
    seen: u64,
    epoch: &std::sync::atomic::AtomicU64,
    expected_epoch: u64,
    still_valid: impl Fn() -> bool,
) -> SpaceMove {
    use agent_screen_model::spaces::{self, Candidate};
    use std::sync::atomic::Ordering;

    match LANES.unless_returned_since(window, seen, false, || {
        if !still_valid()
            || space_eligible_owner(window) != Some((expected_display, expected_pid))
            || cg::listed(window).is_none_or(|w| w.pid != expected_pid)
        {
            return Ok(SpaceMove::Skipped);
        }
        if epoch.load(Ordering::SeqCst) != expected_epoch {
            return Ok(SpaceMove::Skipped);
        }
        let Some(displays) = cg::display_spaces() else {
            return Ok(SpaceMove::Skipped);
        };
        let Some(window_spaces) = cg::window_spaces(window) else {
            return Ok(SpaceMove::Skipped);
        };
        let still_needed = spaces::stray_moves(
            &displays,
            &[Candidate {
                window,
                display_uuid: display_uuid.to_string(),
                window_spaces,
            }],
        ) == [(window, expected_space)];
        if !still_needed {
            return Ok(SpaceMove::Skipped);
        }
        if !still_valid()
            || space_eligible_owner(window) != Some((expected_display, expected_pid))
            || epoch.load(Ordering::SeqCst) != expected_epoch
        {
            return Ok(SpaceMove::Skipped);
        }
        if cg::move_window_to_space(window, expected_space) {
            Ok(SpaceMove::Moved)
        } else {
            Ok(SpaceMove::Unavailable)
        }
    }) {
        Ok(outcome) => outcome,
        Err(_) => SpaceMove::Skipped,
    }
}

/// Mark a window as the user's, after any move for the agent in flight,
/// then send it home with `home`, before any later one. `home` says whether
/// the window left the display, and so does this. Blocking.
pub(crate) fn return_home(window: u32, home: impl FnOnce() -> bool) -> bool {
    LANES.home(window, home)
}

/// How many times a window went home so far: read on the main thread when
/// a move or frame write is decided. Doesn't wait for any OS call.
pub(crate) fn times_returned(window: u32) -> u64 {
    LANES.times_returned(window)
}

/// Bring display `display`'s own window back onto it from out of sight
/// (minimized, its app hidden, or on another Space), in the window's lane:
/// not once the user took it back since `seen` (`times_returned`), while
/// it is taken back or Kept, or once `still_valid()` turns false. A
/// recovery that leaves it off the display, or whose display ended
/// meanwhile, is undone. Blocking.
pub(crate) fn recover_own_if(
    target: WindowTarget,
    display: DisplayId,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> Result<Recovered, String> {
    let window = target.window_id;
    LANES.in_lane(window, || {
        if LANES.times_returned(window) != seen || LANES.taken_back(window) {
            return Err("the user took the window back meanwhile".into());
        }
        if crate::autonomy::is_kept_now(window) {
            return Err("the user keeps the window on their screen".into());
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        let recovered = recover_if(target, display, false, &still_valid)?;
        if !still_valid() {
            recovered.undo(target);
            return Err("the display ended".into());
        }
        if !physically_on_display(display, target) {
            recovered.undo(target);
            return Err("it didn't come onto the display".into());
        }
        Ok(recovered)
    })
}

/// Whether the window is the user's: taken back and not handed over since,
/// or Kept (Take Back or a Keep answer, including `keep_reopened_with_user`).
/// Both are published synchronously before any move home starts, so a
/// background frame write decided earlier, such as a repark shift, checks
/// this right before every AX write (#413). Never waits for an OS call.
pub(crate) fn is_users(window: u32) -> bool {
    LANES.taken_back(window) || crate::autonomy::is_kept_now(window)
}

/// `place_handed_over_if`'s error when a recovery's window came onto the
/// user's screen since it was chosen: it needs the user's consent now.
pub(crate) const NOW_ON_SCREEN: &str = "the window came onto the user's screen meanwhile";

/// Move a window handed over onto a display, unless it went home again
/// since the hand-over was decided (`seen` from `times_returned`) or
/// `still_valid()` turns false before placement (e.g. the display ended).
/// With `require_off_screen`, a recovery's, a window now on the user's
/// screen stays there (`NOW_ON_SCREEN`). What the recovery of an off-screen
/// window changed, kept for its way home. Blocking.
pub(crate) fn place_handed_over_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    seen: u64,
    require_off_screen: bool,
    still_valid: impl Fn() -> bool,
) -> Result<Recovered, String> {
    LANES.in_lane(target.window_id, || {
        if LANES.times_returned(target.window_id) != seen {
            return Err("the user took the window back meanwhile".into());
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        // Off screen: minimized, hidden or on another Space, it comes onto
        // the display (`recover_if`); it goes back where it was if it can't
        // be placed. A recovery's window the user can see now is theirs to
        // give.
        let recovered = if !cg::on_screen_ids().contains(&target.window_id) {
            recover_if(target, display, require_off_screen, &still_valid)?
        } else if require_off_screen && !physically_on_display(display, target) {
            return Err(NOW_ON_SCREEN.into());
        } else {
            Recovered::default()
        };
        if !still_valid() {
            recovered.undo(target);
            return Err("the display ended".into());
        }
        let placed = place_if(target, display, screen_name, &still_valid);
        if let Err(error) = &placed
            && recovered != Recovered::default()
        {
            tracing::info!(
                "window {} not placed ({error}); back where it was",
                target.window_id
            );
            recovered.undo(target);
        }
        if placed.is_ok() || physically_on_display(display, target) {
            LANES.state().returned.remove(&target.window_id);
        }
        placed.map(|()| recovered)
    })
}

/// Write a window's frame for the agent, unless it went home since `seen`.
/// Blocking.
pub(crate) fn write_frame_unless_returned<T>(
    window: u32,
    seen: u64,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    LANES.unless_returned_since(window, seen, false, write)
}

/// Raise a window the agent placed above its app's other windows on Agent
/// Display `display` (#342), with `AXRaise`, which orders it front and
/// activates nothing (ADR 0022). In the window's lane, after any Take Back
/// in flight, and not once it went home since `seen` (`times_returned`).
/// The AX element is found first, as that may wait on the app; each raise
/// then follows a fresh read of the display's bounds, the window list and
/// the user's front app, and goes out only on `placement::raise_step`'s
/// `Raise`: never for a window off the display, one whose app is the
/// user's front app or a front app that can't be read. The step it ended
/// at: `Front` once it is in front of its app's windows there. Blocking.
pub(crate) fn raise_on_display_if(
    target: WindowTarget,
    display: DisplayId,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> RaiseStep {
    LANES
        .unless_returned_since(target.window_id, seen, false, || {
            if !still_valid() {
                return Ok(RaiseStep::Returned);
            }
            Ok(raise_in_lane_if(target, display, &still_valid))
        })
        .unwrap_or(RaiseStep::Returned)
}

/// Raise `target` above the other apps' windows that cover it on Agent
/// Display `display`, with `AXRaise`, which puts a background app's window
/// right below those of the user's front app and activates nothing, and with
/// a click outside the window where that is dropped (`order_click`). A page
/// of Chromium's that another window covers stops drawing and refuses focus
/// and keys, and a click at its place goes to what covers it. Its app's own
/// windows stay above it (`placement::bring_forward`); when one of those is
/// no window Accessibility can raise, as a file panel, nothing moves. Each
/// raise is in the window's lane, on a fresh read of the display. False when
/// it raised some of them and they don't show in their order. Blocking.
pub(crate) fn bring_forward_if(
    target: WindowTarget,
    display: DisplayId,
    still_valid: impl Fn() -> bool,
) -> bool {
    if cg::window_display_role(display) != crate::model::DisplayRole::Agent {
        return true;
    }
    let order = || crate::mac::input::stacked_on(cg::display_bounds(display));
    let plan = || {
        let front = crate::mac::app::frontmost_pid();
        bring_forward(&order(), target.window_id, target.pid, front)
    };
    let raises = match plan() {
        Forward::Clear => return true,
        Forward::Stuck => {
            tracing::info!(window = target.window_id, order = ?order(), front = ?crate::mac::app::frontmost_pid(), "stays covered");
            return true;
        }
        Forward::Raise(windows) => windows,
    };
    let found: Option<Vec<_>> = raises
        .iter()
        .map(|&window_id| {
            let seen = times_returned(window_id);
            let pid = target.pid;
            ax::window_element(WindowTarget { pid, window_id }).map(|e| (window_id, seen, e))
        })
        .collect();
    let Some(found) = found else {
        tracing::info!(
            window = target.window_id,
            ?raises,
            "has no element to raise"
        );
        return true;
    };
    let planned = Forward::Raise(raises.clone());
    // The lookups, the lane and the App Turn may all have waited, and the app
    // may have opened a dialog meanwhile. Once the window is up, its app's
    // others follow even if the user takes over: stopping between them leaves
    // a dialog behind it.
    let may = |window_id: u32, begun: bool| {
        (begun || (still_valid() && plan() == planned))
            && !is_users(window_id)
            && crate::mac::app::frontmost_pid().is_some_and(|front| front != target.pid)
            && order().iter().any(|w| w.window == window_id)
    };
    let raise_all = |clicked: bool| {
        found.iter().all(|(window_id, seen, element)| {
            let here = || may(*window_id, clicked || *window_id != target.window_id);
            let raised = LANES.unless_returned_since(*window_id, *seen, false, || {
                // An app may raise it and answer that it can't, as Calculator
                // does: the order below tells.
                Ok(ax::perform_if(element, "AXRaise", here).is_some())
            });
            if raised != Ok(true) {
                tracing::info!(window = window_id, ?raised, ?planned, now = ?plan(), "was not raised");
            }
            raised == Ok(true)
        })
    };
    // The raise is done before WindowServer shows the new order: input sent
    // right away still goes to the window that covered this one.
    let shows_within = |tries: u32| {
        (0..tries).any(|_| {
            let shown = order();
            let own = shown.iter().rev().map(|w| &w.window);
            let kept = own.filter(|w| raises.contains(w)).eq(&raises);
            let up = kept && plan() == Forward::Clear;
            if !up {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            up
        })
    };
    let click = || {
        let id = target.window_id;
        LANES.unless_returned_since(id, found[0].1, false, || {
            let here = || may(id, false);
            Ok(crate::mac::input::click_outside(target, &still_valid, here))
        }) == Ok(true)
    };
    if !raise_all(false) {
        return false;
    }
    let plain = shows_within(8);
    let up = plain || (click() && raise_all(true) && shows_within(40));
    crate::mac::input::note_reordered();
    if up {
        tracing::info!(
            window = target.window_id,
            clicked = !plain,
            "uncovered on its Agent Display"
        );
    } else {
        tracing::info!(window = target.window_id, ?planned, order = ?order(), "raised, yet still covered");
    }
    up
}

/// Put the user's focused window back above `target` before the agent's
/// display sends `target` home, so it doesn't land on what the user works
/// in. Raises only the front app's focused window. Blocking.
pub(crate) fn keep_user_window_above(target: WindowTarget) {
    let Some(pid) = crate::mac::app::frontmost_pid().filter(|&pid| pid != target.pid) else {
        return;
    };
    let Some(window_id) = ax::focused_window_id(pid) else {
        return;
    };
    let order: Vec<u32> = cg::on_screen_listed()
        .iter()
        .filter(|w| w.layer == 0)
        .map(|w| w.window)
        .collect();
    if user_window_below(&order, target.window_id, window_id)
        && let Some(element) = ax::window_element(WindowTarget { pid, window_id })
    {
        let still = || {
            crate::mac::app::frontmost_pid() == Some(pid)
                && ax::focused_window_id(pid) == Some(window_id)
        };
        let _ = ax::perform_if(&element, "AXRaise", still);
    }
}

fn raise_in_lane_if(
    target: WindowTarget,
    display: DisplayId,
    still_valid: &dyn Fn() -> bool,
) -> RaiseStep {
    let step = || {
        if !still_valid() {
            return RaiseStep::Returned;
        }
        if cg::window_display_role(display) != crate::model::DisplayRole::Agent {
            return RaiseStep::NotOnDisplay;
        }
        let area = cg::display_bounds(display);
        let order: Vec<(u32, i32)> = all()
            .into_iter()
            .filter(|w| w.layer == 0 && area.contains(w.bounds.mid()))
            .map(|w| (w.target.window_id, w.target.pid))
            .collect();
        raise_step(
            &order,
            target.window_id,
            target.pid,
            crate::mac::app::frontmost_pid(),
        )
    };
    let first = step();
    if first != RaiseStep::Raise {
        return first;
    }
    let Some(element) = ax::window_element(target) else {
        return RaiseStep::NotOnDisplay;
    };
    let mut now = first;
    for _ in 0..3 {
        // Read again right before the raise: the lookup may have waited.
        now = step();
        if now != RaiseStep::Raise {
            return now;
        }
        if ax::perform_if(&element, "AXRaise", still_valid).is_none() && !still_valid() {
            return RaiseStep::Returned;
        }
        for _ in 0..5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            now = step();
            if now != RaiseStep::Raise {
                return now;
            }
        }
    }
    now
}
