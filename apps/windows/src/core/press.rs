//! The button an agent holds down on a display, and how input is posted to its windows.

use super::backend::HostBackend;
use super::elements::{ElementTable, Outgoing};
use super::input::display_point_to_screen;
use super::queue::TargetPolicy;
use super::routing::{InputRoute, delivered, input_reply, parse_modifiers};
use super::types::Pressed;
use super::{CoreError, DisplayRegistry, ManagedDisplay, WindowsCore, parse_request};
use crate::win::background::{PostedInput, Press};
use crate::win::uia::ACTION_TIMEOUT;
use crate::win::windows::{MouseButton, WindowError, WindowInfo, window_belongs_to_display};
use agent_screen_mcp::protocol::MouseButtonRequest;
use agent_screen_model::numbers::Sent;
use parking_lot::{Condvar, Mutex};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) fn taken_over(display_id: u64) -> CoreError {
    CoreError::forbidden(format!(
        "display {display_id} is in user takeover; wait for the user to hand control back"
    ))
}

impl WindowsCore {
    pub(super) fn handle_mouse_button(
        &self,
        connection: u64,
        params: &Map<String, Value>,
        down: bool,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: MouseButtonRequest = parse_request(params)?;
        // Counted before anything is looked up. An id below zero is refused next.
        let takeovers = u64::try_from(req.display_id).map_or(0, |id| self.takeovers(id));
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let done = self.press_or_release(&managed, &req, down, takeovers);
        // A release that fails ends the press too.
        if done.is_err() && !down {
            self.end_press(managed.display_id);
        }
        done
    }

