//! Four-tier Windows input router (`CDP` -> `PostMessageW` -> guarded `SendInput`)
//! and pointer/keyboard control method handlers for [`super::WindowsCore`].

use super::backend::CdpAction;
use super::input::display_point_to_screen;
use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::cdp::cdp_modifiers_mask;
use crate::win::input::{parse_modifier_vk, wheel_delta_units};
use crate::win::windows::{MouseButton, WindowInfo, parse_key_chord, window_belongs_to_display};
use agent_screen_mcp::protocol::{
    ClickRequest, DisplayOnlyRequest, DragRequest, HoldKeyRequest, KeyRequest, MouseButtonRequest,
    MoveRequest, ScrollRequest, TypeRequest,
};
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Active delivery tier chosen for a Windows pointer or keyboard action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRoute {
    /// Loopback Chrome DevTools Protocol (`isTrusted: true` background delivery).
    Cdp,
    /// Background Win32 `PostMessageW` delivery (zero focus/cursor disruption).
    PostMessage,
    /// Guarded foreground `SendInput` loan (requires Input Queue + Autonomy Mode).
    SendInput,
}

impl InputRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cdp => "cdp",
            Self::PostMessage => "post_message",
            Self::SendInput => "send_input",
        }
    }
}

/// Pure tier selection for non-UIA pointer and keyboard operations.
pub fn choose_input_route(
    has_cdp: bool,
    real_input: bool,
    requires_send_input: bool,
) -> InputRoute {
    if real_input {
        return InputRoute::SendInput;
    }
    if has_cdp {
        return InputRoute::Cdp;
    }
    if requires_send_input {
        return InputRoute::SendInput;
    }
    InputRoute::PostMessage
}

fn parse_modifiers(modifiers: &[String]) -> Result<Vec<u16>, CoreError> {
    let mut vks = Vec::with_capacity(modifiers.len());
    for name in modifiers {
        let vk = parse_modifier_vk(name)
            .ok_or_else(|| CoreError::invalid(format!("unsupported modifier {name:?}")))?;
        if !vks.contains(&vk) {
            vks.push(vk);
        }
    }
    Ok(vks)
}

fn screen_to_window_local_f64(target: &WindowInfo, screen_x: i32, screen_y: i32) -> (f64, f64) {
    (
        f64::from(screen_x.saturating_sub(target.bounds.x)),
        f64::from(screen_y.saturating_sub(target.bounds.y)),
    )
}

fn modifier_vks_key(vks: &[u16]) -> String {
    let mut sorted = vks.to_vec();
    sorted.sort_unstable();
    sorted
        .iter()
        .map(|vk| format!("{vk:02x}"))
        .collect::<Vec<_>>()
        .join("+")
}

impl WindowsCore {
    fn try_dispatch_cdp(
        &self,
        port: u16,
        title: &str,
        action: &CdpAction,
    ) -> Result<bool, CoreError> {
        match self.backend.dispatch_cdp(port, Some(title), action) {
            Ok(()) => Ok(true),
            Err(err) if err.is_pre_dispatch() => Ok(false),
            Err(err) => Err(CoreError::failed(format!(
                "CDP dispatch failed after delivery started: {err}"
            ))),
        }
    }

    fn find_any_window_at(
        &self,
        managed: &ManagedDisplay,
        screen_x: i32,
        screen_y: i32,
    ) -> Result<Option<WindowInfo>, CoreError> {
        self.window_hit(managed, (screen_x, screen_y), |_| true)
    }

    fn find_window_at(
        &self,
        managed: &ManagedDisplay,
        screen_x: i32,
        screen_y: i32,
    ) -> Result<Option<WindowInfo>, CoreError> {
        self.window_hit(managed, (screen_x, screen_y), |w| {
            window_belongs_to_display(w.bounds, managed.bounds)
        })
    }

