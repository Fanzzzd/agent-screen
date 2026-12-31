//! User-initiated, non-activating moves between the desktop and an Agent Display.
use super::backend::HostBackend;
use super::elements::ElementTable;
use super::press::release_windows;
use super::queue::{InputQueueState, withdraw_input_to};
use super::{
    CoreError, DisplayRegistry, ManagedDisplay, WindowsCore, ensure_isolated_virtual_display,
};
use crate::win::ccd::{ActiveDisplay, ScreenRect, find_by_target};
use crate::win::uia::ACTION_TIMEOUT;
use crate::win::windows::{Placement, WindowInfo, window_belongs_to_display};
use parking_lot::{Mutex, RwLockWriteGuard};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub(crate) struct Home {
    pid: u32,
    class_name: String,
    bounds: ScreenRect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transfer {
    Give,
    TakeBack,
}

fn centered(bounds: ScreenRect, within: ScreenRect) -> ScreenRect {
    let w = bounds.width.min(within.width);
    let h = bounds.height.min(within.height);
    ScreenRect::new(
        within
            .x
            .saturating_add(((within.width - w) / 2).cast_signed()),
        within
            .y
            .saturating_add(((within.height - h) / 2).cast_signed()),
        w,
        h,
    )
}

fn same_window(home: &Home, w: &WindowInfo) -> bool {
    w.pid == home.pid && w.class_name == home.class_name
}

impl WindowsCore {
    pub(super) fn display_for_transfer(&self, id: u64) -> Result<ManagedDisplay, CoreError> {
        self.registry
            .lock()
            .displays
            .get(&id)
            .cloned()
            .ok_or_else(|| CoreError::not_found("display ended"))
    }

    fn topology(
        &self,
        display: &ManagedDisplay,
    ) -> Result<(ScreenRect, Vec<ActiveDisplay>), CoreError> {
        let active = self
            .backend
            .query_active_displays()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        let live = find_by_target(&active, display.adapter_luid, display.target_id)
            .ok_or_else(|| CoreError::not_found("display disconnected"))?;
        ensure_isolated_virtual_display(live, &active)?;
        let bounds = live.bounds;
        Ok((bounds, user_displays(&self.registry, active)))
    }

    pub(crate) fn transfer_candidates(
        &self,
        id: u64,
        direction: Transfer,
    ) -> Result<Vec<WindowInfo>, CoreError> {
        let display = self.display_for_transfer(id)?;
        let (bounds, users) = self.topology(&display)?;
        let mut windows = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        let handed: HashSet<u64> = {
            let reg = self.registry.lock();
            let given = reg.displays.values().flat_map(|d| d.handovers.keys());
            given.copied().collect()
        };
        windows.retain(|w| {
            let named = !w.title.trim().is_empty();
            if !w.visible || w.minimized || w.cloaked || w.pid == 0 || w.pid == std::process::id() {
                return false;
            }
            match direction {
                Transfer::Give => {
                    named
                        && users
                            .iter()
                            .any(|s| window_belongs_to_display(w.bounds, s.bounds))
                        && self.check_target_policy(w.pid).is_ok_and(|p| !p.protected)
                }
                Transfer::TakeBack => {
                    // An app may clear the title of a window it was given with.
                    (named || handed.contains(&w.hwnd))
                        && window_belongs_to_display(w.bounds, bounds)
                        && matches!(self.backend.is_process_elevated(w.pid), Ok(false))
                }
            }
        });
        Ok(windows)
    }

    /// Each window with the name of its app, such as `notepad`.
    pub(crate) fn with_app_names(&self, windows: Vec<WindowInfo>) -> Vec<(WindowInfo, String)> {
        let name = |w: &WindowInfo| {
            let image = self.backend.process_image_name(w.pid).unwrap_or_default();
            let file = image.rsplit(['\\', '/']).next().unwrap_or_default();
            let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
            if stem.is_empty() {
                w.class_name.clone()
            } else {
                stem.to_owned()
            }
        };
        windows
            .into_iter()
            .map(|w| {
                let app = name(&w);
                (w, app)
            })
            .collect()
    }

    pub(crate) fn transfer_window(
        &self,
        id: u64,
        direction: Transfer,
        choice: &WindowInfo,
    ) -> Result<(), CoreError> {
        let mut revision = self.interrupt_input(|| {
            if direction == Transfer::TakeBack {
                self.stop_display_input(id);
            }
        });
        // The app may take a while to let go, and the user may move the window meanwhile.
        release_windows(
            &self.backend,
            &self.registry,
            &self.elements,
            &[choice.hwnd],
        );
        let w = self
            .transfer_candidates(id, direction)?
            .into_iter()
            .find(|w| match direction {
                Transfer::Give => w == choice,
                // A title may change by the second; the window is still the same.
                Transfer::TakeBack => {
                    (w.hwnd, w.pid, &w.class_name) == (choice.hwnd, choice.pid, &choice.class_name)
                }
            })
            .ok_or_else(|| CoreError::forbidden("window changed since selection"))?;
        let display = self.display_for_transfer(id)?;
        let (bounds, users) = self.topology(&display)?;
        let target = match direction {
            Transfer::Give
                if users
                    .iter()
                    .any(|s| window_belongs_to_display(w.bounds, s.bounds)) =>
            {
                centered(w.bounds, bounds)
            }
            Transfer::TakeBack if window_belongs_to_display(w.bounds, bounds) => {
                let reg = self.registry.lock();
                let home = reg.displays.values().find_map(|d| d.handovers.get(&w.hwnd));
                return_target(home, &w, &users)?
            }
            _ => return Err(CoreError::forbidden("display layout changed")),
        };
        *revision = revision.wrapping_add(1);
        wait_for_actions(self.backend.as_ref(), &self.elements, w.hwnd);
        self.elements.lock().retire_windows([w.hwnd]);
        let placed = self
            .backend
            .place_window_no_activate(w.hwnd, target)
            .map_err(|e| CoreError::failed(e.to_string()))?;
        if direction == Transfer::Give {
            let mut reg = self.registry.lock();
            for d in reg.displays.values_mut() {
                d.handovers.remove(&w.hwnd);
            }
            let Some(d) = reg.displays.get_mut(&id) else {
                drop(reg);
                self.backend.place_window_no_activate(w.hwnd, w.bounds).ok();
                return Err(CoreError::not_found("display ended"));
            };
            d.handovers.insert(
                w.hwnd,
                Home {
                    pid: w.pid,
                    class_name: w.class_name.clone(),
                    bounds: w.bounds,
                },
            );
        }
        if placed == Placement::Queued {
            self.leave_to_user(id, direction, &w, target);
            return Err(CoreError::failed(
                "the app stopped responding; its window goes to the user once it answers",
            ));
        }
        let moved = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?
            .into_iter()
            .find(|v| v.hwnd == w.hwnd && v.pid == w.pid && v.class_name == w.class_name)
            .ok_or_else(|| CoreError::not_found("window closed during transfer"))?;
        let landed = match direction {
            Transfer::Give => window_belongs_to_display(moved.bounds, bounds),
            Transfer::TakeBack => users
                .iter()
                .any(|s| window_belongs_to_display(moved.bounds, s.bounds)),
        };
        if !landed {
            self.backend.place_window_no_activate(w.hwnd, w.bounds).ok();
            let back = self.backend.inspect_window(w.hwnd).is_none_or(|now| {
                users
                    .iter()
                    .any(|s| window_belongs_to_display(now.bounds, s.bounds))
            });
            if direction == Transfer::Give && back {
                forget_handovers(&self.registry, id, &[w.hwnd]);
            }
            return Err(CoreError::failed("window rejected placement"));
        }
        let mut reg = self.registry.lock();
        reg.returning.remove(&w.hwnd);
        for d in reg.displays.values_mut() {
            d.authorized_windows.remove(&w.hwnd);
            if d.focused_window == Some(w.hwnd) {
                d.focused_window = None;
            }
            // The window may have moved here from the display it was given to.
            if direction == Transfer::TakeBack {
                d.handovers.remove(&w.hwnd);
            }
        }
        let d = reg
            .displays
            .get_mut(&id)
            .ok_or_else(|| CoreError::not_found("display ended"))?;
        if direction == Transfer::Give {
            d.focused_window = Some(w.hwnd);
        }
        drop(reg);
        withdraw_input_to(&self.queue_state, &[w.hwnd]);
        if direction == Transfer::TakeBack {
            self.revoke_display_input(id);
        }
        Ok(())
    }

    /// Keep agents off a window whose app hung during its move, until it is with the user.
    fn leave_to_user(&self, id: u64, direction: Transfer, w: &WindowInfo, target: ScreenRect) {
        let bounds = match direction {
            Transfer::Give => {
                // Moves run in order, so this one undoes the one that is still waiting.
                self.backend.return_window(w.hwnd, w.bounds).ok();
                w.bounds
            }
            Transfer::TakeBack => target,
        };
        let home = Home {
            pid: w.pid,
            class_name: w.class_name.clone(),
            bounds,
        };
        self.registry.lock().returning.insert(w.hwnd, home);
        withdraw_input_to(&self.queue_state, &[w.hwnd]);
        if direction == Transfer::TakeBack {
            self.revoke_display_input(id);
        }
    }

    /// Lock window placement. `interrupt` runs until running agent input, such as a
    /// held key, lets go of its read lock.
    fn interrupt_input(&self, interrupt: impl Fn()) -> RwLockWriteGuard<'_, u64> {
        loop {
            interrupt();
            if let Some(guard) = self.placement.try_write_for(Duration::from_millis(50)) {
                return guard;
            }
        }
    }

    /// The windows agents may see: every one except those on their way back to the user.
    pub(super) fn agent_windows(&self) -> Result<Vec<WindowInfo>, CoreError> {
        let (mut windows, returning) = self.windows_and_returning()?;
        windows.retain(|w| !returning.contains(&w.hwnd));
        Ok(windows)
    }

    /// Every window, and which ones are on their way back to the user.
    pub(super) fn windows_and_returning(
        &self,
    ) -> Result<(Vec<WindowInfo>, HashSet<u64>), CoreError> {
        let mut returning = self.registry.lock().returning.clone();
        if !returning.is_empty() {
            let active = self
                .backend
                .query_active_displays()
                .map_err(|e| CoreError::failed(e.to_string()))?;
            let users = user_displays(&self.registry, active);
            let backend = self.backend.as_ref();
            let (away, arrived): (HashMap<_, _>, HashMap<_, _>) =
                returning.into_iter().partition(|(hwnd, home)| {
                    let exists = backend.inspect_window(*hwnd);
                    let moving = backend.is_moving(*hwnd);
                    exists.is_some_and(|w| same_window(home, &w) && moving)
                        || away_from_user(backend, &users, *hwnd, home).is_some()
                });
            let mut reg = self.registry.lock();
            reg.returning.retain(|hwnd, _| !arrived.contains_key(hwnd));
            returning = away;
        }
        let windows = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        Ok((windows, returning.into_keys().collect()))
    }

    pub(super) fn restore_handovers(&self, d: &ManagedDisplay) -> Result<(), CoreError> {
        if d.handovers.is_empty() {
            return Ok(());
        }
        self.stop_display_input(d.display_id);
        return_windows(
            &self.backend,
            &self.registry,
            &self.elements,
            &self.queue_state,
            d,
        )
    }

    pub(super) fn return_on_disconnect(&self, d: &ManagedDisplay) {
        if let Err(err) = self.restore_handovers(d) {
            tracing::warn!(display_id=d.display_id,%err,"could not restore handed-over windows before disconnect");
        }
    }
}

