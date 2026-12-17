mod actions;
mod setup;

use super::{By, DebugPointerEvent, Shell, fit_into, rect};
use crate::mac::native;
use crate::mac::viewer_input;
use crate::phone;
use crate::ui::peek;
use crate::ui::viewer::{self, Viewer};
use agent_screen_model::phone::PhoneId;
use gpui::{App, Context};
use objc2_foundation::NSRect;
use std::time::{Duration, Instant};

impl Shell {
    pub(crate) fn debug_phones(&self, cx: &App) -> serde_json::Value {
        let tile = self
            .peek
            .handle()
            .and_then(|peek| peek.read(cx).ok())
            .map_or(peek::TILE_WIDTH, |peek| peek.tile);
        let phone_tiles: serde_json::Map<String, serde_json::Value> = self
            .core
            .read(cx)
            .phones
            .shown()
            .iter()
            .map(|p| {
                let width = peek::ROW.phone_tile(tile, p.info.logical_size());
                (p.info.id.clone(), serde_json::json!(width))
            })
            .collect();
        let viewer_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        // The phone Viewer's window, in global top-left points, whether
        // WindowServer draws its shadow, and its card and controls as last
        // painted, in points from the window's top-left corner.
        let (frame, shadow) = match (&self.viewer, &viewer_phone) {
            (Some((_, window)), Some(_)) => {
                let f = native::window_frame(window);
                let top = native::primary_height() - f.origin.y - f.size.height;
                (
                    Some([f.origin.x, top, f.size.width, f.size.height]),
                    Some(native::has_shadow(window)),
                )
            }
            _ => (None, None),
        };
        let controls: serde_json::Map<String, serde_json::Value> = viewer_phone
            .is_some()
            .then(viewer::phone_controls)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, rect)| (id.to_string(), serde_json::json!(rect)))
            .collect();
        let drawn = self
            .viewer
            .as_ref()
            .and_then(|(viewer, _)| viewer.read(cx).ok());
        let notice = drawn.and_then(|v| v.phone_notice().map(str::to_string));
        let stream_notice = self.viewer.as_ref().and_then(|(viewer, _)| {
            viewer
                .read(cx)
                .ok()
                .and_then(|v| v.active_phone_stream_notice(cx))
                .map(|n| viewer::phone_stream_notice_text(&n))
        });
        let setup_code = viewer_phone.as_ref().and_then(|_| {
            self.viewer
                .as_ref()
                .and_then(|(viewer, _)| viewer.read(cx).ok().and_then(Viewer::setup_code))
        });
        let shown_infos: Vec<agent_screen_model::phone::PhoneInfo> = self
            .core
            .read(cx)
            .phones
            .shown()
            .iter()
            .map(|p| p.info.clone())
            .collect();
        let phone_debug = phone::debug_state(&shown_infos, &self.phone_streams.read(cx).debug());
        let mut out = serde_json::json!({
            "viewerPhone": viewer_phone,
            "viewerFrame": frame,
            "viewerShadow": shadow,
            "viewerControls": controls,
            "viewerNotice": notice,
            "viewerStreamNotice": stream_notice,
            "viewerSetupCode": setup_code,
            "viewerDrawnPhone": drawn.and_then(|v| v.phone.clone()),
            "viewerCollapsing": drawn.is_some_and(|v| v.collapsing),
            "peekShown": self.peek.shown(),
            "peekTile": tile,
            "peekPhoneTiles": phone_tiles,
            "deviceCardShown": self.device_card_shown,
            "dismissedPhones": self
                .core
                .read(cx)
                .phones
                .dismissed
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
        });
        if let (Some(dst), Some(src)) = (out.as_object_mut(), phone_debug.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        out
    }

    /// Tests: a click on the phone Viewer's control `id`, at its middle,
    /// queued on AppKit's event loop as the user's click arrives.
    pub(crate) fn debug_phone_viewer_click(&self, id: &str) -> Result<(), String> {
        let (Some(phone_id), Some((_, window))) = (&self.viewer_phone, &self.viewer) else {
            return Err("the Viewer shows no phone".into());
        };
        if !phone::is_test_phone(phone_id) {
            return Err("debugPhoneViewerClick only targets synthetic test phones".into());
        }
        let [x, y, w, h] = viewer::phone_controls()
            .into_iter()
            .find(|(control, _)| *control == id)
            .map(|(_, rect)| rect)
            .ok_or_else(|| format!("the phone Viewer has no {id}"))?;
        native::post_click(window, (x + w / 2.0, y + h / 2.0))
    }

    /// Post one synthetic pointer event into the phone Viewer's window for
    /// `debugPhoneViewerPointer`, on a real or synthetic phone alike. Points
    /// are fractions (`0.0..=1.0`) of the measured `phone-screen` rect. Events
    /// only enter AppKit's queue, so the user's pointer never moves. Returns
    /// the `phone-screen` rect `[x, y, w, h]` in window points.
    pub(crate) fn debug_phone_viewer_pointer(
        &self,
        event: &DebugPointerEvent,
    ) -> Result<[f64; 4], String> {
        use objc2_app_kit::NSEventType;
        let (Some(_), Some((_, window))) = (&self.viewer_phone, &self.viewer) else {
            return Err("the Viewer shows no phone".into());
        };
        let controls = viewer::phone_controls();
        let rect = |id: &str| {
            controls
                .iter()
                .find(|(control, _)| *control == id)
                .map(|(_, rect)| *rect)
                .ok_or_else(|| format!("the phone Viewer has no {id}"))
        };
        let screen = rect("phone-screen")?;
        let [sx, sy, sw, sh] = screen;
        let at = |x: f64, y: f64| (sx + x.clamp(0.0, 1.0) * sw, sy + y.clamp(0.0, 1.0) * sh);
        match event {
            DebugPointerEvent::Down(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseDown, at(*x, *y), 1.0)?;
            }
            DebugPointerEvent::Drag(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseDragged, at(*x, *y), 1.0)?;
            }
            DebugPointerEvent::Up(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseUp, at(*x, *y), 0.0)?;
            }
            DebugPointerEvent::Scroll {
                x,
                y,
                dx,
                dy,
                phase,
            } => native::post_scroll_wheel(window, at(*x, *y), (*dx, *dy), *phase)?,
            DebugPointerEvent::Click(id) => {
                let [x, y, w, h] = rect(id)?;
                native::post_click(window, (x + w / 2.0, y + h / 2.0))?;
            }
        }
        Ok(screen)
    }

    /// Connected phone tile was clicked in Peek.
    pub(crate) fn select_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id, None, cx);
    }

    /// Open the Viewer on a connected phone screen.
    pub(crate) fn open_phone_viewer(
        &mut self,
        id: PhoneId,
        from: Option<NSRect>,
        cx: &mut Context<Self>,
    ) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let info = {
            let core = self.core.read(cx);
            (!core.phones.is_dismissed(&id))
                .then(|| core.phones.get(&id).map(|p| p.info.clone()))
                .flatten()
        };
        let Some(info) = info else {
            return;
        };
        if self.viewer_open && self.viewer_phone.as_deref() == Some(id.as_str()) {
            native::order_front(&window);
            return;
        }
        if let Some(old_display) = self.viewer_display.take() {
            // As a switch to another display does: the Give menu was for the
            // display the Viewer leaves, and leaving it during a Takeover is
            // the user's Done Signal, which asks them with the Control
            // Request card (ADR 0027).
            if self.picker_display(cx).is_some() {
                self.close_picker(false, cx);
            }
            self.streams
                .update(cx, |s, cx| s.want(old_display, "viewer", 0, (0, 0), cx));
            if self.viewer_open {
                self.viewer_left(old_display, By::User, true, cx);
            }
        }
        let lift = viewer
            .update(cx, |viewer, _, _| {
                if viewer.phone.as_ref() != Some(&id) {
                    viewer.take_phone_touch_lift()
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some((phone_id, input)) = lift {
            self.phone_direct_input(phone_id, input, cx);
        }
        self.stop_phone_subscriber("viewer", cx);
        viewer_input::show(None);
        self.viewer_phone = Some(id.clone());

        viewer
            .update(cx, |viewer, _, cx| {
                viewer.sheet = None;
                viewer.display = None;
                viewer.menu_bar = None;
                if viewer.phone.as_ref() != Some(&id) {
                    viewer.clear_phone_notice();
                    viewer.clear_phone_stream_notice_state();
                }
                viewer.phone = Some(id.clone());
                viewer.collapsing = false;
                viewer.switches += 1;
                cx.notify();
            })
            .ok();

        let Some((_, visible)) = self.host_screen() else {
            return;
        };
        let portrait = info.logical_size().1 >= info.logical_size().0;
        let keys = portrait
            && !agent_screen_model::phone_caps::side_keys(phone::caps(&info).keys).is_empty();
        let (w, h) = Viewer::phone_card_size(
            info.logical_size(),
            (visible.size.width, visible.size.height),
            keys,
        );
        if self.viewer_open {
            self.remember_resting(&window);
        }
        let frame = rect(
            (visible.origin.x + (visible.size.width - w) / 2.0).round(),
            (visible.origin.y + (visible.size.height - h) / 2.0).round(),
            w,
            h,
        );
        self.viewer_generation += 1;
        if self.viewer_open {
            native::set_frame_later(&window, frame);
            self.set_morphing(false, cx);
        } else {
            let from = from.unwrap_or_else(|| self.anchor());
            let shown = window.clone();
            native::later(move || {
                native::set_alpha(&shown, 0.0);
                native::set_frame(&shown, fit_into(frame, from));
                native::order_front(&shown);
                native::animate_frame(&shown, frame, 0.45, native::Curve::Spring);
                native::animate_alpha(&shown, 1.0, 0.16, native::Curve::Settle);
            });
            self.set_morphing(true, cx);
            let generation = self.viewer_generation;
            self.after(Duration::from_millis(450), cx, move |shell, cx| {
                if shell.viewer_generation == generation {
                    shell.set_morphing(false, cx);
                }
            });
        }
        self.viewer_open = true;
        self.sync_card(cx);
        self.resting = Some(frame);
        self.viewer_settled_at = Instant::now() + Duration::from_millis(460);
        if !info.available {
            let changed = Self::make_phone_changed_cb(cx);
            phone::on_surface_opened(&info, changed);
        }
        self.phone_streams
            .update(cx, |s, cx| s.want(info, "viewer", 90, cx));
        if let Some(peek) = self.peek.handle() {
            peek.update(cx, |peek, _, cx| {
                peek.active = None;
                peek.active_phone = Some(id);
                cx.notify();
            })
            .ok();
        }
    }

    pub(crate) fn refresh_phones(&mut self, cx: &mut Context<Self>) {
        if self.phone_discovering {
            self.phone_refresh_pending = true;
            return;
        }
        self.phone_discovering = true;
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async { phone::discover_all() })
                .await;
            this.update(cx, |shell, cx| {
                shell.phone_discovering = false;
                // Peek's phone tiles: which phones, and their sizes. One
                // phone seen two ways swaps tiles with no change in count.
                let tiles = |shell: &Self, cx: &Context<Self>| -> Vec<(PhoneId, (u32, u32))> {
                    shell
                        .core
                        .read(cx)
                        .phones
                        .shown()
                        .iter()
                        .map(|p| (p.info.id.clone(), p.info.screen_size))
                        .collect()
                };
                let before = tiles(shell, cx);
                let gone = shell.core.update(cx, |core, cx| {
                    core.sync_phones_with_grace(discovered, 3, cx)
                });
                let infos: Vec<agent_screen_model::phone::PhoneInfo> = shell
                    .core
                    .read(cx)
                    .phones
                    .devices
                    .values()
                    .map(|p| p.info.clone())
                    .collect();
                if shell.viewer_open
                    && let Some(vid) = shell.viewer_phone.clone()
                    && !shell.core.read(cx).phones.is_absent(&vid)
                    && let Some(info) = infos.iter().find(|i| i.id == vid && !i.available).cloned()
                {
                    let changed = Self::make_phone_changed_cb(cx);
                    phone::on_surface_opened(&info, changed);
                }
                shell.phone_streams.update(cx, |s, cx| {
                    for id in &gone {
                        s.drop_phone(id);
                    }
                    // A phone set up while Peek or the Viewer shows it
                    // starts its picture.
                    for info in &infos {
                        s.update_info(info, cx);
                    }
                });
                if shell.peek.shown() && tiles(shell, cx) != before {
                    shell.show_peek(cx);
                }
                if shell.device_card_shown {
                    shell.sync_device_card(cx);
                }
                if std::mem::take(&mut shell.phone_refresh_pending) {
                    shell.refresh_phones(cx);
                } else if let Some((viewer, _)) = &shell.viewer {
                    viewer
                        .update(cx, |v, _, cx| {
                            if v.phone_retrying {
                                v.phone_retrying = false;
                                cx.notify();
                            }
                        })
                        .ok();
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn answer_phone_access(&mut self, req_id: u64, allow: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.answer_phone_access(req_id, allow, cx));
        self.sync_card(cx);
    }

    pub(crate) fn phone_take_over(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.take_over_phone(id, cx));
    }

    pub(crate) fn phone_hand_back(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.hand_back_phone(id, cx));
    }

    /// `who` (Peek, the Viewer or the Help Card) stops showing phones. A
    /// USB iPhone nothing shows and no Agent Session uses lets its video
    /// tunnel go a moment later; showing it again starts one.
    pub(super) fn stop_phone_subscriber(&mut self, who: &'static str, cx: &mut Context<Self>) {
        self.phone_streams.update(cx, |s, _| s.stop_subscriber(who));
        self.after(Duration::from_secs(2), cx, |shell, cx| {
            let unused: Vec<PhoneId> = shell
                .core
                .read(cx)
                .phones
                .devices
                .values()
                .filter(|p| !p.is_live())
                .map(|p| p.info.id.clone())
                .filter(|id| !phone::shown(id, cx))
                .collect();
            for id in unused {
                phone::released(&id);
            }
        });
    }

    /// Keep Control on a phone's Control Request card: the Takeover stays.
    pub(crate) fn phone_keep_control(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.keep_control(id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    /// Take Over on a phone's Help Card: the Viewer opens on the phone in
    /// a Takeover, as for a display.
    pub(crate) fn phone_open_for_help(&mut self, id: &str, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id.to_owned(), None, cx);
        self.core
            .update(cx, |core, cx| core.take_over_phone(id, cx));
        self.sync_card(cx);
    }

    /// Continue on a phone's Help Card: the agent goes on without a
    /// Takeover.
    pub(crate) fn phone_continue(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.continue_phone(id, cx));
        self.sync_card(cx);
    }

    /// Later on a phone's Help Card: the card steps aside until the agent
    /// asks again; the orange icon and Peek still show it.
    pub(crate) fn phone_help_later(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.put_off_help(id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    pub(crate) fn phone_disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.disconnect_phone(id, true, cx));
    }

    /// Remove a phone/device from Peek and Agent Screen until the user adds it
    /// back from Add Device. Closes its Viewer if open, detaches any live
    /// agent, stops streaming, and persists the removal.
    pub(crate) fn remove_phone(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(ep) = phone::endpoints::remove_endpoint_returning(id) {
            if self.viewer_open && self.viewer_phone.as_deref() == Some(id) {
                self.close_viewer(By::User, cx);
            }
            self.phone_streams.update(cx, |s, _| {
                s.drop_phone(id);
            });
            // Detach any live agent session, cancel pending access waiters,
            // wake control waiters, and evict from `core.phones` immediately
            // without persisting to `dismissed-phones`.
            self.core.update(cx, |core, cx| {
                let pending_reqs: Vec<u64> = core
                    .phones
                    .requests
                    .iter()
                    .filter(|r| r.phone_id == id)
                    .map(|r| r.id)
                    .collect();
                for req_id in pending_reqs {
                    core.cancel_phone_access(req_id, cx);
                }
                core.disconnect_phone(id, true, cx);
                core.wake_phone_control(id, &serde_json::json!({ "event": "disconnectedByUser" }));
                core.phones.devices.remove(id);
                core.phones.kept.remove(id);
                core.phone_trees.remove(id);
                phone::disconnected(id);
                cx.notify();
            });
            if let Some((card, _)) = &self.device_card {
                card.update(cx, |_, _, cx| cx.notify()).ok();
            }
            if self.peek.shown() {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            // Tear down the remote transport (`adb disconnect` / WDA tunnels)
            // off the main thread BEFORE scanning phones so `adb devices -l`
            // cannot resurrect a just-removed wireless Android.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        phone::endpoints::disconnect_remote(&ep);
                    })
                    .await;
                this.update(cx, |shell, cx| {
                    shell.refresh_phones(cx);
                })
                .ok();
            })
            .detach();
            return;
        }
        let affected = self.core.update(cx, |core, cx| core.dismiss_phone(id, cx));
        if self.viewer_open
            && self
                .viewer_phone
                .as_ref()
                .is_some_and(|vp| affected.contains(vp))
        {
            self.close_viewer(By::User, cx);
        }
        self.phone_streams.update(cx, |s, _| {
            for pid in &affected {
                s.drop_phone(pid);
            }
        });
        if self.peek.shown() {
            self.show_peek(cx);
        }
        self.sync_card(cx);
    }

    /// Re-add a previously removed phone/device and refresh Peek/DeviceCard.
    pub(crate) fn restore_phone(&mut self, id: &str, cx: &mut Context<Self>) {
        let restored = self.core.update(cx, |core, cx| core.restore_phone(id, cx));
        if restored {
            if self.peek.shown() {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            self.refresh_phones(cx);
        }
    }

    /// Re-add currently offline removed phones/devices without touching
    /// connected devices the user chose to keep removed.
    pub(crate) fn restore_offline_phones(&mut self, cx: &mut Context<Self>) {
        let count = self
            .core
            .update(cx, crate::core::Core::restore_offline_phones);
        if count > 0 {
            if self.peek.shown() {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            self.refresh_phones(cx);
        }
    }
}
