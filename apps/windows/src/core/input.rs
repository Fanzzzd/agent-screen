//! Display-scoped window enumeration, non-activating placement, capture/settle,
//! and background pointer/keyboard dispatch for `WindowsCore`.

use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::capture::CapturedFrame;
use crate::win::ccd::ScreenRect;
use crate::win::windows::{MouseButton, WindowInfo, parse_key_chord, window_belongs_to_display};
use agent_screen_mcp::protocol::{
    ClickRequest, KeyRequest, ListWindowsRequest, PlaceWindowRequest, TypeRequest,
};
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
    fn sync_window_tracking(
        &self,
        display_id: u64,
        all_windows: &[WindowInfo],
        bounds: ScreenRect,
    ) -> HashMap<u64, u32> {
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
        let all = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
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
        let req: PlaceWindowRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        let raw_window_id = req.window_id.ok_or_else(|| {
            CoreError::invalid("windowId is required to place a window on Windows")
        })?;
        let hwnd = u64::try_from(raw_window_id)
            .map_err(|_| CoreError::invalid("windowId must be a non-negative integer"))?;

        let all = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let existing = all.into_iter().find(|w| w.hwnd == hwnd).ok_or_else(|| {
            CoreError::not_found(format!("window {hwnd} does not exist or is not visible"))
        })?;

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

        self.backend
            .place_window_no_activate(hwnd, target)
            .map_err(|e| CoreError::failed(e.to_string()))?;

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

    pub(super) fn handle_click(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ClickRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        if req.real_input {
            return Err(CoreError::invalid(
                "real_input is not yet supported on Windows",
            ));
        }
        if !req.modifiers.is_empty() {
            return Err(CoreError::invalid(
                "click modifiers are not yet supported on Windows",
            ));
        }
        let button = match req.button.as_str() {
            "" | "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => return Err(CoreError::invalid(format!("unsupported button {other:?}"))),
        };
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, req.x, req.y)?;
        let all = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
        let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let target = all
            .into_iter()
            .find(|w| {
                !w.minimized
                    && window_belongs_to_display(w.bounds, managed.bounds)
                    && w.bounds.contains_point(screen_x, screen_y)
            })
            .ok_or_else(|| {
                CoreError::not_found(format!(
                    "no window on display {} covers ({}, {})",
                    managed.display_id, req.x, req.y
                ))
            })?;

        self.backend
            .post_click_screen(target.hwnd, screen_x, screen_y, button, req.count.max(1))
            .map_err(|e| CoreError::failed(e.to_string()))?;
        if let Some(d) = self.registry.lock().displays.get_mut(&managed.display_id) {
            d.focused_window = Some(target.hwnd);
        }

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!("background"));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_type(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: TypeRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        if req.via_input_method {
            return Err(CoreError::invalid(
                "viaInputMethod is not yet supported on Windows",
            ));
        }
        if req.input_source.is_some() {
            return Err(CoreError::invalid(
                "inputSource selection is not yet supported on Windows",
            ));
        }
        let target = self.resolve_keyboard_target(&managed)?;
        self.backend
            .post_text(target.hwnd, &req.text)
            .map_err(|e| CoreError::failed(e.to_string()))?;

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!("background"));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_key(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: KeyRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        if req.via_input_method {
            return Err(CoreError::invalid(
                "viaInputMethod is not yet supported on Windows",
            ));
        }
        if req.input_source.is_some() {
            return Err(CoreError::invalid(
                "inputSource selection is not yet supported on Windows",
            ));
        }
        let chord = parse_key_chord(&req.keys).map_err(CoreError::invalid)?;
        let target = self.resolve_keyboard_target(&managed)?;
        self.backend
            .post_key_chord(target.hwnd, &chord)
            .map_err(|e| CoreError::failed(e.to_string()))?;

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!("background"));
        out.insert("windowId".into(), json!(target.hwnd));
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
        let mut last_managed = self.live_owned_display(connection, display_id)?;
        for poll in 0..max_polls {
            if !interval.is_zero() {
                std::thread::sleep(interval);
            }
            last_managed = self.live_owned_display(connection, display_id)?;
            let frame = self
                .backend
                .capture_display(last_managed.bounds)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            if prev.as_ref().is_some_and(|p| p == &frame) {
                return Ok((last_managed, frame, true, poll + 1));
            }
            prev = Some(frame);
        }
        let final_frame = prev.ok_or_else(|| CoreError::failed("settle captured no frames"))?;
        Ok((last_managed, final_frame, false, max_polls))
    }

    fn resolve_keyboard_target(&self, managed: &ManagedDisplay) -> Result<WindowInfo, CoreError> {
        let all = self
            .backend
            .list_windows()
            .map_err(|e| CoreError::failed(e.to_string()))?;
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
fn display_point_to_screen(display: ScreenRect, x: f64, y: f64) -> Result<(i32, i32), CoreError> {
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