    /// The topmost window at a point that is `ours`. One on its way back to the user still
    /// covers what is below it, so real input there would reach it.
    fn window_hit(
        &self,
        managed: &ManagedDisplay,
        (x, y): (i32, i32),
        ours: impl Fn(&WindowInfo) -> bool,
    ) -> Result<Option<WindowInfo>, CoreError> {
        let (all, returning) = self.windows_and_returning()?;
        let _ = self.sync_window_tracking(managed.display_id, &all, managed.bounds);
        let hit = all.into_iter().find(|w| {
            let here = !w.minimized && w.bounds.contains_point(x, y);
            here && (returning.contains(&w.hwnd) || ours(w))
        });
        match hit {
            Some(w) if returning.contains(&w.hwnd) => Err(CoreError::forbidden(format!(
                "window {} is on its way back to the user",
                w.hwnd
            ))),
            hit => Ok(hit),
        }
    }

    pub(super) fn resolve_window_at(
        &self,
        managed: &ManagedDisplay,
        screen_x: i32,
        screen_y: i32,
        req_x: f64,
        req_y: f64,
    ) -> Result<WindowInfo, CoreError> {
        self.find_window_at(managed, screen_x, screen_y)?
            .ok_or_else(|| {
                CoreError::not_found(format!(
                    "no window on display {} covers ({req_x}, {req_y})",
                    managed.display_id
                ))
            })
    }

    fn record_pointer_and_focus(&self, display_id: u64, x: f64, y: f64, hwnd: Option<u64>) {
        if let Some(d) = self.registry.lock().displays.get_mut(&display_id) {
            d.cursor_pos = Some((x, y));
            if let Some(win) = hwnd {
                d.focused_window = Some(win);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal pointer click dispatcher shared by computer and act_on_element"
    )]
    pub(super) fn execute_click_at(
        &self,
        managed: &ManagedDisplay,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        modifiers: &[String],
        real_input: bool,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
    ) -> Result<(InputRoute, WindowInfo), CoreError> {
        let modifier_vks = parse_modifiers(modifiers)?;
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, x, y)?;
        let target = self.resolve_window_at(managed, screen_x, screen_y, x, y)?;
        let policy = self.check_target_policy(target.pid)?;
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);

