//! The session's own window an action names: where it is, and its keys.

use super::find_target_window;
use crate::core::display::LinuxDisplay;
use agent_screen_mcp::protocol::OwnWindowRequest;
use anyhow::{Result, bail};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Gives `window` the keyboard focus before keys meant for it go out, as the
/// virtual keyboard types into whichever window has it. Blocking.
pub(crate) fn focus_for_keys(display: &LinuxDisplay, window: i64) -> Result<()> {
    let focused = || -> Result<bool> {
        let windows = display.windows()?;
        let Some(target) = windows.iter().find(|w| w.id == window) else {
            bail!(
                "nothing was sent: no window {window} on display {}",
                display.id
            );
        };
        Ok(target.focused)
    };
    if focused()? {
        return Ok(());
    }
    {
        let compositor = display.compositor.lock();
        if display.is_in_takeover() {
            bail!(
                "nothing was sent: the user took over display {}",
                display.id
            );
        }
        compositor.place_window(window, None, None, None, None)?;
    }
    for _ in 0..20 {
        if focused()? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    bail!("nothing was sent: window {window} didn't take the keyboard focus")
}

/// The window `asked` names on the session's `displays`, oldest first. Fails
/// when a display can't be read, as the window may be there.
pub(crate) fn own_window(
    displays: &[Arc<LinuxDisplay>],
    asked: &OwnWindowRequest,
) -> Result<Map<String, Value>> {
    let mut have = Vec::new();
    for display in displays {
        let windows = display.windows()?;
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
