//! The session's own window an action names: where it is, and its keys.

use super::find_target_window;
use crate::core::display::LinuxDisplay;
use crate::linux::input::{CANCEL_SLICE, Ready, TaskCancel};
use crate::linux::sway_ipc::SwayWindow;
use crate::linux::sway_query::{focus_until, read_windows_until};
use agent_screen_mcp::protocol::OwnWindowRequest;
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long Sway may take for each answer. Other input to the display waits.
const ANSWERS: Duration = Duration::from_millis(500);
/// How long a window may take to get the focus once Sway was told.
const TAKES_FOCUS: Duration = Duration::from_millis(200);

/// Gives `window` the keyboard focus right before keys meant for it go out, as
/// the virtual keyboard types into whichever window has it.
pub(crate) fn focused_first(sway_socket: PathBuf, window: i64) -> Ready {
    Box::new(move |cancel: &TaskCancel<'_>| {
        let focused = || -> Result<bool> {
            let windows = read_windows_until(&sway_socket, Instant::now() + ANSWERS, cancel)?;
            let Some(target) = windows.iter().find(|w| w.id == window) else {
                bail!("nothing was sent: window {window} isn't on this display");
            };
            Ok(target.focused)
        };
        if focused()? {
            return Ok(());
        }
        focus_until(&sway_socket, window, Instant::now() + ANSWERS, cancel)?;
        let told = Instant::now();
        while !focused()? {
            if told.elapsed() > TAKES_FOCUS {
                bail!("nothing was sent: window {window} didn't take the keyboard focus");
            }
            std::thread::sleep(CANCEL_SLICE);
        }
        Ok(())
    })
}

/// The windows of `display`, the one with the focus first and then from the
/// top down. Sway lists floating windows from the bottom up, after the tiled
/// ones they cover.
pub(crate) fn front_first(display: &LinuxDisplay) -> Result<Vec<SwayWindow>> {
    let mut windows = display.windows()?;
    windows.reverse();
    windows.sort_by_key(|w| (!w.focused, !w.floating));
    Ok(windows)
}

/// The window `asked` names on the session's `displays`, oldest first. Fails
/// when a display can't be read, as the window may be there.
pub(crate) fn own_window(
    displays: &[Arc<LinuxDisplay>],
    asked: &OwnWindowRequest,
) -> Result<Map<String, Value>> {
    let mut have = Vec::new();
    for display in displays {
        let windows = front_first(display)?;
        let app = asked.own_window_of.as_deref();
        if let Some(window) = find_target_window(&windows, asked.own_window, app) {
            let front = windows.first().map(|w| w.id);
            have.push((i64::from(display.id), (window.id, front)));
        }
    }
    let found = the_one(&have, asked.first_display, asked.own_window.is_none());
    Ok(found.map_or_else(Map::new, |(display, (window, front))| {
        Map::from_iter([
            ("displayId".into(), json!(display)),
            ("windowId".into(), json!(window)),
            ("frontWindowId".into(), json!(front)),
        ])
    }))
}

/// Which of the displays that `have` a window asked for is meant. Each display
/// numbers its windows itself, so two may share a number: then only `first`
/// will do, unless `any` does.
fn the_one<T: Copy>(have: &[(i64, T)], first: Option<i64>, any: bool) -> Option<(i64, T)> {
    let preferred = have.iter().find(|(id, _)| Some(*id) == first);
    let other = have.last().filter(|_| any || have.len() == 1);
    preferred.or(other).copied()
}

#[test]
fn a_window_number_two_displays_share_means_the_one_worked_on() {
    let both = [(3, 'a'), (4, 'b')];
    assert_eq!(the_one(&both, Some(3), false), Some((3, 'a')));
    assert_eq!(the_one(&both, Some(9), false), None);
    assert_eq!(the_one(&both, None, true), Some((4, 'b')));
    assert_eq!(the_one(&both[..1], Some(4), false), Some((3, 'a')));
    assert_eq!(the_one::<char>(&[], Some(4), true), None);
}