        if policy.blocks_background() && !real_input {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
            ));
        }

        let route = choose_input_route(cdp_port.is_some(), real_input, !modifier_vks.is_empty());
        let cdp_sent = if route == InputRoute::Cdp
            && let Some(port) = cdp_port
        {
            let (lx, ly) = screen_to_window_local_f64(&target, screen_x, screen_y);
            let action = CdpAction::Click {
                x: lx,
                y: ly,
                button,
                count: count.max(1),
                modifiers: cdp_modifiers_mask(modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            match choose_input_route(false, real_input, !modifier_vks.is_empty()) {
                InputRoute::PostMessage => {
                    self.backend
                        .post_click_screen(target.hwnd, screen_x, screen_y, button, count.max(1))
                        .map_err(|e| CoreError::failed(e.to_string()))?;
                    InputRoute::PostMessage
                }
                InputRoute::SendInput => {
                    let mods_key = modifier_vks_key(&modifier_vks);
                    self.with_foreground_loan(
                        managed,
                        target.pid,
                        None,
                        &format!(
                            "click:{}:{button:?}:{}:{mods_key}:{screen_x},{screen_y}",
                            target.hwnd,
                            count.max(1)
                        ),
                        format!("foreground click on {}", target.title),
                        purpose,
                        expect_seconds,
                        |permit| {
                            self.backend
                                .send_input_click(
                                    permit,
                                    target.hwnd,
                                    screen_x,
                                    screen_y,
                                    button,
                                    count.max(1),
                                    &modifier_vks,
                                )
                                .map_err(|e| CoreError::failed(e.to_string()))
                        },
                    )?;
                    InputRoute::SendInput
                }
                InputRoute::Cdp => unreachable!("CDP disabled in fallback route"),
            }
        };

        self.record_pointer_and_focus(managed.display_id, x, y, Some(target.hwnd));
        Ok((actual_route, target))
    }

    pub(super) fn handle_click(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ClickRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let button = match req.button.as_str() {
            "" | "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            other => return Err(CoreError::invalid(format!("unsupported button {other:?}"))),
        };
        let (route, target) = self.execute_click_at(
            &managed,
            req.x,
            req.y,
            button,
            req.count,
            &req.modifiers,
            req.real_input,
            req.purpose.as_deref(),
            req.expect_seconds,
        )?;
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_move(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: MoveRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let modifier_vks = parse_modifiers(&req.modifiers)?;
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, req.x, req.y)?;
        let target = self.resolve_window_at(&managed, screen_x, screen_y, req.x, req.y)?;
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; enable unrestricted mode to hover without approval",
            ));
        }
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let cdp_sent = if let Some(port) = cdp_port {
            let (lx, ly) = screen_to_window_local_f64(&target, screen_x, screen_y);
            let action = CdpAction::Move {
                x: lx,
                y: ly,
                modifiers: cdp_modifiers_mask(&req.modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let route = if cdp_sent {
            InputRoute::Cdp
        } else if !modifier_vks.is_empty() {
            return Err(CoreError::invalid(
                "move with modifiers requires a CDP-enabled window on Windows",
            ));
        } else {
            self.backend
                .post_move_screen(target.hwnd, screen_x, screen_y)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            InputRoute::PostMessage
        };
        self.record_pointer_and_focus(managed.display_id, req.x, req.y, None);

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_drag(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: DragRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let modifier_vks = parse_modifiers(&req.modifiers)?;
        let (from_sx, from_sy) = display_point_to_screen(managed.bounds, req.from_x, req.from_y)?;
        let (to_sx, to_sy) = display_point_to_screen(managed.bounds, req.to_x, req.to_y)?;
        let target = self.resolve_window_at(&managed, from_sx, from_sy, req.from_x, req.from_y)?;
        let mut policy = self.check_target_policy(target.pid)?;
        // Resolve the top-most window at the drop point across ALL monitors so a
        // straddling user or protected window cannot receive a drop unchecked.
        let dest_window = self.find_any_window_at(&managed, to_sx, to_sy)?;
        if let Some(dest) = dest_window.as_ref()
            && !window_belongs_to_display(dest.bounds, managed.bounds)
        {
            return Err(CoreError::forbidden(
                "drag destination hits a window that does not belong to this Agent Display",
            ));
        }
        let dest_pid = dest_window
            .as_ref()
            .filter(|w| w.pid != target.pid)
            .map(|w| w.pid);
        if let Some(pid) = dest_pid {
            let dest_policy = self.check_target_policy(pid)?;
            policy.protected |= dest_policy.protected;
        }
        if policy.blocks_background() && !req.real_input {
            return Err(CoreError::forbidden(
                "drag endpoint belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
            ));
        }
        let cross_window = !target.bounds.contains_point(to_sx, to_sy)
            || dest_window.as_ref().is_some_and(|w| w.hwnd != target.hwnd);
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let route = choose_input_route(
            cdp_port.is_some() && !cross_window,
            req.real_input,
            !modifier_vks.is_empty() || cross_window,
        );
        let cdp_sent = if route == InputRoute::Cdp
            && let Some(port) = cdp_port
        {
            let (fx, fy) = screen_to_window_local_f64(&target, from_sx, from_sy);
            let (tx, ty) = screen_to_window_local_f64(&target, to_sx, to_sy);
            let action = CdpAction::Drag {
                from_x: fx,
                from_y: fy,
                to_x: tx,
                to_y: ty,
                modifiers: cdp_modifiers_mask(&req.modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            match choose_input_route(
                false,
                req.real_input,
                !modifier_vks.is_empty() || cross_window,
            ) {
                InputRoute::PostMessage => {
                    self.backend
                        .post_drag_screen(target.hwnd, from_sx, from_sy, to_sx, to_sy)
                        .map_err(|e| CoreError::failed(e.to_string()))?;
                    InputRoute::PostMessage
                }
                InputRoute::SendInput => {
                    let mods_key = modifier_vks_key(&modifier_vks);
                    let dest_hwnd = dest_window.as_ref().map_or(0, |w| w.hwnd);
                    self.with_foreground_loan(
                        &managed,
                        target.pid,
                        dest_pid,
                        &format!(
                            "drag:{}->{}:{mods_key}:{from_sx},{from_sy}->{to_sx},{to_sy}",
                            target.hwnd, dest_hwnd
                        ),
                        format!("foreground drag on {}", target.title),
                        req.purpose.as_deref(),
                        req.expect_seconds,
                        |permit| {
                            self.backend
                                .send_input_drag(
                                    permit,
                                    target.hwnd,
                                    from_sx,
                                    from_sy,
                                    to_sx,
                                    to_sy,
                                    &modifier_vks,
                                )
                                .map_err(|e| CoreError::failed(e.to_string()))
                        },
                    )?;
                    InputRoute::SendInput
                }
                InputRoute::Cdp => unreachable!("CDP disabled in fallback route"),
            }
        };

        self.record_pointer_and_focus(managed.display_id, req.to_x, req.to_y, Some(target.hwnd));
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(actual_route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_mouse_button(
        &self,
        connection: u64,
        params: &Map<String, Value>,
        down: bool,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: MouseButtonRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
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
        let target = self.resolve_window_at(&managed, screen_x, screen_y, x, y)?;
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() && !req.real_input {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
            ));
        }
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let route =
            choose_input_route(cdp_port.is_some(), req.real_input, !modifier_vks.is_empty());
        let cdp_sent = if route == InputRoute::Cdp
            && let Some(port) = cdp_port
        {
            let (lx, ly) = screen_to_window_local_f64(&target, screen_x, screen_y);
            let action = CdpAction::MouseButton {
                x: lx,
                y: ly,
                button: MouseButton::Left,
                down,
                modifiers: cdp_modifiers_mask(&req.modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            match choose_input_route(false, req.real_input, !modifier_vks.is_empty()) {
                InputRoute::PostMessage => {
                    self.backend
                        .post_mouse_button_screen(
                            target.hwnd,
                            screen_x,
                            screen_y,
                            MouseButton::Left,
                            down,
                        )
                        .map_err(|e| CoreError::failed(e.to_string()))?;
                    InputRoute::PostMessage
                }
                InputRoute::SendInput => {
                    return Err(CoreError::invalid(
                        "split mouseDown/mouseUp is not supported over foreground SendInput; use click or drag instead",
                    ));
                }
                InputRoute::Cdp => unreachable!("CDP disabled in fallback route"),
            }
        };

        self.record_pointer_and_focus(managed.display_id, x, y, Some(target.hwnd));
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(actual_route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_scroll(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: ScrollRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let modifier_vks = parse_modifiers(&req.modifiers)?;
        if !req.delta_x.is_finite() || !req.delta_y.is_finite() {
            return Err(CoreError::invalid("scroll deltas must be finite"));
        }
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, req.x, req.y)?;
        let target = self.resolve_window_at(&managed, screen_x, screen_y, req.x, req.y)?;
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; enable unrestricted mode to scroll without approval",
            ));
        }
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let route = choose_input_route(cdp_port.is_some(), false, !modifier_vks.is_empty());
        let cdp_sent = if route == InputRoute::Cdp
            && let Some(port) = cdp_port
        {
            let (lx, ly) = screen_to_window_local_f64(&target, screen_x, screen_y);
            let action = CdpAction::Scroll {
                x: lx,
                y: ly,
                delta_x: req.delta_x,
                delta_y: req.delta_y,
                modifiers: cdp_modifiers_mask(&req.modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            match choose_input_route(false, false, !modifier_vks.is_empty()) {
                InputRoute::PostMessage => {
                    self.backend
                        .post_scroll_screen(
                            target.hwnd,
                            screen_x,
                            screen_y,
                            req.delta_x,
                            req.delta_y,
                        )
                        .map_err(|e| CoreError::failed(e.to_string()))?;
                    InputRoute::PostMessage
                }
                InputRoute::SendInput => {
                    let mods_key = modifier_vks_key(&modifier_vks);
                    let dx_units = wheel_delta_units(req.delta_x);
                    let dy_units = wheel_delta_units(req.delta_y);
                    self.with_foreground_loan(
                        &managed,
                        target.pid,
                        None,
                        &format!(
                            "scroll:{}:{mods_key}:{screen_x},{screen_y}:{dx_units},{dy_units}",
                            target.hwnd
                        ),
                        format!("modified scroll on {}", target.title),
                        req.purpose.as_deref(),
                        req.expect_seconds,
                        |permit| {
                            self.backend
                                .send_input_scroll(
                                    permit,
                                    target.hwnd,
                                    screen_x,
                                    screen_y,
                                    req.delta_x,
                                    req.delta_y,
                                    &modifier_vks,
                                )
                                .map_err(|e| CoreError::failed(e.to_string()))
                        },
                    )?;
                    InputRoute::SendInput
                }
                InputRoute::Cdp => unreachable!("CDP disabled in fallback route"),
            }
        };

        self.record_pointer_and_focus(managed.display_id, req.x, req.y, None);
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(actual_route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_type(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: TypeRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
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
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; enable unrestricted mode to type without approval",
            ));
        }
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let cdp_sent = if let Some(port) = cdp_port {
            let action = CdpAction::InsertText {
                text: req.text.clone(),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            self.backend
                .post_text(target.hwnd, &req.text)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            InputRoute::PostMessage
        };

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(actual_route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_key(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: KeyRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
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
        let policy = self.check_target_policy(target.pid)?;
        if policy.blocks_background() {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; enable unrestricted mode to send keys without approval",
            ));
        }
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);
        let cdp_sent = if let Some(port) = cdp_port {
            let action = CdpAction::KeyChord {
                chord: chord.clone(),
            };
            self.try_dispatch_cdp(port, &target.title, &action)?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            self.backend
                .post_key_chord(target.hwnd, &chord)
                .map_err(|e| CoreError::failed(e.to_string()))?;
            InputRoute::PostMessage
        };

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(actual_route.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_hold_key(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: HoldKeyRequest = parse_request(params)?;
        if !req.seconds.is_finite() || req.seconds <= 0.0 || req.seconds > 10.0 {
            return Err(CoreError::invalid("holdKey seconds must be in (0, 10]"));
        }
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        let chord = parse_key_chord(&req.keys).map_err(CoreError::invalid)?;
        let target = self.resolve_keyboard_target(&managed)?;
        let sleep_ms = (req.seconds * 1000.0).min(10_000.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped finite duration in [0, 10000] fits in u64"
        )]
        let dur = Duration::from_millis(sleep_ms as u64);
        self.with_foreground_loan(
            &managed,
            target.pid,
            None,
            &format!("holdKey:{}:{}:{}", target.hwnd, req.keys, dur.as_millis()),
            format!("hold key {} on {}", req.keys, target.title),
            req.purpose.as_deref(),
            req.expect_seconds,
            |permit| {
                self.backend
                    .send_input_hold_key(permit, target.hwnd, &chord, dur)
                    .map_err(|e| CoreError::failed(e.to_string()))
            },
        )?;

        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("route".into(), json!(InputRoute::SendInput.as_str()));
        out.insert("windowId".into(), json!(target.hwnd));
        Ok(out)
    }

    pub(super) fn handle_cursor_position(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: DisplayOnlyRequest = parse_request(params)?;
        let managed = self.live_owned_display(connection, req.display_id)?;
        let mut out = Map::new();
        out.insert("displayId".into(), json!(managed.display_id));
        if let Some((x, y)) = managed.cursor_pos {
            out.insert("x".into(), json!(x));
            out.insert("y".into(), json!(y));
            out.insert("onDisplay".into(), json!(true));
        } else {
            out.insert("onDisplay".into(), json!(false));
            out.insert(
                "note".into(),
                json!("No pointer yet: nothing has clicked or moved on this display."),
            );
        }
        Ok(out)
    }
}
