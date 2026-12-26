//! Windows UI Automation (`windowState` and `elementAction`) dispatch handlers
//! and per-window stable element-number tables for [`super::WindowsCore`].

use super::backend::HostBackend;
use super::press::taken_over;
use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::background::{Began, Step};
use crate::win::ccd::ScreenRect;
use crate::win::uia::{
    ACTION_TIMEOUT, ElementNumbers, UiaAction, UiaActionOutcome, UiaElementEntry, UiaError,
    UiaTreeRead, render_uia_read,
};
use crate::win::uia::{control_type_role, face, find_node_by_runtime_id};
use crate::win::windows::{MouseButton, WindowInfo, window_belongs_to_display};
use agent_screen_mcp::protocol::{ElementActionRequest, WindowStateRequest};
use agent_screen_model::tree::Scope;
use agent_screen_model::{
    model::Rect,
    numbers::{Epoch, Live, Sent, Stamp, Traffic},
};
use base64::Engine as _;
use parking_lot::{Mutex, RwLockReadGuard};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Weak};

mod outgoing;
mod permission;
pub(super) use outgoing::Outgoing;
use permission::Permission;

/// Per-`(display_id, hwnd)` stable element numbering tables.
#[derive(Default)]
pub(super) struct ElementTable {
    tables: HashMap<(u64, u64), ElementNumbers>,
    /// Navigating input on its way to each display.
    traffic: HashMap<u64, Traffic>,
    /// The window each running action is for. The action holds the other end.
    acting: Vec<(u64, Weak<Permission>)>,
    /// How often the user took over each display.
    takeovers: HashMap<u64, u64>,
}

#[derive(Clone)]
pub(super) struct Target {
    hwnd: u64,
    display: u64,
    bounds: ScreenRect,
    entry: UiaElementEntry,
    stamp: Stamp,
    /// The display's Takeovers when the action began.
    takeovers: u64,
}

impl Target {
    /// Its window and element now. `seen` is the control type and name the app just told, or
    /// `None` where it must not be asked again.
    fn live(&self, backend: &dyn HostBackend, seen: Option<(i32, &str)>) -> Result<Live, UiaError> {
        let win = backend
            .inspect_window(self.hwnd)
            .filter(|w| {
                w.visible
                    && !w.cloaked
                    && !w.minimized
                    && window_belongs_to_display(w.bounds, self.bounds)
            })
            .ok_or_else(|| self.stale())?;
        Ok(Live {
            face: seen.map_or_else(
                || self.stamp.face().clone(),
                |(role, name)| face(control_type_role(role), name),
            ),
            title: Some(win.title),
        })
    }

    fn stale(&self) -> UiaError {
        UiaError::ElementStale(self.entry.index)
    }

    fn check(&self, tables: &mut ElementTable, live: &Live) -> Result<(), UiaError> {
        let key = (self.display, self.hwnd);
        let numbers = tables.tables.get_mut(&key).ok_or_else(|| self.stale())?;
        let ids = &mut numbers.ids;
        ids.check(self.entry.index, &live.face, live.title.as_deref())
            .map_err(|_| self.stale())?;
        self.stamp.check(live).map_err(|_| self.stale())
    }

    /// Let input to it start with `go` if it still is what the agent saw and
    /// the user has not taken over since the action began, even if they have
    /// handed back by now: some numbers outlive that, such as a named
    /// button's. A Takeover waits for this, so it either stops the input or
    /// comes after its start.
    fn admit<R>(
        &self,
        takeovers: &Mutex<HashSet<u64>>,
        tables: &Mutex<ElementTable>,
        live: &Live,
        go: impl FnOnce(&mut ElementTable) -> Result<R, UiaError>,
    ) -> Result<R, UiaError> {
        self.admit_unless_over(takeovers, tables, |tables| {
            self.check(tables, live)?;
            go(tables)
        })
    }

    /// As [`Self::admit`], for input that already changed the element.
    fn admit_unless_over<R>(
        &self,
        takeovers: &Mutex<HashSet<u64>>,
        tables: &Mutex<ElementTable>,
        go: impl FnOnce(&mut ElementTable) -> Result<R, UiaError>,
    ) -> Result<R, UiaError> {
        // Locked in the order `set_takeover` does.
        let takeovers = takeovers.lock();
        if takeovers.contains(&self.display) {
            return Err(self.stale());
        }
        let mut tables = tables.lock();
        if tables.takeovers(self.display) != self.takeovers {
            return Err(self.stale());
        }
        go(&mut tables)
    }