    fn press_or_release(
        &self,
        managed: &ManagedDisplay,
        req: &MouseButtonRequest,
        down: bool,
        takeovers: u64,
    ) -> Result<Map<String, Value>, CoreError> {
        let modifier_vks = parse_modifiers(&req.modifiers)?;
        let (x, y) = match (req.x, req.y, managed.cursor_pos) {
            (Some(x), Some(y), _) => (x, y),
            (None, None, Some(pos)) => pos,
            _ => {
                return Err(CoreError::invalid(
                    "coordinate is required before any pointer action has run on this display",
                ));
            }
        };
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, x, y)?;
        let target = if down {
            let target = self.resolve_window_at(managed, screen_x, screen_y, x, y)?;
            self.make_way(managed.display_id, target.hwnd)?;
            target
        } else {
            self.held_window(managed)?.ok_or_else(|| {
                self.end_press(managed.display_id);
                CoreError::not_found(
                    "no window on this display holds the button, so there is nothing to release; call mouseDown first",
                )
            })?
        };
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() && !req.real_input {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
            ));
        }
        let held = managed
            .pressed
            .as_ref()
            .filter(|p| !down && p.hwnd == target.hwnd);
        let press = held.map_or_else(Press::next, |held| held.press);
        if req.real_input || !modifier_vks.is_empty() {
            return Err(CoreError::invalid(
                "split mouseDown/mouseUp is not supported over foreground SendInput; use click or drag instead",
            ));
        }
        let what = Sent::Click((screen_x.into(), screen_y.into()));
        let going = self.outgoing(managed.display_id, what, Some(target.hwnd));
        delivered(
            Some(going),
            self.post_since(
                takeovers,
                managed.display_id,
                &target,
                &PostedInput::Button {
                    at: (screen_x, screen_y),
                    button: MouseButton::Left,
                    down,
                    press,
                },
            ),
        )?;

        if down {
            let pressed = Pressed {
                hwnd: target.hwnd,
                pid: target.pid,
                press,
            };
            self.keep_press(managed.display_id, pressed, takeovers)?;
        } else if let Some(d) = self.registry.lock().displays.get_mut(&managed.display_id) {
            d.pressed.take_if(|p| p.press == press);
        }
        self.record_pointer_and_focus(managed.display_id, x, y, Some(target.hwnd));
        Ok(input_reply(InputRoute::PostMessage, target.hwnd))
    }

    /// Post `input` to `target`. Takeover, and what the user allows for the app that owns the
    /// control under the point, are read again once the app has answered. A Takeover that began
    /// and ended since then stops the input as well.
    pub(super) fn post(
        &self,
        display_id: u64,
        target: &WindowInfo,
        input: &PostedInput<'_>,
    ) -> Result<(), WindowError> {
        self.post_since(self.takeovers(display_id), display_id, target, input)
    }

    /// How often the user took over the display so far.
    fn takeovers(&self, display_id: u64) -> u64 {
        self.elements.lock().takeovers(display_id)
    }

    /// As [`Self::post`], for input that any Takeover after the first `before` ones stops.
    fn post_since(
        &self,
        before: u64,
        display_id: u64,
        target: &WindowInfo,
        input: &PostedInput<'_>,
    ) -> Result<(), WindowError> {
        let gate = |pid| {
            let refuse = |err: CoreError| WindowError::Refused(err.message);
            let policy = (pid != target.pid).then(|| self.check_target_policy(pid));
            let shows = still_shows(&self.backend, &self.registry, display_id, target);
            // Last, since the user may take over while the others are asked.
            if self.is_takeover_active(display_id) || self.takeovers(display_id) != before {
                return Err(refuse(taken_over(display_id)));
            }
            if !shows {
                return Err(WindowError::Refused(
                    "the window left this display or was hidden before the input reached it".into(),
                ));
            }
            let policy = policy.transpose().map_err(refuse)?;
            if policy.is_some_and(TargetPolicy::blocks_background) {
                return Err(WindowError::Refused(
                    "the control here belongs to a Protected App; use real_input with user approval or enable unrestricted mode".into(),
                ));
            }
            Ok(())
        };
        // Before the gate is asked, so a Takeover after its answer finds the input here.
        let _posting = Posting::new(&self.registry, (display_id, target.hwnd));
        self.backend.post_input(target.hwnd, input, &gate)
    }

    /// As [`stop_moves`], for one display.
    pub(super) fn stop_moves(&self, display_id: u64) {
        stop_moves(&self.backend, &self.registry, &[display_id]);
    }

    /// Record a press that went out. One that lost its display is let go instead, as is one
    /// that met a Takeover after the first `before` ones, even if the user handed back already.
    fn keep_press(&self, display_id: u64, pressed: Pressed, before: u64) -> Result<(), CoreError> {
        // Locked in the order `set_takeover` does, so a Takeover comes before this or finds the
        // press on its display.
        let active = self.takeover_displays.lock();
        let over = active.contains(&display_id) || self.takeovers(display_id) != before;
        let mut reg = self.registry.lock();
        let display = reg.displays.get_mut(&display_id);
        let lives = display.is_some();
        if let Some(display) = display.filter(|_| !over) {
            display.pressed = Some(pressed);
            return Ok(());
        }
        let releasing = Releasing::new(&reg.releases, (display_id, pressed));
        drop(reg);
        drop(active);
        // Nobody asks for the numbers of a display that ended.
        releasing.start(&self.backend, lives.then_some(&self.elements));
        if lives {
            return Err(taken_over(display_id));
        }
        Err(CoreError::not_found(format!(
            "display {display_id} ended before the press was over"
        )))
    }

    /// Let go of the button the agent holds before its next gesture on `window`, and of one
    /// held there from another display, which the app moved its window away from. The
    /// user may take over meanwhile.
    pub(super) fn make_way(&self, display_id: u64, window: u64) -> Result<(), CoreError> {
        self.end_press(display_id);
        self.end_presses_on(window);
        // A click on an element there may still have to let go, after its caller stopped waiting.
        let by = Instant::now() + ACTION_TIMEOUT;
        loop {
            if self.is_takeover_active(display_id) {
                return Err(taken_over(display_id));
            }
            if !self
                .elements
                .lock()
                .holds_button(self.backend.as_ref(), window)
            {
                return Ok(());
            }
            if Instant::now() >= by {
                return Err(CoreError::failed(format!(
                    "window {window} has not read the end of the last click yet; try again"
                )));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Let go of what agents hold on `window` from any display, and wait until it is up. That
    /// includes what a Takeover let go of before.
    pub(super) fn end_presses_on(&self, window: u64) {
        release_windows(&self.backend, &self.registry, &self.elements, &[window]);
    }

    /// Whether an agent holds a button on `window`, or one is on its way up there.
    pub(super) fn is_held(&self, window: u64) -> bool {
        let reg = self.registry.lock();
        let mut pressed = reg.displays.values().filter_map(|d| d.pressed.as_ref());
        pressed.any(|p| holds(&self.backend, (p.hwnd, p.press), window))
            || holds_any(&self.backend, &reg.releases.under_way.lock(), &[window])
    }

    fn wait_released(&self, window: u64) {
        let releases = Arc::clone(&self.registry.lock().releases);
        releases.wait(|under_way| holds_any(&self.backend, under_way, &[window]));
    }

    /// Wait until every button that was let go of is up.
    pub(super) fn settle_releases(&self) {
        release_displays(&self.backend, &self.registry, []);
    }

    /// Let go of the button the agent holds on `display_id`, and wait until it is up.
    pub(super) fn end_press(&self, display_id: u64) {
        if let Some(window) = self.drop_press(display_id) {
            self.wait_released(window);
        }
    }

    /// Let go of the button the agent holds on `display_id`, if any. Returns its window
    /// without waiting for it: Takeover calls this on the UI thread.
    pub(super) fn drop_press(&self, display_id: u64) -> Option<u64> {
        let releasing = {
            let mut reg = self.registry.lock();
            let pressed = reg.displays.get_mut(&display_id)?.pressed.take()?;
            Releasing::new(&reg.releases, (display_id, pressed))
        };
        let window = releasing.pressed.hwnd;
        releasing.start(&self.backend, Some(&self.elements));
        Some(window)
    }
}

/// Whether `target` still shows on `display_id`. An app may move, hide or close its window at any
/// time, and Windows may give the number of a closed one to another app.
pub(super) fn still_shows(
    backend: &Arc<dyn HostBackend>,
    registry: &Mutex<DisplayRegistry>,
    display_id: u64,
    target: &WindowInfo,
) -> bool {
    let bounds = registry.lock().displays.get(&display_id).map(|d| d.bounds);
    let window = backend.inspect_window(target.hwnd);
    bounds.zip(window).is_some_and(|(display, window)| {
        let shown = window.visible && !window.minimized && !window.cloaked;
        shown && window.pid == target.pid && window_belongs_to_display(window.bounds, display)
    })
}

/// Whether `press` on `hwnd` holds its button on `window`: the one pressed, or the one that has
/// its control now.
fn holds(backend: &Arc<dyn HostBackend>, (hwnd, press): (u64, Press), window: u64) -> bool {
    hwnd == window || backend.held_in(hwnd, press) == Some(window)
}

fn holds_any(backend: &Arc<dyn HostBackend>, presses: &[(u64, Press)], windows: &[u64]) -> bool {
    let mut presses = presses.iter();
    presses.any(|press| windows.iter().any(|window| holds(backend, *press, *window)))
}

/// Let go of what agents hold on `windows`, on every display, and wait until it is up. A
/// window goes back to the user only then, or the release would end what they do there.
pub(super) fn release_windows(
    backend: &Arc<dyn HostBackend>,
    registry: &Mutex<DisplayRegistry>,
    elements: &Arc<Mutex<ElementTable>>,
    windows: &[u64],
) {
    let mut reg = registry.lock();
    let releases = Arc::clone(&reg.releases);
    let held: Vec<Releasing> = reg
        .displays
        .values_mut()
        .filter_map(|d| {
            let held = |p: &mut Pressed| holds_any(backend, &[(p.hwnd, p.press)], windows);
            Some((d.display_id, d.pressed.take_if(held)?))
        })
        .map(|pressed| Releasing::new(&releases, pressed))
        .collect();
    drop(reg);
    for releasing in held {
        releasing.start(backend, Some(elements));
    }
    releases.wait(|under_way| holds_any(backend, under_way, windows));
}

/// Stop the window moves that input on `displays` was allowed to make but has yet to start.
///
/// A Takeover calls this once the gate refuses new ones. A display that ends calls it before it
/// takes the placement lock: input holds that lock until it is done, so afterwards none is left
/// to stop, and what still begins in between is over before the display ends.
pub(super) fn stop_moves(
    backend: &Arc<dyn HostBackend>,
    registry: &Mutex<DisplayRegistry>,
    displays: &[u64],
) {
    let windows: Vec<_> = {
        let reg = registry.lock();
        let here = reg.posting.iter().filter(|(on, _)| displays.contains(on));
        here.map(|(_, window)| *window).collect()
    };
    for window in windows {
        backend.stop_moves(window);
    }
}

/// Let go of every button held on `displays`, which are no longer registered, and wait until
/// all that agents let go of is up. Windows leave these displays only then.
pub(super) fn release_displays<'a>(
    backend: &Arc<dyn HostBackend>,
    registry: &Mutex<DisplayRegistry>,
    displays: impl IntoIterator<Item = &'a ManagedDisplay>,
) {
    let releases = Arc::clone(&registry.lock().releases);
    let held = displays
        .into_iter()
        .filter_map(|d| Some((d.display_id, d.pressed.clone()?)));
    for pressed in held {
        // Nobody asks for the numbers of a display that ended.
        Releasing::new(&releases, pressed).start(backend, None);
    }
    releases.wait(|under_way| !under_way.is_empty());
}

/// Input on its way to a window of a display.
struct Posting<'a> {
    registry: &'a Mutex<DisplayRegistry>,
    to: (u64, u64),
}

