use super::lanes::in_window_lane;
use super::presence::on_display;
use crate::mac::aerospace::AeroSpace;
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};

/// Move document windows that grew past the display's edges, such as
/// Calculator switching to Scientific, or under the strip that holds the
/// user's menu bar, as a zoomed window does, back inside. True when one
/// moved.
pub(crate) fn keep_inside(display: DisplayId) -> bool {
    let area = cg::display_bounds(display);
    let local = crate::model::usable_area(
        Rect::new(0.0, 0.0, area.width, area.height),
        crate::mac::menubar_height(display),
    );
    let mut moved = false;
    for window in on_display(display)
        .into_iter()
        .filter(|w| w.layer == 0 && !w.off_display)
    {
        let kept = window.bounds.kept_inside(&local);
        if kept != window.bounds {
            moved |= ax::set_frame(window.target, kept.offset(area.x, area.y)).is_ok();
        }
    }
    moved
}

/// Pull `target` inside `display`'s usable area if it overflows, serialized on
/// `target`'s move lane and re-checking `still_valid()` before and inside the
/// AX frame write so an ownership change stops the resize (#413). Blocking.
pub(crate) fn keep_inside_window_if(
    display: DisplayId,
    target: WindowTarget,
    still_valid: impl Fn() -> bool,
) -> bool {
    in_window_lane(target.window_id, || {
        if !still_valid() {
            return false;
        }
        let area = cg::display_bounds(display);
        let local = crate::model::usable_area(
            Rect::new(0.0, 0.0, area.width, area.height),
            crate::mac::menubar_height(display),
        );
        let Some(window) = on_display(display)
            .into_iter()
            .find(|w| w.target == target && w.layer == 0 && !w.off_display)
        else {
            return false;
        };
        let kept = window.bounds.kept_inside(&local);
        if kept == window.bounds || !still_valid() {
            return false;
        }
        ax::set_frame_asked_if(target, kept.offset(area.x, area.y), &still_valid).is_ok()
    })
}

/// Put a window going back to the user at `frame`, the frame
/// `cg::return_to` checked: filed by AeroSpace on the monitor `screen_name`
/// names, which lays it out itself, otherwise at exactly `frame`.
pub(crate) fn place_returning(
    target: WindowTarget,
    frame: Rect,
    screen_name: Option<&str>,
) -> Result<(), String> {
    place_with(
        target,
        screen_name,
        || true,
        |still_valid| ax::set_frame_into_if(target, frame, still_valid),
    )
}

pub(crate) fn place_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    place_with(target, screen_name, still_valid, |still_valid| {
        ax::move_into_if(target, cg::display_bounds(display), still_valid)
    })
}

/// Have AeroSpace file the window under the monitor `screen_name` names,
/// without a move of our own when it doesn't manage it or refuses.
pub(super) fn file_if(
    target: WindowTarget,
    screen_name: &str,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    place_with(target, Some(screen_name), still_valid, |_| {
        Err(ax::MoveError::Rejected)
    })
}

/// AeroSpace's move to the monitor `screen_name` names when it manages the
/// window, otherwise or when it refuses, `direct`.
fn place_with<V: Fn() -> bool>(
    target: WindowTarget,
    screen_name: Option<&str>,
    still_valid: V,
    direct: impl Fn(&dyn Fn() -> bool) -> Result<(), ax::MoveError>,
) -> Result<(), String> {
    if !still_valid() {
        return Err("the display ended".into());
    }
    let pid_matches = || cg::listed(target.window_id).is_some_and(|w| w.pid == target.pid);
    if pid_matches()
        && !crate::mac::aerospace::ignores_now()
        && let Some(aerospace) = AeroSpace::current()
        && let Some(name) = screen_name
        && let Ok(Some(monitor)) = aerospace.monitor_id(name)
    {
        if !still_valid() {
            return Err("the display ended".into());
        }
        // AeroSpace doesn't manage panels, such as an Open panel, and
        // learns of a new window a moment late: move those directly. Run the
        // CG PID check BEFORE the final `still_valid()` ownership check (#413).
        let aero_valid = || pid_matches() && still_valid();
        let moving = crate::mac::claims::moving(target.window_id);
        let Err(refused) = aerospace.move_to_monitor_if(target.window_id, &monitor, aero_valid)
        else {
            return Ok(());
        };
        drop(moving);
        if !still_valid() {
            return Err("the display ended".into());
        }
        return direct(&still_valid)
            .map_err(|e| format!("AeroSpace refused ({refused}) and Accessibility refused ({e})"));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    direct(&still_valid).map_err(|e| format!("Accessibility refused: {e}"))
}
