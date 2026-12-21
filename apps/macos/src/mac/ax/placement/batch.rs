use super::{
    MoveAllOutcome, MoveError, finish_size, fitted_frame, move_element_into_if,
    with_moves_direct_if,
};
use crate::mac::{app, app_turn, ax, cg, claims};
use crate::model::Rect;
use agent_screen_model::app_turn::What;
use agent_screen_model::claims::MoveClaim;
use agent_screen_model::open_menu::Listed;
use agent_screen_model::stranding::usable_frame;
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFBoolean, CGPoint, CGSize};
use std::ffi::c_void;

#[repr(C)]
struct Origin {
    window: u32,
    point: CGPoint,
}

type CommitCheck = extern "C" fn(*mut c_void) -> bool;

unsafe extern "C" {
    fn SSSubmitWindowOrigins(
        pid: i32,
        origins: *const Origin,
        count: usize,
        can_commit: Option<CommitCheck>,
        ctx: *mut c_void,
    ) -> bool;
}

extern "C" fn check_commit<F: Fn() -> bool>(ctx: *mut c_void) -> bool {
    if ctx.is_null() {
        return false;
    }
    // SAFETY: `submit_origins` passes a live reference to `F` for the synchronous FFI call.
    let check = unsafe { &*ctx.cast::<F>() };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).unwrap_or(false)
}

fn submit_origins<F: Fn() -> bool>(pid: i32, moves: &[Origin], can_commit: &F) -> bool {
    let ctx = std::ptr::from_ref(can_commit).cast_mut().cast();
    // SAFETY: Origin matches SSWindowOrigin, the synchronous call borrows `moves`
    // and `can_commit` for its duration, and `check_commit` catches panics.
    unsafe {
        SSSubmitWindowOrigins(
            pid,
            moves.as_ptr(),
            moves.len(),
            Some(check_commit::<F>),
            ctx,
        )
    }
}

fn movable_standard_window(window: &AXUIElement) -> bool {
    let off = |name| {
        ax::attribute(window, name)
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
            == Some(false)
    };
    ax::string_attribute(window, "AXRole").as_deref() == Some("AXWindow")
        && ax::string_attribute(window, "AXSubrole").as_deref() == Some("AXStandardWindow")
        && off("AXMinimized")
        && off("AXFullScreen")
        && off("AXModal")
        && ax::settable(window, "AXPosition")
}

fn owns(pid: i32, id: u32, window: &AXUIElement) -> bool {
    ax::pid_of(window) == Some(pid) && ax::window_id(window) == Some(id)
}

fn destination(pid: i32, bounds: Rect, listed: Listed, frame: Rect) -> Option<Origin> {
    if listed.window == 0
        || listed.pid != pid
        || listed.layer != 0
        || usable_frame(frame)? != listed.bounds
    {
        return None;
    }
    let fitted = usable_frame(fitted_frame(bounds, CGSize::new(frame.width, frame.height)))?;
    Some(Origin {
        window: listed.window,
        point: CGPoint::new(fitted.x, fitted.y),
    })
}

fn plan(pid: i32, bounds: Rect, windows: &[ax::Element]) -> Option<Vec<Origin>> {
    let listed = cg::listed_for_pid(pid);
    let mut origins: Vec<Origin> = Vec::with_capacity(windows.len());
    for window in windows {
        let id = ax::window_id(window)?;
        if ax::pid_of(window) != Some(pid)
            || origins.iter().any(|o| o.window == id)
            || claims::display_of(id).is_some_and(|d| cg::display_bounds(d) != bounds)
            || !movable_standard_window(window)
        {
            return None;
        }
        origins.push(destination(
            pid,
            bounds,
            *listed.iter().find(|w| w.window == id)?,
            ax::frame(window)?,
        )?);
    }
    Some(origins)
}

fn cancelled() -> MoveAllOutcome {
    MoveAllOutcome {
        cancelled: true,
        ..MoveAllOutcome::default()
    }
}

fn snapshot_live_claims(origins: &[Origin]) -> Option<(u32, Vec<u64>)> {
    let mut display = None;
    let mut generations = Vec::with_capacity(origins.len());
    for origin in origins {
        let (d, generation) = claims::live_claim(origin.window)?;
        if display.is_some_and(|first| first != d) {
            return None;
        }
        display = Some(d);
        generations.push(generation);
    }
    Some((display?, generations))
}