    /// The last look before a click on it that does `what` goes out to
    /// `hwnd`. The click is on its way before any other action can pass.
    pub(super) fn pointer(
        &self,
        core: &WindowsCore,
        hwnd: u64,
        what: Sent,
    ) -> Result<Outgoing, CoreError> {
        if hwnd != self.hwnd {
            return Err(map_uia_error(self.stale()));
        }
        let read = core
            .backend
            .read_window_uia_tree(hwnd)
            .map_err(map_uia_error)?;
        let node = find_node_by_runtime_id(&read.root, &self.entry.runtime_id)
            .filter(|n| n.bounds == self.entry.bounds)
            .ok_or_else(|| map_uia_error(self.stale()))?;
        let live = self
            .live(core.backend.as_ref(), Some((node.control_type, &node.name)))
            .map_err(map_uia_error)?;
        self.admit(&core.takeover_displays, &core.elements, &live, |tables| {
            Ok(tables.outgoing(&core.elements, self.display, what, Some(hwnd)))
        })
        .map_err(map_uia_error)
    }
}

impl ElementTable {
    pub(super) fn track(&mut self, id: u64, windows: &[WindowInfo], bounds: ScreenRect) {
        self.retire(|(d, h)| {
            d == id
                && !windows.iter().any(|w| {
                    w.hwnd == h && !w.minimized && window_belongs_to_display(w.bounds, bounds)
                })
        });
    }

    fn target(
        &self,
        managed: &ManagedDisplay,
        hwnd: u64,
        index: usize,
        takeovers: u64,
    ) -> Result<Target, CoreError> {
        let display = managed.display_id;
        let table = self
            .tables
            .get(&(display, hwnd))
            .filter(|t| t.ids.issued(index))
            .ok_or_else(|| CoreError::not_found("unknown element number; call get_window_state"))?;
        let stale = || map_uia_error(UiaError::ElementStale(index));
        Ok(Target {
            display,
            bounds: managed.bounds,
            hwnd,
            entry: table.get(index).cloned().ok_or_else(stale)?,
            stamp: table.ids.stamp(index).cloned().ok_or_else(stale)?,
            takeovers,
        })
    }

    /// How often the user took over the display.
    pub(super) fn takeovers(&self, display_id: u64) -> u64 {
        self.takeovers.get(&display_id).copied().unwrap_or(0)
    }

    /// The user took over the display, which ends every action that began before.
    pub(super) fn taken_over(&mut self, display_id: u64) {
        *self.takeovers.entry(display_id).or_default() += 1;
    }

    /// Retire the numbers of windows whose place changes, whichever display read them.
    pub(super) fn retire_windows(&mut self, windows: impl IntoIterator<Item = u64>) {
        for hwnd in windows {
            self.retire(|(_, window)| window == hwnd);
        }
    }

    pub(super) fn retire_display(&mut self, display_id: u64) {
        self.retire(|(display, _)| display == display_id);
    }

    fn retire(&mut self, which: impl Fn((u64, u64)) -> bool) {
        for (_, numbers) in self.tables.iter_mut().filter(|(key, _)| which(**key)) {
            numbers.retire();
        }
    }

    pub(super) fn clear_display(&mut self, display_id: u64) {
        self.tables.retain(|(d, _), _| *d != display_id);
        self.traffic.remove(&display_id);
        self.takeovers.remove(&display_id);
    }
}

fn map_uia_error(err: UiaError) -> CoreError {
    match err {
        UiaError::WindowUnavailable(w) => {
            CoreError::failed(format!("window {w} is unavailable to UI Automation"))
        }
        UiaError::RootUnavailable => CoreError {
            code: "tree_unavailable",
            ..CoreError::failed(
                "requested root element no longer belongs to this window; call get_window_state without root",
            )
        },
        UiaError::ElementStale(_) => CoreError {
            code: "stale_element",
            message: "The element may have changed. Call get_window_state again.".into(),
            extra: None,
        },
        UiaError::InvalidArgument(msg) => CoreError::invalid(msg),
        UiaError::UnsupportedAction(msg) => CoreError::failed(msg),
        err @ UiaError::Unresponsive => CoreError::failed(err.to_string()),
        UiaError::PasswordProtected => CoreError::forbidden(
            "cannot read or modify password field while restrictions are active",
        ),
        UiaError::UnsupportedPlatform | UiaError::Platform(_) => CoreError::failed(err.to_string()),
    }
}