/// The window from `home`, while it exists and is on no User Display.
fn away_from_user(
    backend: &dyn HostBackend,
    users: &[ActiveDisplay],
    hwnd: u64,
    home: &Home,
) -> Option<WindowInfo> {
    backend.inspect_window(hwnd).filter(|w| {
        let with_user = users
            .iter()
            .any(|s| window_belongs_to_display(w.bounds, s.bounds));
        same_window(home, w) && !with_user
    })
}

/// Let an element action that is still running reach its app before the window moves. An app
/// that answers runs it at once, and one still busy with it after that shows a dialog and
/// has taken it. What an action has not done by then, it never does. A click also gets its
/// button up. An app that hangs also fails the move.
fn wait_for_actions(backend: &dyn HostBackend, elements: &Mutex<ElementTable>, hwnd: u64) {
    let deadline = Instant::now() + Duration::from_millis(500);
    while elements.lock().is_acting(backend, hwnd) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let withdrawn = elements.lock().revoke_actions(backend, hwnd);
    for out in withdrawn {
        out.withdraw();
    }
    // A click lets go now, within the limit the platform gives a release.
    // Bound the wait so a hung UIA provider cannot block Take Back indefinitely.
    let release_by = Instant::now() + ACTION_TIMEOUT;
    while elements.lock().holds_button(backend, hwnd) && Instant::now() < release_by {
        std::thread::sleep(Duration::from_millis(10));
    }
    let abandoned = elements.lock().abandon_actions(backend, hwnd);
    for (window, press) in abandoned.holds {
        backend.cancel_press(window, press);
    }
    for (out, sent) in abandoned.deliveries {
        out.finalize(sent);
    }
}