enum ClaimedBatch {
    Ready { display: u32, expected: Vec<u64> },
    Fallback,
    Done(MoveAllOutcome),
}

fn claim_batch(origins: &[Origin], bounds: Rect, still_valid: &dyn Fn() -> bool) -> ClaimedBatch {
    for origin in origins {
        if !still_valid() {
            return ClaimedBatch::Done(cancelled());
        }
        match claims::moving_into(origin.window, bounds) {
            Ok(MoveClaim::Claim) => {}
            Ok(MoveClaim::Leave | MoveClaim::Refuse) => return ClaimedBatch::Fallback,
            Err(_) => {
                if claims::confirm_deadline()
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    return ClaimedBatch::Done(MoveAllOutcome {
                        failed: 1,
                        ..MoveAllOutcome::default()
                    });
                }
                return ClaimedBatch::Fallback;
            }
        }
    }
    if !still_valid() {
        return ClaimedBatch::Done(cancelled());
    }
    match snapshot_live_claims(origins) {
        Some((display, expected)) => ClaimedBatch::Ready { display, expected },
        None if still_valid() => ClaimedBatch::Done(MoveAllOutcome {
            failed: origins.len(),
            ..MoveAllOutcome::default()
        }),
        None => ClaimedBatch::Done(cancelled()),
    }
}

fn resize_fitted(
    window: &AXUIElement,
    bounds: Rect,
    frame: Rect,
    allowed: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    if !allowed() {
        return Err(MoveError::Cancelled);
    }
    let size = CGSize::new(frame.width, frame.height);
    let fitted = fitted_frame(bounds, size);
    if (size.width, size.height) == (fitted.width, fitted.height) {
        return Ok(());
    }
    with_moves_direct_if(window, None, allowed, || {
        finish_size(window, size, fitted, allowed)
    })
}

fn can_batch_hidden(
    pid: i32,
    bounds: Rect,
    windows: &[ax::Element],
) -> Option<cg::DisplayChangeState> {
    if windows.len() < 2
        || bounds.width <= 80.0
        || bounds.height <= 80.0
        || claims::is_returning()
        || !app::is_hidden(pid)
        || !ax::is_trusted()
    {
        return None;
    }
    let layout = cg::display_change_state();
    if layout.reconfiguring
        || super::lock_shield_move_error().is_some()
        || !app_turn::take(pid, What::Pointer)
    {
        return None;
    }
    Some(layout)
}

pub(super) fn move_hidden(
    pid: i32,
    bounds: Rect,
    windows: &[ax::Element],
    still_valid: &dyn Fn() -> bool,
) -> Option<MoveAllOutcome> {
    if !still_valid() {
        return Some(cancelled());
    }
    let layout = can_batch_hidden(pid, bounds, windows)?;
    if !still_valid() {
        return Some(cancelled());
    }
    let origins = plan(pid, bounds, windows)?;
    let _moving: Vec<_> = origins.iter().map(|o| claims::moving(o.window)).collect();
    let (display, expected) = match claim_batch(&origins, bounds, still_valid) {
        ClaimedBatch::Ready { display, expected } => (display, expected),
        ClaimedBatch::Fallback => return None,
        ClaimedBatch::Done(outcome) => return Some(outcome),
    };
    let claim_live =
        |i: usize| claims::live_claim(origins[i].window) == Some((display, expected[i]));
    let current = |i: usize| {
        let id = origins[i].window;
        still_valid()
            && owns(pid, id, &windows[i])
            && claim_live(i)
            && cg::display_change_state() == layout
            && cg::display_bounds(display) == bounds
    };
    let valid = |i: usize| {
        current(i)
            && cg::listed(origins[i].window).is_none_or(|w| w.pid == pid)
            && ax::is_trusted()
            && !cg::screen_locked()
    };
    let serial_valid = |i: usize| {
        let id = origins[i].window;
        still_valid()
            && owns(pid, id, &windows[i])
            && claims::live_claim(id).is_some_and(|(d, _)| d == display)
            && cg::display_change_state() == layout
            && cg::display_bounds(display) == bounds
            && cg::listed(id).is_none_or(|w| w.pid == pid)
            && ax::is_trusted()
            && !cg::screen_locked()
    };
    let submit = |moves: &[Origin], batch_valid: &dyn Fn() -> bool| {
        let listed = cg::listed_for_pid(pid);
        if !batch_valid()
            || !app_turn::take(pid, What::Pointer)
            || !moves.iter().enumerate().all(|(i, origin)| {
                current(i)
                    && listed
                        .iter()
                        .any(|w| w.window == origin.window && w.layer == 0)
            })
            || !app::is_hidden(pid)
            || !ax::is_trusted()
            || super::lock_shield_move_error().is_some()
            || !batch_valid()
        {
            return false;
        }
        let can_commit = || {
            batch_valid()
                && cg::display_change_state() == layout
                && cg::display_bounds(display) == bounds
                && app::is_hidden(pid)
                && ax::is_trusted()
                && !cg::screen_locked()
        };
        submit_origins(pid, moves, &can_commit)
    };
    let after = std::cell::OnceCell::new();
    let read = |i: usize| {
        let id = origins[i].window;
        let window = &windows[i];
        if !current(i) {
            return None;
        }
        let listed = after.get_or_init(|| cg::listed_for_pid(pid));
        Some((*listed.iter().find(|w| w.window == id)?, ax::frame(window)?))
    };
    let resize = |i: usize, frame: Rect| {
        if !current(i) {
            return Err(MoveError::Cancelled);
        }
        resize_fitted(&windows[i], bounds, frame, &|| valid(i))
    };
    let serial = |i: usize| {
        if !current(i) {
            return Err(MoveError::Cancelled);
        }
        move_element_into_if(&windows[i], bounds, &|| serial_valid(i))
    };
    Some(place(
        Batch {
            pid,
            origins: &origins,
        },
        still_valid,
        claim_live,
        submit,
        read,
        resize,
        serial,
    ))
}