fn element_center_display_local(
    entry: &UiaElementEntry,
    display_bounds: ScreenRect,
) -> Option<(f64, f64)> {
    let rect = entry.bounds?;
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    let cx = f64::from(rect.x - display_bounds.x) + f64::from(rect.width) / 2.0;
    let cy = f64::from(rect.y - display_bounds.y) + f64::from(rect.height) / 2.0;
    Some((cx, cy))
}

type PlacedRead<'a> = (
    Result<UiaTreeRead, UiaError>,
    Epoch,
    ManagedDisplay,
    WindowInfo,
    RwLockReadGuard<'a, u64>,
);

impl WindowsCore {
    fn resolve_display_window(
        &self,
        managed: &ManagedDisplay,
        raw_window_id: i64,
    ) -> Result<WindowInfo, CoreError> {
        let hwnd = u64::try_from(raw_window_id)
            .map_err(|_| CoreError::invalid("windowId must be a non-negative integer"))?;
        let all = self.agent_windows()?;
        let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let win = all.into_iter().find(|w| w.hwnd == hwnd).ok_or_else(|| {
            CoreError::not_found(format!("window {hwnd} does not exist or is not visible"))
        })?;
        if win.minimized || !window_belongs_to_display(win.bounds, managed.bounds) {
            return Err(CoreError::not_found(format!(
                "window {hwnd} is not visible on display {}",
                managed.display_id
            )));
        }
        Ok(win)
    }

