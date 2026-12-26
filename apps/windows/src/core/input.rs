//! Display-scoped window enumeration, non-activating placement, capture/settle,
//! and background pointer/keyboard dispatch for `WindowsCore`.

use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::ScreenRect;
use crate::win::windows::{Placement, WindowInfo, window_belongs_to_display};
use agent_screen_mcp::protocol::{ListWindowsRequest, PlaceWindowRequest};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScreenshotRequest {
    display_id: i64,
    #[serde(default)]
    settle: bool,
    #[serde(default)]
    region: Option<[f64; 4]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettleRequest {
    display_id: i64,
    #[serde(default = "default_true")]
    settle: bool,
}

const fn default_true() -> bool {
    true
}

impl WindowsCore {
    /// Prune stale or PID-recycled window authorizations and stale focus tracking
    /// against the live top-level window snapshot.
    pub(super) fn sync_window_tracking(
        &self,
        display_id: u64,
        all_windows: &[WindowInfo],
        bounds: ScreenRect,
    ) -> HashMap<u64, u32> {
        self.elements.lock().track(display_id, all_windows, bounds);
        let live_pids: HashMap<u64, u32> = all_windows.iter().map(|w| (w.hwnd, w.pid)).collect();
        let mut reg = self.registry.lock();
        let Some(disp) = reg.displays.get_mut(&display_id) else {
            return HashMap::new();
        };
        disp.authorized_windows
            .retain(|hwnd, expected_pid| live_pids.get(hwnd).copied() == Some(*expected_pid));
        if let Some(focused) = disp.focused_window {
            let still_on_display = all_windows.iter().any(|w| {
                w.hwnd == focused && !w.minimized && window_belongs_to_display(w.bounds, bounds)
            });
            if !still_on_display {
                disp.focused_window = None;
            }
        }
        disp.authorized_windows.clone()
    }

    pub(super) fn handle_list_windows(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ListWindowsRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        let all = self.agent_windows()?;
        let authorized = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let visible_on_display: Vec<Value> = all
            .into_iter()
            .filter(|w| {
                window_belongs_to_display(w.bounds, managed.bounds)
                    || authorized.get(&w.hwnd).copied() == Some(w.pid)
            })
            .map(|w| {
                json!({
                    "windowId": w.hwnd,
                    "pid": w.pid,
                    "title": w.title,
                    "className": w.class_name,
                    "bounds": w.bounds,
                    "minimized": w.minimized,
                })
            })
            .collect();
        let mut out = Map::new();
        out.insert("displayId".into(), json!(managed.display_id));
        out.insert("windows".into(), Value::Array(visible_on_display));
        Ok(out)
    }

    pub(super) fn handle_place_window(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let revision = *self.placement.read();
        let req: PlaceWindowRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        let raw_window_id = req.window_id.ok_or_else(|| {
            CoreError::invalid("windowId is required to place a window on Windows")
        })?;
        let hwnd = u64::try_from(raw_window_id)
            .map_err(|_| CoreError::invalid("windowId must be a non-negative integer"))?;

        let read_window = || {
            let all = self.agent_windows()?;
            let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
            all.into_iter().find(|w| w.hwnd == hwnd).ok_or_else(|| {
                CoreError::not_found(format!("window {hwnd} does not exist or is not visible"))
            })
        };
        let movable = |window: &WindowInfo| {
            let reg = self.registry.lock();
            window_belongs_to_display(window.bounds, managed.bounds)
                || reg
                    .displays
                    .get(&managed.display_id)
                    .is_some_and(|d| d.authorized_windows.contains_key(&hwnd))
        };
        // A title bar held since before would move the window back on release. The app may
        // take a while to let go, so this comes before the checks below.
        if movable(&read_window()?) {
            self.end_presses_on(hwnd);
        }

        let guard = self.placement.write();
        if *guard != revision
            || !self
                .registry
                .lock()
                .displays
                .contains_key(&managed.display_id)
        {
            return Err(CoreError::forbidden(
                "window placement changed during request",
            ));
        }
        // The user may have moved the window while this waited for the lock.
        let existing = read_window()?;
        let held = self.is_held(hwnd)
            || self
                .elements
                .lock()
                .holds_button(self.backend.as_ref(), hwnd);
        if movable(&existing) && held {
            return Err(CoreError::failed(format!(
                "a button is held on window {hwnd}; try again"
            )));
        }
        let target = compute_placed_rect(managed.bounds, existing.bounds, &req)?;

        // Enforce strict display membership or atomically claim one-shot PID-matched
        // user approval under the registry lock BEFORE calling SetWindowPos, so
        // concurrent placeWindow requests can never reuse a single approval.
        let on_display = window_belongs_to_display(existing.bounds, managed.bounds);
        if !on_display {
            let mut reg = self.registry.lock();
            let Some(disp) = reg.displays.get_mut(&managed.display_id) else {
                return Err(CoreError::not_found(format!(
                    "display {} does not exist",
                    managed.display_id
                )));
            };
            if disp.owner_connection != connection {
                return Err(CoreError::forbidden(format!(
                    "display {} belongs to another session; call create_display to get yours",
                    managed.display_id
                )));
            }
            match disp.authorized_windows.remove(&hwnd) {
                Some(expected_pid) if expected_pid == existing.pid => {}
                Some(_) => {
                    return Err(CoreError::forbidden(format!(
                        "window {hwnd} process ownership changed; user approval is required"
                    )));
                }
                None => {
                    return Err(CoreError::forbidden(format!(
                        "window {hwnd} does not belong to display {}; user approval is required to move user windows",
                        managed.display_id
                    )));
                }
            }
        }

        let placed = self
            .backend
            .place_window_no_activate(hwnd, target)
            .map_err(|e| CoreError::failed(e.to_string()))?;
        if placed == Placement::Queued {
            return Err(CoreError::failed(format!(
                "window {hwnd} stopped responding; it moves once its app answers"
            )));
        }

        if let Some(d) = self.registry.lock().displays.get_mut(&managed.display_id)
            && d.owner_connection == connection
        {
            d.focused_window = Some(hwnd);
        }

        let mut out = Map::new();
        out.insert("placed".into(), json!(true));
        out.insert(
            "window".into(),
            json!({
                "windowId": hwnd,
                "bounds": target,
            }),
        );
        Ok(out)
    }

    pub(super) fn handle_screenshot(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ScreenshotRequest = parse_request(params)?;
        let (managed, mut frame) = if req.settle {
            let (managed, frame, _, _) = self.settle_and_capture(connection, req.display_id)?;
            (managed, frame)
        } else {
            let managed = self.live_owned_display(connection, req.display_id)?;
            let frame = self
                .backend
                .capture_display(managed.bounds)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            (managed, frame)
        };
        if let Some(region) = req.region {
            let (x, y, w, h) = parse_zoom_region(region, frame.width, frame.height)?;
            frame = frame
                .crop(x, y, w, h)
                .map_err(|e| CoreError::failed(e.to_string()))?;
        }
        let png_bytes = frame
            .encode_png()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        let mut out = Map::new();
        out.insert("displayId".into(), json!(managed.display_id));
        out.insert("width".into(), json!(frame.width));
        out.insert("height".into(), json!(frame.height));
        out.insert("mimeType".into(), json!("image/png"));
        out.insert("data".into(), json!(encoded));
        Ok(out)
    }

    pub(super) fn handle_settle(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: SettleRequest = parse_request(params)?;
        let (managed, stable, frames_checked) = if req.settle {
            let (managed, _, stable, frames_checked) =
                self.settle_and_capture(connection, req.display_id)?;
            (managed, stable, frames_checked)
        } else {
            let managed = self.live_owned_display(connection, req.display_id)?;
            (managed, true, 0usize)
        };
        let mut out = Map::new();
        out.insert("displayId".into(), json!(managed.display_id));
        out.insert("settled".into(), json!(true));
        out.insert("stable".into(), json!(stable));
        out.insert("framesChecked".into(), json!(frames_checked));
        Ok(out)
    }

    /// Wait for a display to finish painting after an action by polling consecutive
    /// frames until two match or the bounded poll budget expires.
    fn settle_and_capture(
        &self,
        connection: u64,
        display_id: i64,
    ) -> Result<(ManagedDisplay, CapturedFrame, bool, usize), CoreError> {
        let interval = self.backend.settle_poll_interval();
        let max_polls = self.backend.settle_max_polls().max(2);
        let mut prev: Option<CapturedFrame> = None;
        let mut managed = self.live_owned_display_for_action(connection, display_id)?;
        for poll in 0..max_polls {
            if !interval.is_zero() {
                std::thread::sleep(interval);
            }
            let bounds = self
                .live_owned_display_for_action(connection, display_id)?
                .bounds;
            let frame = self
                .backend
                .capture_display(bounds)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            // The user can take over during the capture, and Windows can move the display.
            managed = self.live_owned_display_for_action(connection, display_id)?;
            if managed.bounds != bounds {
                prev = None;
                continue;
            }
            if prev.as_ref().is_some_and(|p| p == &frame) {
                return Ok((managed, frame, true, poll + 1));
            }
            prev = Some(frame);
        }
        let final_frame = prev.ok_or_else(|| CoreError::failed("settle captured no frames"))?;
        Ok((managed, final_frame, false, max_polls))
    }

    /// The window the agent holds the button on, while it shows on `managed`.
    pub(super) fn held_window(
        &self,
        managed: &ManagedDisplay,
    ) -> Result<Option<WindowInfo>, CoreError> {
        let Some(pressed) = &managed.pressed else {
            return Ok(None);
        };
        Ok(self.agent_windows()?.into_iter().find(|w| {
            (w.hwnd, w.pid) == (pressed.hwnd, pressed.pid)
                && window_belongs_to_display(w.bounds, managed.bounds)
        }))
    }

    /// The window that gets a move: the one the button is held on, wherever the pointer went,
    /// else the one under the point.
    pub(super) fn resolve_pointer_target(
        &self,
        managed: &ManagedDisplay,
        screen_x: i32,
        screen_y: i32,
        x: f64,
        y: f64,
    ) -> Result<WindowInfo, CoreError> {
        if managed.pressed.is_some() {
            if let Some(held) = self.held_window(managed)? {
                return Ok(held);
            }
            self.end_press(managed.display_id);
        }
        self.resolve_window_at(managed, screen_x, screen_y, x, y)
    }

    pub(super) fn resolve_keyboard_target(
        &self,
        managed: &ManagedDisplay,
    ) -> Result<WindowInfo, CoreError> {
        let all = self.agent_windows()?;
        let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let on_display: Vec<WindowInfo> = all
            .into_iter()
            .filter(|w| !w.minimized && window_belongs_to_display(w.bounds, managed.bounds))
            .collect();
        if let Some(focused) = managed.focused_window
            && let Some(win) = on_display.iter().find(|w| w.hwnd == focused)
        {
            return Ok(win.clone());
        }
        on_display.into_iter().next().ok_or_else(|| {
            CoreError::not_found(format!(
                "no visible window on display {} to receive keyboard input",
                managed.display_id
            ))
        })
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "validated non-negative finite zoom coordinates are clamped to frame u32 dimensions"
)]
fn parse_zoom_region(
    region: [f64; 4],
    frame_width: u32,
    frame_height: u32,
) -> Result<(u32, u32, u32, u32), CoreError> {
    let [x0, y0, x1, y1] = region;
    if !region.iter().all(|v| v.is_finite()) {
        return Err(CoreError::invalid("region coordinates must be finite"));
    }
    if x0 < 0.0 || y0 < 0.0 || x1 <= x0 || y1 <= y0 {
        return Err(CoreError::invalid(
            "region must be [x0, y0, x1, y1] with x0 < x1 and y0 < y1",
        ));
    }
    let rx0 = (x0.floor() as u32).min(frame_width);
    let ry0 = (y0.floor() as u32).min(frame_height);
    let rx1 = (x1.ceil() as u32).min(frame_width);
    let ry1 = (y1.ceil() as u32).min(frame_height);
    if rx1 <= rx0 || ry1 <= ry0 {
        return Err(CoreError::invalid(format!(
            "region {region:?} falls outside frame {frame_width}x{frame_height}"
        )));
    }
    Ok((rx0, ry0, rx1 - rx0, ry1 - ry0))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "validated finite display-local coordinates fit within i32 screen space"
)]
pub(super) fn display_point_to_screen(
    display: ScreenRect,
    x: f64,
    y: f64,
) -> Result<(i32, i32), CoreError> {
    if !x.is_finite() || !y.is_finite() {
        return Err(CoreError::invalid("coordinates must be finite numbers"));
    }
    let rx = x.round();
    let ry = y.round();
    if rx < 0.0 || ry < 0.0 || rx >= f64::from(display.width) || ry >= f64::from(display.height) {
        return Err(CoreError::invalid(format!(
            "point ({x}, {y}) is outside display bounds {}x{}",
            display.width, display.height
        )));
    }
    Ok((
        display.x.saturating_add(rx as i32),
        display.y.saturating_add(ry as i32),
    ))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "validated finite placement coordinates and strictly positive dimensions fit in i32/u32"
)]
fn compute_placed_rect(
    display: ScreenRect,
    current: ScreenRect,
    req: &PlaceWindowRequest,
) -> Result<ScreenRect, CoreError> {
    for (name, val) in [
        ("x", req.x),
        ("y", req.y),
        ("width", req.width),
        ("height", req.height),
    ] {
        if let Some(v) = val
            && !v.is_finite()
        {
            return Err(CoreError::invalid(format!("{name} must be finite")));
        }
    }
    let width = match req.width {
        Some(w) if w > 0.0 => (w.round() as u32).min(display.width).max(1),
        Some(_) => return Err(CoreError::invalid("width must be above 0")),
        None => current.width.min(display.width).max(1),
    };
    let height = match req.height {
        Some(h) if h > 0.0 => (h.round() as u32).min(display.height).max(1),
        Some(_) => return Err(CoreError::invalid("height must be above 0")),
        None => current.height.min(display.height).max(1),
    };
    let rel_x = req.x.map_or(0, |v| {
        (v.round() as i32).clamp(0, display.width.saturating_sub(width).cast_signed())
    });
    let rel_y = req.y.map_or(0, |v| {
        (v.round() as i32).clamp(0, display.height.saturating_sub(height).cast_signed())
    });
    Ok(ScreenRect::new(
        display.x.saturating_add(rel_x),
        display.y.saturating_add(rel_y),
        width,
        height,
    ))
}
