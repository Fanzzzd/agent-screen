//! Held Viewer presses on window-backed phones: a press stays bound to the
//! window that received it until it is lifted, even when a later lookup
//! fails or finds several windows.

use super::super::DirectInput;
use super::PhoneWindow;
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

/// Per phone: the target holding the press and the press's last point.
type PressMap<T> = HashMap<PhoneId, (T, (f64, f64))>;

fn pressed_windows() -> &'static Mutex<PressMap<PhoneWindow>> {
    static PRESSED: OnceLock<Mutex<PressMap<PhoneWindow>>> = OnceLock::new();
    PRESSED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Dispatch `input` using `resolve_live` for new presses while keeping any
/// in-progress drag and release bound to the exact target that received
/// `PointerDown`, so mid-gesture ambiguity never leaves a mouse button pressed.
///
/// The map lock is held ONLY for the short lookup/update, NEVER across
/// `resolve_live` or `send`, so a slow `simctl` call on one phone never blocks
/// the UI or other phones.
fn dispatch_with_press_tracking<T: Copy>(
    pressed: &Mutex<PressMap<T>>,
    phone_id: &str,
    input: DirectInput,
    resolve_live: impl FnOnce() -> Result<T, String>,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) -> Result<(), String> {
    match input {
        DirectInput::PointerDown { x, y, .. } => {
            let target = resolve_live()?;
            send(target, input)?;
            pressed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(phone_id.to_string(), (target, (x, y)));
            Ok(())
        }
        DirectInput::PointerDrag { x, y } => {
            let active = {
                let mut g = pressed.lock().unwrap_or_else(PoisonError::into_inner);
                g.get_mut(phone_id).map(|entry| {
                    entry.1 = (x, y);
                    entry.0
                })
            };
            let Some(target) = active else {
                return Ok(());
            };
            send(target, input)
        }
        DirectInput::PointerUp { .. } => {
            let active = pressed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(phone_id)
                .map(|(target, _)| target);
            let Some(target) = active else {
                return Ok(());
            };
            send(target, input)
        }
        DirectInput::Scroll { .. } => {
            let target = resolve_live()?;
            send(target, input)
        }
    }
}

/// Pop any active tracked press for `phone_id` and release it at its last
/// tracked point via `send`.
fn release_tracked_press<T: Copy>(
    pressed: &Mutex<PressMap<T>>,
    phone_id: &str,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) {
    let active = pressed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(phone_id);
    if let Some((entry, (x, y))) = active
        && let Err(err) = send(
            entry,
            DirectInput::PointerUp {
                x,
                y,
                click_count: 1,
            },
        )
    {
        log::warn!("phone: failed to release tracked press for {phone_id}: {err}");
    }
}

/// Real-time Viewer pointer and scroll input for a window-backed phone.
/// A press looks its window up with `find`; its drags and release go to
/// that same window.
pub(crate) fn live_input(
    info: &PhoneInfo,
    input: DirectInput,
    find: impl FnOnce() -> Result<PhoneWindow, String>,
) -> Result<(), String> {
    dispatch_with_press_tracking(pressed_windows(), &info.id, input, find, |window, input| {
        window.send(input)
    })
}

/// Lift the press `phone_id` holds, if any, at its last point. Runs on the
/// phone's Viewer input queue, after every input queued before it.
pub(crate) fn release_held_press(phone_id: &str) {
    release_tracked_press(pressed_windows(), phone_id, |window, input| {
        window.send(input)
    });
}

/// Best-effort release of an already-dispatched Viewer press when `phone_id`
/// dropped out of `core.phones` before the user lifted the mouse button.
/// Runs on the phone's FIFO input thread.
pub(crate) fn release_direct_press(phone_id: &str, x: f64, y: f64, click_count: i64) {
    let active = pressed_windows()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(phone_id);
    if let Some((window, _)) = active
        && let Err(err) = window.send(DirectInput::PointerUp { x, y, click_count })
    {
        log::warn!("phone: failed to release held direct press for {phone_id}: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_press_releases_original_target_even_if_lookup_becomes_ambiguous() {
        let pressed = Mutex::new(HashMap::new());
        let mut sent: Vec<(u32, &'static str)> = Vec::new();
        let tag = |i: &DirectInput| match i {
            DirectInput::PointerDown { .. } => "down",
            DirectInput::PointerDrag { .. } => "drag",
            DirectInput::PointerUp { .. } => "up",
            DirectInput::Scroll { .. } => "scroll",
        };

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || {
                assert!(pressed.try_lock().is_ok());
                Ok(77u32)
            },
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 15.0, y: 25.0 },
            || Err("ambiguous".into()),
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 15.0,
                y: 25.0,
                click_count: 1,
            },
            || Err("ambiguous".into()),
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 18.0, y: 28.0 },
            || Ok(99u32),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 15.0,
                y: 25.0,
                click_count: 1,
            },
            || Ok(99u32),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        let err = dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || Err("ambiguous".into()),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err, "ambiguous");
        assert_eq!(sent, vec![(77, "down"), (77, "drag"), (77, "up")]);
        assert!(pressed.lock().unwrap().is_empty());
    }

    #[test]
    fn disconnect_cleanup_releases_held_press_and_blocks_late_events_on_replacement() {
        let pressed = Mutex::new(HashMap::new());
        let mut sent: Vec<(u32, &'static str, f64, f64)> = Vec::new();
        let record = |sent: &mut Vec<(u32, &'static str, f64, f64)>, t: u32, i: DirectInput| {
            match i {
                DirectInput::PointerDown { x, y, .. } => sent.push((t, "down", x, y)),
                DirectInput::PointerDrag { x, y } => sent.push((t, "drag", x, y)),
                DirectInput::PointerUp { x, y, .. } => sent.push((t, "up", x, y)),
                DirectInput::Scroll { x, y, .. } => sent.push((t, "scroll", x, y)),
            }
            Ok(())
        };

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || Ok(77u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 40.0, y: 55.0 },
            || Err("should not resolve".into()),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();

        release_tracked_press(&pressed, "ios-sim:udid-1", |t, i| record(&mut sent, t, i));

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 42.0, y: 58.0 },
            || Ok(99u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 42.0,
                y: 58.0,
                click_count: 1,
            },
            || Ok(99u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();

        assert_eq!(
            sent,
            vec![
                (77, "down", 10.0, 20.0),
                (77, "drag", 40.0, 55.0),
                (77, "up", 40.0, 55.0),
            ]
        );
        assert!(pressed.lock().unwrap().is_empty());
    }
}