    /// Read a window that stayed where it was throughout. The slow read runs without the
    /// placement lock, so an app that hangs never delays the user's Take Back.
    fn read_placed_window(
        &self,
        connection: u64,
        req: &WindowStateRequest,
    ) -> Result<PlacedRead<'_>, CoreError> {
        for _ in 0..3 {
            let revision = *self.placement.read();
            let managed = self.live_owned_display(connection, req.display_id)?;
            let win = self.resolve_display_window(&managed, req.window_id)?;
            let policy = self.check_target_policy(win.pid)?;
            if policy.blocks_background() {
                return Err(CoreError::forbidden(
                    "window belongs to a Protected App; enable unrestricted mode to inspect its UI Automation tree",
                ));
            }

            let epoch = self
                .elements
                .lock()
                .entry_mut(managed.display_id, win.hwnd)
                .ids
                .epoch();
            let uia_read = self.backend.read_window_uia_tree(win.hwnd);
            let placement = self.placement.read();
            if *placement == revision {
                return Ok((uia_read, epoch, managed, win, placement));
            }
        }
        Err(CoreError::failed(
            "windows kept moving during the read; try again",
        ))
    }

    pub(super) fn handle_window_state(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: WindowStateRequest = parse_request(params)?;
        let (uia_read, epoch, managed, win, _placement) =
            self.read_placed_window(connection, &req)?;
        let scope = Scope {
            root: req.root,
            max_depth: req.max_depth,
        };
        let mut out = Map::new();
        out.insert(
            "window".into(),
            json!({
                "windowId": win.hwnd,
                "pid": win.pid,
                "title": win.title,
                "className": win.class_name,
                "bounds": win.bounds,
            }),
        );
        let in_place = || {
            let current = self.live_owned_display(connection, req.display_id)?;
            if current.bounds != managed.bounds
                || self.resolve_display_window(&current, req.window_id)? != win
                || self.check_target_policy(win.pid)?.blocks_background()
            {
                return Err(CoreError::failed("the window changed during the read"));
            }
            Ok(())
        };
        let uia_read = match uia_read {
            Ok(read) => Some(read),
            Err(
                UiaError::WindowUnavailable(_) | UiaError::Unresponsive | UiaError::Platform(_),
            ) if req.root.is_none() => {
                in_place()?;
                if req.image == Some(false) {
                    return Err(CoreError {
                        code: "tree_unavailable",
                        ..CoreError::failed("the window did not answer UI Automation")
                    });
                }
                None
            }
            Err(error) => return Err(map_uia_error(error)),
        };
        if req.image != Some(false)
            && let Ok(frame) = self.backend.capture_display(managed.bounds)
            && let Some((cx, cy, cw, ch)) =
                crop_window_in_display(managed.bounds, win.bounds, frame.width, frame.height)
            && let Ok(cropped) = frame.crop(cx, cy, cw, ch)
            && let Ok(png) = cropped.encode_png()
        {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
            out.insert("width".into(), json!(cropped.width));
            out.insert("height".into(), json!(cropped.height));
            out.insert("mimeType".into(), json!("image/png"));
            out.insert("data".into(), json!(encoded));
        }

        let Some(uia_read) = uia_read else {
            if !out.contains_key("data") {
                return Err(CoreError::failed(
                    "neither UI Automation nor capture returned a window",
                ));
            }
            // Windows can move the display before the capture finds its monitor.
            in_place()?;
            out.insert(
                "treeError".into(),
                json!("the window did not answer UI Automation"),
            );
            return Ok(out);
        };
        let snapshot = {
            let mut tables = self.elements.lock();
            let numbers = tables.entry_mut(managed.display_id, win.hwnd);
            let snapshot = render_uia_read(
                &uia_read,
                (managed.bounds.x, managed.bounds.y),
                scope,
                numbers,
            )
            .map_err(map_uia_error)?;
            let shown: Vec<_> = snapshot
                .elements
                .iter()
                .map(|e| {
                    let frame = e.bounds.map(|b| {
                        Rect::new(b.x.into(), b.y.into(), b.width.into(), b.height.into())
                    });
                    (e.index, face(&e.role, &e.name), frame)
                })
                .collect();
            numbers.ids.saw(&shown, Some(&win.title), epoch);
            snapshot
        };
        out.insert("tree".into(), json!(snapshot.tree));
        out.insert("elements".into(), json!(snapshot.elements.len()));
        out.insert(
            "truncated".into(),
            json!(snapshot.completeness.is_truncated()),
        );
        let reasons = snapshot.completeness.wire_tags();
        if !reasons.is_empty() {
            out.insert("truncationReasons".into(), json!(reasons));
        }
        out.insert("depthLimited".into(), json!(snapshot.depth_limited));
        if let Some(root) = req.root {
            out.insert("root".into(), json!(root));
        }
        Ok(out)
    }

    pub(super) fn handle_element_action(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ElementActionRequest = parse_request(params)?;
        // Before the look at who has the display: a Takeover from here on ends the action.
        let takeovers = u64::try_from(req.display_id)
            .map_or(0, |display| self.elements.lock().takeovers(display));
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let hwnd =
            u64::try_from(req.window_id).map_err(|_| CoreError::invalid("invalid windowId"))?;
        let elem_index = usize::try_from(req.element)
            .map_err(|_| CoreError::invalid("element index must be a non-negative integer"))?;
        let target = self
            .elements
            .lock()
            .target(&managed, hwnd, elem_index, takeovers)?;
        let win = self.resolve_display_window(&managed, req.window_id)?;
        let policy = self.check_target_policy(win.pid)?;
        target
            .check(
                &mut self.elements.lock(),
                &Live {
                    face: face(&target.entry.role, &target.entry.name),
                    title: Some(win.title),
                },
            )
            .map_err(map_uia_error)?;

        let parsed = UiaAction::parse(&req.action, req.value.clone()).map_err(map_uia_error)?;
        let real_input = req.real_input.unwrap_or(false);
        if policy.blocks_background() {
            if parsed.is_some() {
                return Err(CoreError::forbidden(
                    "window belongs to a Protected App; semantic UI Automation actions are blocked while restrictions are active (use pointer actions with real_input and user approval or enable unrestricted mode)",
                ));
            }
            if !real_input {
                return Err(CoreError::forbidden(
                    "window belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
                ));
            }
        }

        if let Some(uia_action) = parsed {
            self.dispatch_uia_element_action(
                &managed,
                &target,
                &uia_action,
                policy.unrestricted,
                real_input,
                req.purpose.as_deref(),
                req.expect_seconds,
            )
        } else {
            self.dispatch_pointer_element_action(
                &managed,
                &target,
                &req.action,
                real_input,
                req.purpose.as_deref(),
                req.expect_seconds,
            )
        }
    }

    /// Act on an element, and stop waiting for an app that hangs so the user can still move
    /// its window. By then it may change nothing more.
    fn act_in_time(
        &self,
        target: &Target,
        action: &UiaAction,
        unrestricted: bool,
    ) -> Result<UiaActionOutcome, UiaError> {
        let hwnd = target.hwnd;
        let permission = Arc::new(Permission::default());
        // Whether a click is out, which being allowed to press does not mean.
        let began = Began::default();
        self.elements.lock().add_action(hwnd, &permission);
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let (backend, permission) = (Arc::clone(&self.backend), Arc::clone(&permission));
            let target = target.clone();
            let tables = self.elements.clone();
            let takeovers = self.takeover_displays.clone();
            let (action, began) = (action.clone(), began.clone());
            std::thread::spawn(move || {
                // Held until the app is done, even once nobody waits for it.
                let going = Mutex::new(None);
                let what = match action {
                    UiaAction::Press => target.stamp.face().press(),
                    UiaAction::ScrollIntoView => Some(Sent::Scroll),
                    _ => None,
                };
                let start = |step, seen: Option<(i32, &str)>| {
                    if step == Step::LetGo {
                        permission.grants(step);
                        return Ok(());
                    }
                    // The user may take over while the window is looked up.
                    let live = target.live(backend.as_ref(), seen)?;
                    let go = |locked: &mut ElementTable| {
                        if !permission.grants(step) {
                            return Err(UiaError::Unresponsive);
                        }
                        if step != Step::Check {
                            going.lock().get_or_insert_with(|| {
                                what.map(|what| {
                                    locked.outgoing(&tables, target.display, what, Some(hwnd))
                                })
                            });
                        }
                        Ok(())
                    };
                    // A button that went down may rename its control. It still has to come up.
                    if permission.holds().is_some() {
                        target.admit_unless_over(&takeovers, &tables, go)
                    } else {
                        target.admit(&takeovers, &tables, &live, go)
                    }
                };
                let done = backend.perform_uia_action(
                    hwnd,
                    &target.entry.runtime_id,
                    &action,
                    unrestricted,
                    &start,
                    &began,
                );
                let edits = matches!(
                    action,
                    UiaAction::SetValue(_)
                        | UiaAction::InsertText(_)
                        | UiaAction::Increment
                        | UiaAction::Decrement
                );
                if edits
                    && done.is_ok()
                    && let Ok(read) = backend.read_window_uia_tree(hwnd)
                    && let Some(node) =
                        find_node_by_runtime_id(&read.root, &target.entry.runtime_id)
                    && let Ok(live) =
                        target.live(backend.as_ref(), Some((node.control_type, &node.name)))
                    && let Some(numbers) = tables.lock().tables.get_mut(&(target.display, hwnd))
                {
                    numbers.ids.edited(&target.stamp.edited(&live));
                }
                // Counted before the caller hears back, unless the app got nothing.
                if let Some(going) = going.into_inner().flatten()
                    && !permission.changed()
                    && !began.get()
                {
                    going.withdraw();
                }
                // Nobody listens once the wait ended.
                tx.send(done).ok();
            });
        }
        match rx.recv_timeout(ACTION_TIMEOUT) {
            Ok(done) => done,
            Err(RecvTimeoutError::Disconnected) => {
                Err(UiaError::Platform("the element action failed".into()))
            }
            Err(RecvTimeoutError::Timeout) => {
                permission.revoke();
                // Closed even when something else changed, so no click goes out later.
                let started = began.close() || permission.changed();
                if started && !matches!(action, UiaAction::ReadText) {
                    Ok(UiaActionOutcome::Pending)
                } else {
                    Err(UiaError::Unresponsive)
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal UIA action executor with explicit policy and fallback context"
    )]
    fn dispatch_uia_element_action(
        &self,
        managed: &ManagedDisplay,
        target: &Target,
        uia_action: &UiaAction,
        unrestricted: bool,
        real_input: bool,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
    ) -> Result<Map<String, Value>, CoreError> {
        let entry = &target.entry;
        if entry.is_password
            && !unrestricted
            && matches!(
                uia_action,
                UiaAction::SetValue(_) | UiaAction::InsertText(_) | UiaAction::ReadText
            )
        {
            return Err(CoreError::forbidden(
                "cannot read or modify password field while restrictions are active",
            ));
        }
        if *uia_action != UiaAction::ReadText {
            self.make_way(managed.display_id, target.hwnd)?;
        }
        match self.act_in_time(target, uia_action, unrestricted) {
            Ok(UiaActionOutcome::ReadText { text, selected }) => {
                let mut out = Map::new();
                if let Some(t) = text {
                    out.insert("text".into(), json!(t));
                }
                if let Some(s) = selected {
                    out.insert("selected".into(), json!(s));
                }
                out.insert("route".into(), json!("uia"));
                Ok(out)
            }
            Ok(outcome @ (UiaActionOutcome::Done | UiaActionOutcome::Pending)) => {
                let mut out = Map::new();
                out.insert("ok".into(), json!(true));
                out.insert("route".into(), json!("uia"));
                if outcome == UiaActionOutcome::Pending {
                    out.insert("note".into(), json!("The app is still handling this action. Read the window again to see the result."));
                } else if *uia_action == UiaAction::Focus
                    && let Some(d) = self.registry.lock().displays.get_mut(&managed.display_id)
                {
                    d.focused_window = Some(target.hwnd);
                }
                Ok(out)
            }
            Err(UiaError::Unresponsive) if self.is_takeover_active(managed.display_id) => {
                Err(taken_over(managed.display_id))
            }
            Err(UiaError::UnsupportedAction(_)) if matches!(uia_action, UiaAction::Press) => {
                let (cx, cy) = element_center_display_local(&target.entry, managed.bounds)
                    .ok_or_else(|| {
                        CoreError::failed(
                            "element exposes no press pattern and has no clickable bounds",
                        )
                    })?;
                let (route, _) = self.execute_click_at(
                    Some(target),
                    managed,
                    cx,
                    cy,
                    MouseButton::Left,
                    1,
                    &[],
                    real_input,
                    purpose,
                    expect_seconds,
                )?;
                let mut out = Map::new();
                out.insert("ok".into(), json!(true));
                out.insert("route".into(), json!(route.as_str()));
                out.insert(
                    "note".into(),
                    json!("Element had no UIA press pattern; clicked its center instead."),
                );
                Ok(out)
            }
            Err(UiaError::ElementStale(_) | UiaError::Unresponsive)
                if self.is_takeover_active(managed.display_id) =>
            {
                Err(taken_over(managed.display_id))
            }
            Err(UiaError::ElementStale(_)) => Err(map_uia_error(target.stale())),
            Err(err) => Err(map_uia_error(err)),
        }
    }

    fn dispatch_pointer_element_action(
        &self,
        managed: &ManagedDisplay,
        target: &Target,
        action: &str,
        real_input: bool,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
    ) -> Result<Map<String, Value>, CoreError> {
        let (cx, cy) = element_center_display_local(&target.entry, managed.bounds)
            .ok_or_else(|| CoreError::failed("element has no visible bounds to click"))?;
        let (button, count) = match action {
            "click" => (MouseButton::Left, 1),
            "double_click" => (MouseButton::Left, 2),
            "right_click" => (MouseButton::Right, 1),
            other => {
                return Err(CoreError::invalid(format!(
                    "unsupported pointer element action {other:?}"
                )));
            }
        };
        let (route, _) = self.execute_click_at(
            Some(target),
            managed,
            cx,
            cy,
            button,
            count,
            &[],
            real_input,
            purpose,
            expect_seconds,
        )?;
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(route.as_str()));
        Ok(out)
    }
}

