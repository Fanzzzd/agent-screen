//! Pointer and keyboard control method handlers for [`super::WindowsCore`]. Input is posted in
//! the background, or goes through a guarded foreground `SendInput` loan.

use super::elements::Outgoing;
use super::input::display_point_to_screen;
use super::{CoreError, ManagedDisplay, WindowsCore, parse_request};
use crate::win::background::PostedInput;
use crate::win::input::{DragPath, wheel_delta_units};
use crate::win::windows::{
    KeyChord, MouseButton, VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT, WindowError, WindowInfo,
    parse_key_chord, parse_modifier_vk, window_belongs_to_display,
};
use agent_screen_mcp::protocol::{
    ClickRequest, DisplayOnlyRequest, DragRequest, HoldKeyRequest, KeyRequest, MoveRequest,
    ScrollRequest, TypeRequest,
};
use agent_screen_model::keychord;
use agent_screen_model::numbers::Sent;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Active delivery tier chosen for a Windows pointer or keyboard action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputRoute {
    /// Background Win32 `PostMessageW` delivery (the cursor stays; an app that takes the front gives it back).
    PostMessage,
    /// Guarded foreground `SendInput` loan (requires Input Queue + Autonomy Mode).
    SendInput,
}

impl InputRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PostMessage => "post_message",
            Self::SendInput => "send_input",
        }
    }
}

pub(super) fn input_reply(route: InputRoute, hwnd: u64) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    out.insert("route".into(), json!(route.as_str()));
    out.insert("windowId".into(), json!(hwnd));
    out
}

fn refuse_input_method(via: bool, source: bool) -> Result<(), CoreError> {
    let what = match (via, source) {
        (true, _) => "viaInputMethod",
        (_, true) => "inputSource selection",
        _ => return Ok(()),
    };
    Err(CoreError::invalid(format!(
        "{what} is not yet supported on Windows"
    )))
}