/// Return every window handed to `d` that is not on a User Display.
pub(super) fn return_windows(
    backend: &Arc<dyn HostBackend>,
    registry: &Mutex<DisplayRegistry>,
    elements: &Arc<Mutex<ElementTable>>,
    queue_state: &Mutex<InputQueueState>,
    d: &ManagedDisplay,
) -> Result<(), CoreError> {
    elements.lock().retire_windows(d.handovers.keys().copied());
    let handed: Vec<u64> = d.handovers.keys().copied().collect();
    release_windows(backend, registry, elements, &handed);
    // The display itself may already be gone or mirrored; only where the windows are counts.
    let active = backend
        .query_active_displays()
        .map_err(|e| CoreError::failed(e.to_string()))?;
    let users = user_displays(registry, active);
    let mut result = Ok(());
    let (mut settled, mut queued) = (Vec::new(), Vec::new());
    for (hwnd, home) in &d.handovers {
        let away = || away_from_user(backend.as_ref(), &users, *hwnd, home);
        // A drag that still moves the window may take it back off the user's display. Asked
        // first: where the window is counts only once no move is left.
        let astray = if backend.is_moving(*hwnd) {
            let window = backend.inspect_window(*hwnd);
            window.filter(|w| same_window(home, w))
        } else {
            away()
        };
        let Some(w) = astray else {
            settled.push(*hwnd);
            continue;
        };
        let target = match return_target(Some(home), &w, &users) {
            Ok(target) => target,
            Err(err) => {
                result = Err(err);
                continue;
            }
        };
        wait_for_actions(backend.as_ref(), elements, w.hwnd);
        match backend.return_window(w.hwnd, target) {
            Ok(Placement::Queued) => {
                registry.lock().returning.insert(*hwnd, home.clone());
                queued.push(*hwnd);
            }
            Ok(Placement::Done) if away().is_none() => settled.push(*hwnd),
            Ok(Placement::Done) => {
                result = Err(CoreError::failed("window rejected placement"));
            }
            Err(err) => result = Err(CoreError::failed(err.to_string())),
        }
    }
    withdraw_input_to(queue_state, &[&settled[..], &queued[..]].concat());
    forget_handovers(registry, d.display_id, &settled);
    result
}

fn forget_handovers(registry: &Mutex<DisplayRegistry>, id: u64, windows: &[u64]) {
    if let Some(d) = registry.lock().displays.get_mut(&id) {
        d.handovers.retain(|hwnd, _| !windows.contains(hwnd));
    }
}

fn user_displays(
    registry: &Mutex<DisplayRegistry>,
    mut active: Vec<ActiveDisplay>,
) -> Vec<ActiveDisplay> {
    let registry = registry.lock();
    active.retain(|s| {
        !registry
            .agent_screens
            .contains(&(s.adapter_luid, s.target_id))
    });
    active
}

fn return_target(
    home: Option<&Home>,
    w: &WindowInfo,
    users: &[ActiveDisplay],
) -> Result<ScreenRect, CoreError> {
    if let Some(home) = home.filter(|h| same_window(h, w))
        && users
            .iter()
            .any(|s| window_belongs_to_display(home.bounds, s.bounds))
    {
        return Ok(home.bounds);
    }
    users
        .iter()
        .find(|s| s.primary)
        .map(|s| centered(w.bounds, s.bounds))
        .ok_or_else(|| CoreError::not_found("primary display unavailable"))
}