#[derive(Clone, Copy)]
struct Batch<'a> {
    pid: i32,
    origins: &'a [Origin],
}

fn place(
    batch: Batch<'_>,
    still_valid: &dyn Fn() -> bool,
    claim_live: impl Fn(usize) -> bool,
    submit: impl FnOnce(&[Origin], &dyn Fn() -> bool) -> bool,
    read: impl Fn(usize) -> Option<(Listed, Rect)>,
    resize: impl Fn(usize, Rect) -> Result<(), MoveError>,
    mut ax: impl FnMut(usize) -> Result<(), MoveError>,
) -> MoveAllOutcome {
    let Batch { pid, origins } = batch;
    if !still_valid() {
        return cancelled();
    }
    let all_claimed = || still_valid() && (0..origins.len()).all(&claim_live);
    let submitted = origins.len() >= 2 && all_claimed() && submit(origins, &all_claimed);
    let mut verified = 0;
    let mut outcome = MoveAllOutcome::default();
    for (i, origin) in origins.iter().enumerate() {
        if !still_valid() {
            outcome.cancelled = true;
            break;
        }
        if !claim_live(i) {
            outcome.failed += 1;
            continue;
        }
        let result = if submitted
            && let Some((listed, frame)) = read(i)
            && confirmed(pid, origin, listed, frame)
        {
            verified += 1;
            if !still_valid() || !claim_live(i) {
                Err(MoveError::Cancelled)
            } else {
                resize(i, frame)
            }
        } else {
            ax(i)
        };
        match result {
            Ok(()) => outcome.moved.push(origin.window),
            Err(MoveError::Cancelled) if !still_valid() => {
                outcome.cancelled = true;
                break;
            }
            Err(MoveError::ClaimNotApplied(_)) => {
                outcome.failed += 1;
                if claims::confirm_deadline()
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    break;
                }
            }
            Err(_) => outcome.failed += 1,
        }
    }
    tracing::debug!(
        pid,
        windows = origins.len(),
        submitted,
        verified,
        placed = outcome.moved.len(),
        failed = outcome.failed,
        cancelled = outcome.cancelled,
        "launch: hidden window placement"
    );
    outcome
}

fn confirmed(pid: i32, origin: &Origin, listed: Listed, frame: Rect) -> bool {
    let landed = |rect: Rect| {
        usable_frame(rect).is_some()
            && (rect.x - origin.point.x).abs() <= 0.5
            && (rect.y - origin.point.y).abs() <= 0.5
    };
    listed.pid == pid
        && listed.window == origin.window
        && listed.layer == 0
        && landed(listed.bounds)
        && landed(frame)
}

#[cfg(test)]
mod tests;
