//! Viewer input on the phone's picture: touches, scrolls and keys.

use super::super::Viewer;
use super::super::layout::clamp_to_rect;
use crate::phone::{DirectInput, ScrollPhase};
use crate::ui::shell::{Shell, tell};
use agent_screen_model::phone::{
    PhoneId, PhoneKey, PhoneSession, PointerAction, classify_gesture, map_viewer_point,
};
use agent_screen_model::phone_caps::PointerMode;
use gpui::{
    App, Context, InteractiveElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollDelta, ScrollWheelEvent, TouchPhase, WeakEntity, Window,
};
use std::time::Instant;

impl Viewer {
    /// Wire the user's mouse, wheel and keys on the phone's picture to the
    /// phone. Nothing reaches a phone that isn't available.
    pub(super) fn with_phone_input(
        screen: gpui::Stateful<gpui::Div>,
        phone: &PhoneSession,
        screen_size: (u32, u32),
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let caps = crate::phone::caps(&phone.info);
        let is_direct = caps.pointer == PointerMode::Live;
        let pointer_mode = caps.pointer;
        let available = phone.info.available;
        let pid_down = phone.info.id.clone();
        let pid_up = phone.info.id.clone();
        let pid_scroll = phone.info.id.clone();
        let pid_key = phone.info.id.clone();
        screen
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, ev: &MouseDownEvent, window, cx| {
                    if available {
                        viewer.phone_mouse_down(&pid_down, ev, is_direct, screen_size, window, cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |viewer, ev: &MouseMoveEvent, _, cx| {
                if available {
                    viewer.phone_mouse_move(ev, screen_size, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener({
                    let pid_up = pid_up.clone();
                    move |viewer, ev: &MouseUpEvent, _, cx| {
                        viewer.phone_release(&pid_up, pointer_mode, screen_size, ev, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |viewer, ev: &MouseUpEvent, _, cx| {
                    viewer.phone_release(&pid_up, pointer_mode, screen_size, ev, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(move |viewer, ev: &ScrollWheelEvent, _, cx| {
                if available {
                    viewer.phone_scroll(&pid_scroll, ev, screen_size, cx);
                }
            }))
            .on_key_down(cx.listener(move |viewer, ev: &KeyDownEvent, _, cx| {
                if available {
                    viewer.phone_key_down(&pid_key, ev, cx);
                }
            }))
    }

    fn phone_mouse_down(
        &mut self,
        pid: &PhoneId,
        ev: &MouseDownEvent,
        is_direct: bool,
        screen_size: (u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.phone_focus, cx);
        let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
        if is_direct {
            self.phone_press = None;
            if let Some((rx, ry, rw, rh)) = self.phone_rect.get()
                && let Some((px_x, px_y)) = map_viewer_point(
                    (f64::from(pos.0), f64::from(pos.1)),
                    [f64::from(rx), f64::from(ry), f64::from(rw), f64::from(rh)],
                    screen_size,
                )
            {
                let click_count = i64::try_from(ev.click_count).unwrap_or(i64::MAX).max(1);
                for action in self
                    .phone_pointer
                    .down(pid.clone(), (px_x, px_y), click_count)
                {
                    send_pointer_action(&self.shell, action, cx);
                }
            }
        } else {
            if let Some(action) = self.phone_pointer.cancel() {
                send_pointer_action(&self.shell, action, cx);
            }
            self.phone_press = Some((pid.clone(), Instant::now(), pos));
        }
    }

    fn phone_mouse_move(&mut self, ev: &MouseMoveEvent, screen_size: (u32, u32), cx: &mut App) {
        if self.phone_press.is_some() && !ev.dragging() {
            self.phone_press = None;
        }
        if self.phone_pointer.target().is_none() {
            return;
        }
        let point = self.phone_rect.get().and_then(|r| {
            let (rect, clamped) = clamp_to_rect(ev.position, r);
            map_viewer_point(clamped, rect, screen_size)
        });
        if let Some(action) = self.phone_pointer.move_to(ev.dragging(), point) {
            send_pointer_action(&self.shell, action, cx);
        }
    }

    fn phone_scroll(
        &mut self,
        pid: &PhoneId,
        ev: &ScrollWheelEvent,
        screen_size: (u32, u32),
        cx: &mut App,
    ) {
        let (dx, dy) = match ev.delta {
            ScrollDelta::Lines(p) => (f64::from(p.x) * 28.0, f64::from(p.y) * 28.0),
            ScrollDelta::Pixels(p) => (f64::from(f32::from(p.x)), f64::from(f32::from(p.y))),
        };
        let phase = map_scroll_phase(ev.touch_phase);
        if !should_forward_viewer_scroll(phase, dx, dy) {
            return;
        }
        let (px_x, px_y) = self
            .phone_rect
            .get()
            .and_then(|r| {
                let (rect, clamped) = clamp_to_rect(ev.position, r);
                map_viewer_point(clamped, rect, screen_size)
            })
            .unwrap_or_else(|| {
                (
                    f64::from(screen_size.0) * 0.5,
                    f64::from(screen_size.1) * 0.5,
                )
            });
        let pid = pid.clone();
        tell(&self.shell, cx, move |shell, cx| {
            shell.phone_direct_input(
                pid,
                DirectInput::Scroll {
                    x: px_x,
                    y: px_y,
                    dx,
                    dy,
                    phase,
                },
                cx,
            );
        });
    }

    /// ⌘1 ⌘2 ⌘3 press Home, Recents and Menu, ⌘V pastes, editing keys press
    /// their phone key, and other keys type their character.
    fn phone_key_down(&mut self, pid: &PhoneId, ev: &KeyDownEvent, cx: &mut App) {
        let ks = &ev.keystroke;
        let pid = pid.clone();
        if ks.modifiers.platform && !ks.modifiers.control {
            let key = match ks.key.as_str() {
                "1" => Some(PhoneKey::Home),
                "2" => Some(PhoneKey::Recents),
                "3" => Some(PhoneKey::Menu),
                "v" => {
                    if let Some(text) = cx
                        .read_from_clipboard()
                        .and_then(|item| item.text())
                        .filter(|s| !s.is_empty())
                    {
                        tell(&self.shell, cx, move |shell, cx| {
                            shell.phone_type(pid, text, cx);
                        });
                    }
                    return;
                }
                _ => None,
            };
            if let Some(key) = key {
                tell(&self.shell, cx, move |shell, cx| {
                    shell.phone_key(pid, key, cx);
                });
            }
            return;
        }
        if ks.modifiers.control {
            return;
        }
        let special = match ks.key.as_str() {
            "enter" => Some(PhoneKey::Enter),
            "backspace" => Some(PhoneKey::Backspace),
            "tab" => Some(PhoneKey::Tab),
            "escape" => Some(PhoneKey::Escape),
            "up" => Some(PhoneKey::Up),
            "down" => Some(PhoneKey::Down),
            "left" => Some(PhoneKey::Left),
            "right" => Some(PhoneKey::Right),
            _ => None,
        };
        if let Some(key) = special {
            tell(&self.shell, cx, move |shell, cx| {
                shell.phone_key(pid, key, cx);
            });
        } else if let Some(text) = ks.key_char.clone().filter(|s| !s.is_empty()) {
            tell(&self.shell, cx, move |shell, cx| {
                shell.phone_type(pid, text, cx);
            });
        }
    }
}

/// Send one pointer step to the phone it names.
fn send_pointer_action(shell: &WeakEntity<Shell>, action: PointerAction<PhoneId>, cx: &mut App) {
    let (id, input) = match action {
        PointerAction::Down {
            target,
            point,
            click_count,
        } => (
            target,
            DirectInput::PointerDown {
                x: point.0,
                y: point.1,
                click_count,
            },
        ),
        PointerAction::Drag { target, point } => (
            target,
            DirectInput::PointerDrag {
                x: point.0,
                y: point.1,
            },
        ),
        PointerAction::Up {
            target,
            point,
            click_count,
        } => (
            target,
            DirectInput::PointerUp {
                x: point.0,
                y: point.1,
                click_count,
            },
        ),
    };
    tell(shell, cx, move |shell, cx| {
        shell.phone_direct_input(id, input, cx);
    });
}

/// Map GPUI's trackpad/wheel `TouchPhase` to `ScrollPhase` so downstream
/// scroll workers can detect gesture start/end and filter post-`Ended` inertia.
fn map_scroll_phase(phase: TouchPhase) -> ScrollPhase {
    match phase {
        TouchPhase::Started => ScrollPhase::Began,
        TouchPhase::Moved => ScrollPhase::Changed,
        TouchPhase::Ended | TouchPhase::Cancelled => ScrollPhase::Ended,
    }
}

/// Forward `Began` / `Ended` phase markers even with zero delta so downstream
/// scroll workers track gesture boundaries, while filtering sub-threshold
/// `Changed` micro-jitter.
fn should_forward_viewer_scroll(phase: ScrollPhase, dx: f64, dy: f64) -> bool {
    phase != ScrollPhase::Changed || dx.abs() >= 0.25 || dy.abs() >= 0.25
}

impl Viewer {
    /// Take a pending direct-touch lift and drop any half-made gesture, so the
    /// shell can enqueue the `PointerUp` synchronously before stopping streams.
    pub(crate) fn take_phone_touch_lift(&mut self) -> Option<(PhoneId, DirectInput)> {
        self.phone_press = None;
        self.phone_pointer.cancel().map(|action| match action {
            PointerAction::Up {
                target,
                point,
                click_count,
            } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count,
                },
            ),
            PointerAction::Down {
                target,
                point,
                click_count,
            } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count,
                },
            ),
            PointerAction::Drag { target, point } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count: 1,
                },
            ),
        })
    }

    /// Lift a touch held on a phone and drop a half-made gesture, because the
    /// Viewer is leaving that phone (switch, close, no longer available).
    pub(crate) fn release_phone_touch(&mut self, cx: &mut App) {
        self.phone_press = None;
        if let Some(action) = self.phone_pointer.cancel() {
            send_pointer_action(&self.shell, action, cx);
        }
    }

    /// The left button came up over the picture or outside it. Dispatches by
    /// the active press state rather than the current render's `is_direct`, so
    /// scrcpy starting or stopping mid-gesture never strands a press.
    fn phone_release(
        &mut self,
        pid: &PhoneId,
        pointer: PointerMode,
        screen_size: (u32, u32),
        ev: &MouseUpEvent,
        cx: &mut App,
    ) {
        let click_count = i64::try_from(ev.click_count).unwrap_or(i64::MAX).max(1);
        let Some((rx, ry, rw, rh)) = self.phone_rect.get() else {
            // No picture to map onto: still lift a held touch where it was.
            if let Some(action) = self.phone_pointer.up(None, click_count) {
                send_pointer_action(&self.shell, action, cx);
            }
            self.phone_press = None;
            return;
        };
        let (rect, clamped) = clamp_to_rect(ev.position, (rx, ry, rw, rh));
        if self.phone_pointer.target().is_some() {
            let point = map_viewer_point(clamped, rect, screen_size);
            if let Some(action) = self.phone_pointer.up(point, click_count) {
                send_pointer_action(&self.shell, action, cx);
            }
            self.phone_press = None;
            return;
        }
        let Some((press_pid, started, start_win)) = self.phone_press.take() else {
            return;
        };
        if &press_pid != pid {
            return;
        }
        let Some(start_px) = map_viewer_point(
            (f64::from(start_win.0), f64::from(start_win.1)),
            rect,
            screen_size,
        ) else {
            return;
        };
        let end_px = map_viewer_point(clamped, rect, screen_size).unwrap_or(start_px);
        let held_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut gesture = classify_gesture(start_px, end_px, held_ms, screen_size);
        if let PointerMode::Gesture {
            swipe_ms: (min_ms, max_ms),
        } = pointer
            && let agent_screen_model::phone::ViewerGesture::Swipe { duration_ms, .. } =
                &mut gesture
        {
            *duration_ms = (*duration_ms).clamp(u64::from(min_ms), u64::from(max_ms));
        }
        let pid = pid.clone();
        tell(&self.shell, cx, move |shell, cx| {
            shell.phone_gesture(pid, gesture, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_scroll_preserves_touch_phase_and_forwards_zero_delta_boundaries() {
        assert_eq!(map_scroll_phase(TouchPhase::Started), ScrollPhase::Began);
        assert_eq!(map_scroll_phase(TouchPhase::Moved), ScrollPhase::Changed);
        assert_eq!(map_scroll_phase(TouchPhase::Ended), ScrollPhase::Ended);
        assert_eq!(map_scroll_phase(TouchPhase::Cancelled), ScrollPhase::Ended);

        assert!(should_forward_viewer_scroll(ScrollPhase::Began, 0.0, 0.0));
        assert!(should_forward_viewer_scroll(ScrollPhase::Ended, 0.0, 0.0));
        assert!(!should_forward_viewer_scroll(
            ScrollPhase::Changed,
            0.05,
            -0.10
        ));
        assert!(should_forward_viewer_scroll(
            ScrollPhase::Changed,
            0.0,
            -0.25
        ));
    }
}
