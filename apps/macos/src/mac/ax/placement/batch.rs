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

#[repr(C)]
struct Origin {
    window: u32,
    point: CGPoint,
}

unsafe extern "C" {
    fn SSSubmitWindowOrigins(pid: i32, origins: *const Origin, count: usize) -> bool;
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

pub(super) fn move_hidden(
    pid: i32,
    bounds: Rect,
    windows: &[ax::Element],
    still_valid: &dyn Fn() -> bool,
) -> Option<MoveAllOutcome> {
    if !still_valid() {
        return Some(cancelled());
    }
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
    if !still_valid() {
        return Some(cancelled());
    }
    let origins = plan(pid, bounds, windows)?;
    let _moving: Vec<_> = origins.iter().map(|o| claims::moving(o.window)).collect();
    for origin in &origins {
        if !still_valid() {
            return Some(cancelled());
        }
        match claims::moving_into(origin.window, bounds) {
            Ok(MoveClaim::Claim) => {}
            Ok(MoveClaim::Leave | MoveClaim::Refuse) => return None,
            Err(_) => {
                if claims::confirm_deadline()
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    return Some(MoveAllOutcome {
                        failed: 1,
                        ..MoveAllOutcome::default()
                    });
                }
                return None;
            }
        }
    }
    let display = claims::display_of(origins[0].window)?;
    let current = |i: usize| {
        let id = origins[i].window;
        still_valid()
            && owns(pid, id, &windows[i])
            && claims::display_of(id) == Some(display)
            && cg::display_change_state() == layout
            && cg::display_bounds(display) == bounds
    };
    let submit = |moves: &[Origin]| {
        let listed = cg::listed_for_pid(pid);
        if !still_valid()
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
            || !still_valid()
        {
            return false;
        }
        // SAFETY: Origin matches SSWindowOrigin and the synchronous call borrows the slice.
        unsafe { SSSubmitWindowOrigins(pid, moves.as_ptr(), moves.len()) }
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
    let valid = |i: usize| {
        current(i)
            && cg::listed(origins[i].window).is_none_or(|w| w.pid == pid)
            && ax::is_trusted()
            && !cg::screen_locked()
    };
    let resize = |i: usize, frame: Rect| {
        let size = CGSize::new(frame.width, frame.height);
        let fitted = fitted_frame(bounds, size);
        if (size.width, size.height) == (fitted.width, fitted.height) {
            return Ok(());
        }
        let window = &windows[i];
        let allowed = || valid(i);
        with_moves_direct_if(window, None, &allowed, || {
            finish_size(window, size, fitted, &allowed)
        })
    };
    let serial = |i: usize| move_element_into_if(&windows[i], bounds, &|| valid(i));
    Some(place(
        pid,
        &origins,
        still_valid,
        submit,
        read,
        resize,
        serial,
    ))
}

fn place(
    pid: i32,
    origins: &[Origin],
    still_valid: &dyn Fn() -> bool,
    submit: impl FnOnce(&[Origin]) -> bool,
    read: impl Fn(usize) -> Option<(Listed, Rect)>,
    resize: impl Fn(usize, Rect) -> Result<(), MoveError>,
    mut ax: impl FnMut(usize) -> Result<(), MoveError>,
) -> MoveAllOutcome {
    if !still_valid() {
        return cancelled();
    }
    let submitted = origins.len() >= 2 && submit(origins);
    let mut verified = 0;
    let mut outcome = MoveAllOutcome::default();
    for (i, origin) in origins.iter().enumerate() {
        if !still_valid() {
            outcome.cancelled = true;
            break;
        }
        let result = if submitted
            && let Some((listed, frame)) = read(i)
            && confirmed(pid, origin, listed, frame)
        {
            verified += 1;
            resize(i, frame)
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
