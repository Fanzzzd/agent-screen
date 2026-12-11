use super::recovery::{app_state, wait_for};
use crate::mac::{ax, cg};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::bring_out;
use agent_screen_model::bring_out::{AppState, Undo};
use objc2_application_services::AXUIElement;

/// Why putting a window back into the Dock did not fully succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutBackError {
    /// Accessibility couldn't reach the window.
    Unavailable,
    /// The window did not minimize; it stays on the Agent Display.
    NotMinimized,
    /// The window minimized into the Dock, but restoring its old frame failed.
    FrameNotRestored,
}

impl std::fmt::Display for PutBackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PutBackError::Unavailable => {
                f.write_str("its window is gone, or on a Space Accessibility can't reach")
            }
            PutBackError::NotMinimized => f.write_str("it didn't go back into the Dock"),
            PutBackError::FrameNotRestored => {
                f.write_str("it went back into the Dock, but its old frame couldn't be restored")
            }
        }
    }
}

pub(super) struct UndoOutcome {
    minimized: bool,
    frame_restored: bool,
}

/// Put a window `bring_out` took out of the Dock back there, at `home`,
/// its frame there: hidden with its app when the app may hide
/// (`bring_out::put_back`). Blocking.
pub fn put_back(target: WindowTarget, home: Rect) -> Result<(), PutBackError> {
    let window = ax::window_element(target).ok_or(PutBackError::Unavailable)?;
    let leaving = crate::mac::claims::display_of(target.window_id).map(cg::display_bounds);
    let state = app_state(target, leaving);
    let mut undo = bring_out::put_back(&state);
    // The last read before the app hides: the user may have switched to it.
    if undo.first() == Some(&Undo::HideApp) && crate::mac::app::is_active(target.pid) {
        undo = bring_out::put_back(&AppState {
            active: true,
            ..state.clone()
        });
    }
    log::info!(
        "putting window {} back in the Dock: {undo:?}; app hidden {}, in front {}, other windows {:?}",
        target.window_id,
        state.hidden,
        state.active,
        state.others
    );
    let outcome = run_undo(target, &window, home, &undo, leaving);
    if !outcome.minimized {
        return Err(PutBackError::NotMinimized);
    }
    if !outcome.frame_restored {
        return Err(PutBackError::FrameNotRestored);
    }
    Ok(())
}

/// Do each of `undo` in turn. A step that fails doesn't send the rest on
/// blindly: `bring_out::after_failed` says what still runs, so the window
/// is never drawn on the user's screen and a late hide doesn't leave the
/// app hidden. Blocking.
pub(super) fn run_undo(
    target: WindowTarget,
    window: &AXUIElement,
    home: Rect,
    undo: &[Undo],
    agent_display: Option<Rect>,
) -> UndoOutcome {
    let pid = target.pid;
    let mut plan = undo.to_vec();
    let mut at = 0;
    let mut frame_restored = !plan.contains(&Undo::RestoreFrame);
    let mut hide_timed_out = false;
    while let Some(step) = plan.get(at).copied() {
        let done = match step {
            Undo::HideApp => {
                crate::mac::app::hide(pid);
                let ok = wait_for(|| crate::mac::app::is_hidden(pid));
                if !ok {
                    hide_timed_out = true;
                }
                ok
            }
            Undo::RestoreFrame => {
                let ok = ax::restore_frame(window, home) || ax::restore_frame(window, home);
                if ok {
                    frame_restored = true;
                }
                ok
            }
            Undo::Minimize => {
                ax::is_minimized(window)
                    || (ax::set_minimized(window, true) && wait_for(|| ax::is_minimized(window)))
            }
            Undo::ShowApp => {
                let mut ok = ensure_unhidden(pid);
                if ok && hide_timed_out {
                    // A hide that timed out earlier can still land right after
                    // the first visible read; settle briefly and unhide again
                    // if the app flips hidden.
                    for _ in 0..4 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        if crate::mac::app::is_hidden(pid) {
                            ok = ensure_unhidden(pid);
                            if !ok {
                                break;
                            }
                        }
                    }
                }
                ok
            }
        };
        if done {
            at += 1;
            continue;
        }
        log::warn!("window {}: {step:?} didn't take", target.window_id);
        let on_agent_display =
            agent_display.is_some_and(|b| ax::frame(window).is_some_and(|f| b.contains(f.mid())));
        plan = bring_out::after_failed(&plan, at, on_agent_display);
        at = 0;
    }
    // In the Dock it is on no display, and the window list gives a
    // minimized window no frame to see it leave by: its claim goes now.
    let minimized = ax::is_minimized(window);
    if minimized && crate::mac::claims::display_of(target.window_id).is_some() {
        crate::mac::claims::release(target.window_id);
    }
    UndoOutcome {
        minimized,
        frame_restored,
    }
}

/// Ask `pid` to unhide and wait until it reads visible, retrying once.
fn ensure_unhidden(pid: i32) -> bool {
    crate::mac::app::unhide(pid);
    wait_for(|| !crate::mac::app::is_hidden(pid)) || {
        crate::mac::app::unhide(pid);
        wait_for(|| !crate::mac::app::is_hidden(pid))
    }
}