impl<'a> Posting<'a> {
    fn new(registry: &'a Mutex<DisplayRegistry>, to: (u64, u64)) -> Self {
        registry.lock().posting.push(to);
        Self { registry, to }
    }
}

impl Drop for Posting<'_> {
    fn drop(&mut self) {
        let posting = &mut self.registry.lock().posting;
        if let Some(at) = posting.iter().position(|other| *other == self.to) {
            posting.swap_remove(at);
        }
    }
}

/// The presses whose button is on its way up, by window. The next press there waits for it, or the
/// late release would end that press.
#[derive(Default)]
pub(crate) struct Releases {
    under_way: Mutex<Vec<(u64, Press)>>,
    changed: Condvar,
}

impl Releases {
    fn wait(&self, busy: impl Fn(&[(u64, Press)]) -> bool) {
        let mut under_way = self.under_way.lock();
        self.changed
            .wait_while(&mut under_way, |presses| busy(presses));
    }
}

/// A button on its way up. It has to start under the lock that took the press off its
/// display, so that the next press sees one or the other.
struct Releasing {
    releases: Arc<Releases>,
    display_id: u64,
    pressed: Pressed,
}

impl Releasing {
    fn new(releases: &Arc<Releases>, (display_id, pressed): (u64, Pressed)) -> Self {
        let press = (pressed.hwnd, pressed.press);
        releases.under_way.lock().push(press);
        Self {
            releases: Arc::clone(releases),
            display_id,
            pressed,
        }
    }

    /// Runs on a thread, since an app may take a while to answer. Letting go is input as well, so
    /// the numbers in `elements` hear of it before anyone who waits for the release goes on.
    fn start(self, backend: &Arc<dyn HostBackend>, elements: Option<&Arc<Mutex<ElementTable>>>) {
        let backend = Arc::clone(backend);
        let going: Option<Outgoing> = elements.map(|tables| {
            let mut locked = tables.lock();
            locked.outgoing(tables, self.display_id, Sent::Navigate, None)
        });
        std::thread::spawn(move || {
            backend.cancel_press(self.pressed.hwnd, self.pressed.press);
            drop(going);
            drop(self);
        });
    }
}

impl Drop for Releasing {
    fn drop(&mut self) {
        let mut under_way = self.releases.under_way.lock();
        let press = (self.pressed.hwnd, self.pressed.press);
        if let Some(at) = under_way.iter().position(|other| *other == press) {
            under_way.swap_remove(at);
        }
        self.releases.changed.notify_all();
    }
}