fn crop_window_in_display(
    display: ScreenRect,
    window: ScreenRect,
    frame_w: u32,
    frame_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if display.width == 0 || display.height == 0 || frame_w == 0 || frame_h == 0 {
        return None;
    }
    let left = window.x.max(display.x);
    let top = window.y.max(display.y);
    let right = window.right().min(display.right());
    let bottom = window.bottom().min(display.bottom());
    if right <= left || bottom <= top {
        return None;
    }
    let dw = u64::from(display.width);
    let dh = u64::from(display.height);
    let fw = u64::from(frame_w);
    let fh = u64::from(frame_h);
    let x0 = u64::try_from(left - display.x).ok()? * fw / dw;
    let y0 = u64::try_from(top - display.y).ok()? * fh / dh;
    let x1 = (u64::try_from(right - display.x).ok()? * fw)
        .div_ceil(dw)
        .min(fw);
    let y1 = (u64::try_from(bottom - display.y).ok()? * fh)
        .div_ceil(dh)
        .min(fh);
    let rx = u32::try_from(x0).ok()?;
    let ry = u32::try_from(y0).ok()?;
    let rw = u32::try_from(x1.saturating_sub(x0))
        .ok()?
        .max(1)
        .min(frame_w.saturating_sub(rx));
    let rh = u32::try_from(y1.saturating_sub(y0))
        .ok()?
        .max(1)
        .min(frame_h.saturating_sub(ry));
    (rw > 0 && rh > 0).then_some((rx, ry, rw, rh))
}