pub(super) fn parse_modifiers(modifiers: &[String]) -> Result<Vec<u16>, CoreError> {
    let mut vks = Vec::with_capacity(modifiers.len());
    for name in modifiers {
        // A pointer action takes a modifier of either side, not one side's key.
        let vk = parse_modifier_vk(name)
            .filter(|vk| [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN].contains(vk))
            .ok_or_else(|| CoreError::invalid(format!("unsupported modifier {name:?}")))?;
        if !vks.contains(&vk) {
            vks.push(vk);
        }
    }
    Ok(vks)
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
    fn allow_background(&self, pid: u32, to: &str) -> Result<(), CoreError> {
        if self.check_target_policy(pid)?.blocks_background() {
            return Err(CoreError::forbidden(format!(
                "target belongs to a Protected App; enable unrestricted mode to {to} without approval"
            )));
        }
        Ok(())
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

    pub(super) fn record_pointer_and_focus(
        &self,
        display_id: u64,
        x: f64,
        y: f64,
        hwnd: Option<u64>,
    ) {
        if let Some(d) = self.registry.lock().displays.get_mut(&display_id) {
            d.cursor_pos = Some((x, y));
            if let Some(win) = hwnd {
                d.focused_window = Some(win);
            }
        }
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
            None,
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
        Ok(input_reply(route, target.hwnd))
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
        let target = self.resolve_pointer_target(&managed, screen_x, screen_y, req.x, req.y)?;
        self.allow_background(target.pid, "hover")?;
        if !modifier_vks.is_empty() {
            return Err(CoreError::invalid(
                "move with modifiers is not supported on Windows",
            ));
        }
        let held = managed.pressed.as_ref().filter(|p| p.hwnd == target.hwnd);
        // With the button held, a move drags what is under it.
        let going = held.map(|_| self.outgoing(managed.display_id, Sent::Navigate, None));
        let input = PostedInput::Move {
            at: (screen_x, screen_y),
            held: held.map(|held| held.press),
        };
        let moved = delivered(going, self.post(managed.display_id, &target, &input));
        if moved.is_err() {
            self.end_press(managed.display_id);
        }
        moved?;
        self.record_pointer_and_focus(managed.display_id, req.x, req.y, None);
        Ok(input_reply(InputRoute::PostMessage, target.hwnd))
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
        self.make_way(managed.display_id, target.hwnd)?;
        let going = || self.outgoing(managed.display_id, Sent::Navigate, None);
        let route = send_routed(
            req.real_input || !modifier_vks.is_empty() || cross_window,
            || Ok(going()),
            || {
                let drag = PostedInput::Drag {
                    from: (from_sx, from_sy),
                    to: (to_sx, to_sy),
                };
                self.post(managed.display_id, &target, &drag)
            },
            || {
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
                        let going = Some(going());
                        delivered(
                            going,
                            self.backend.send_input_drag(
                                permit,
                                target.hwnd,
                                DragPath {
                                    from: (from_sx, from_sy),
                                    to: (to_sx, to_sy),
                                    onto: dest_window.as_ref().map(|w| (w.hwnd, w.pid)),
                                },
                                &modifier_vks,
                            ),
                        )
                    },
                )
            },
        )?;
        self.record_pointer_and_focus(managed.display_id, req.to_x, req.to_y, Some(target.hwnd));
        Ok(input_reply(route, target.hwnd))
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
        self.allow_background(target.pid, "scroll")?;
        let held = if self.held_window(&managed)?.is_some() {
            managed.pressed.as_ref().map(|p| (p.hwnd, p.press))
        } else {
            self.end_press(managed.display_id);
            None
        };
        let going = || self.outgoing(managed.display_id, Sent::Scroll, None);
        let route = send_routed(
            !modifier_vks.is_empty(),
            || Ok(going()),
            || {
                let input = PostedInput::Scroll {
                    at: (screen_x, screen_y),
                    delta: (req.delta_x, req.delta_y),
                    held,
                };
                self.post(managed.display_id, &target, &input)
            },
            || {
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
                        let going = Some(going());
                        delivered(
                            going,
                            self.backend.send_input_scroll(
                                permit,
                                target.hwnd,
                                screen_x,
                                screen_y,
                                req.delta_x,
                                req.delta_y,
                                &modifier_vks,
                            ),
                        )
                    },
                )
            },
        )?;
        self.record_pointer_and_focus(managed.display_id, req.x, req.y, None);
        Ok(input_reply(route, target.hwnd))
    }

    pub(super) fn handle_type(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: TypeRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        refuse_input_method(req.via_input_method, req.input_source.is_some())?;
        let target = self.resolve_keyboard_target(&managed)?;
        self.allow_background(target.pid, "type")?;
        let going = keychord::text_navigates(&req.text)
            .then(|| self.outgoing(managed.display_id, Sent::Navigate, None));
        let input = PostedInput::Text(&req.text);
        delivered(going, self.post(managed.display_id, &target, &input))?;
        Ok(input_reply(InputRoute::PostMessage, target.hwnd))
    }

    pub(super) fn handle_key(
        &self,
        connection: u64,
        params: &Map<String, Value>,
    ) -> Result<Map<String, Value>, CoreError> {
        let req: KeyRequest = parse_request(params)?;
        let managed = self.live_owned_display_for_action(connection, req.display_id)?;
        refuse_input_method(req.via_input_method, req.input_source.is_some())?;
        let chord = parse_key_chord(&req.keys).map_err(CoreError::invalid)?;
        let target = self.resolve_keyboard_target(&managed)?;
        self.allow_background(target.pid, "send keys")?;
        let going = key_sent(&chord).map(|what| self.outgoing(managed.display_id, what, None));
        let input = PostedInput::Keys(&chord);
        delivered(going, self.post(managed.display_id, &target, &input))?;
        Ok(input_reply(InputRoute::PostMessage, target.hwnd))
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
        let going = || key_sent(&chord).map(|what| self.outgoing(managed.display_id, what, None));
        self.with_foreground_loan(
            &managed,
            target.pid,
            None,
            &format!("holdKey:{}:{}:{}", target.hwnd, req.keys, dur.as_millis()),
            format!("hold key {} on {}", req.keys, target.title),
            req.purpose.as_deref(),
            req.expect_seconds,
            |permit| {
                let going = going();
                delivered(
                    going,
                    self.backend
                        .send_input_hold_key(permit, target.hwnd, &chord, dur),
                )
            },
        )?;

        Ok(input_reply(InputRoute::SendInput, target.hwnd))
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

/// Post one input in the background, or run it in a `loan` of the foreground.
fn send_routed(
    foreground: bool,
    going: impl FnOnce() -> Result<Outgoing, CoreError>,
    post: impl FnOnce() -> Result<(), WindowError>,
    loan: impl FnOnce() -> Result<(), CoreError>,
) -> Result<InputRoute, CoreError> {
    if foreground {
        loan()?;
        return Ok(InputRoute::SendInput);
    }
    let going = going()?;
    delivered(Some(going), post())?;
    Ok(InputRoute::PostMessage)
}

/// Settle `going` with how its input ended: a failure before the first
/// event left the view alone, and any other may have changed it.
pub(super) fn delivered(
    going: Option<Outgoing>,
    sent: Result<(), WindowError>,
) -> Result<(), CoreError> {
    sent.map_err(|why| {
        if why.is_not_sent()
            && let Some(going) = going
        {
            going.withdraw();
        }
        input_error(why)
    })
}

fn input_error(why: WindowError) -> CoreError {
    match why {
        WindowError::NotSent(why) => input_error(*why),
        WindowError::Refused(why) => CoreError::forbidden(why),
        why => CoreError::failed(why.to_string()),
    }
}

fn key_sent(chord: &KeyChord) -> Option<Sent> {
    chord.navigates().then_some(Sent::Navigate)
}

mod click;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_action_takes_no_modifier_of_one_side() {
        for name in ["rshift", "rctrl", "ralt"] {
            // It is a modifier, which a shortcut may name.
            assert!(parse_key_chord(&format!("{name}+a")).is_ok(), "{name}");
            let why = parse_modifiers(&["shift".into(), name.into()]).unwrap_err();
            assert_eq!(why.code, "invalid", "{name}: {why}");
            assert!(why.message.contains(name), "{why}");
        }
        let either = ["shift", "ctrl", "alt"].map(String::from);
        let vks = parse_modifiers(&either).unwrap();
        assert_eq!(vks, [VK_SHIFT, VK_CONTROL, VK_MENU]);
    }
}
