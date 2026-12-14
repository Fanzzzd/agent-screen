mod actions;

use super::{By, Shell, fit_into, rect};
use crate::mac::native;
use crate::mac::viewer_input;
use crate::phone;
use crate::ui::peek;
use crate::ui::viewer::{self, Viewer};
use agent_screen_model::phone::{PhoneId, PhoneKey};
use gpui::{App, Context};
use objc2_foundation::NSRect;
use std::time::{Duration, Instant};

impl Shell {
    pub fn debug_phones(&self, cx: &App) -> serde_json::Value {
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
        serde_json::json!({
            "viewerPhone": viewer_phone,
            "viewerFrame": frame,
            "viewerShadow": shadow,
            "viewerControls": controls,
            "viewerNotice": notice,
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
            "phoneStreams": self.phone_streams.read(cx).debug(),
            "phoneDirect": self
                .core
                .read(cx)
                .phones
                .shown()
                .iter()
                .map(|p| (p.info.id.clone(), serde_json::json!(crate::phone::takes_direct(&p.info))))
                .collect::<serde_json::Map<_, _>>(),
        })
    }

    /// Tests: a click on the phone Viewer's control `id`, at its middle,
    /// queued on AppKit's event loop as the user's click arrives.
    pub fn debug_phone_viewer_click(&self, id: &str) -> Result<(), String> {
        let (Some(phone_id), Some((_, window))) = (&self.viewer_phone, &self.viewer) else {
            return Err("the Viewer shows no phone".into());
        };
        if !crate::phone::is_test_phone(phone_id) {
            return Err("debugPhoneViewerClick only targets synthetic test phones".into());
        }
        let [x, y, w, h] = viewer::phone_controls()
            .into_iter()
            .find(|(control, _)| *control == id)
            .map(|(_, rect)| rect)
            .ok_or_else(|| format!("the phone Viewer has no {id}"))?;
        native::post_click(window, (x + w / 2.0, y + h / 2.0))
    }

    /// Connected phone tile was clicked in Peek.
    pub fn select_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id, None, cx);
    }

    /// Open the Viewer on a connected phone screen.
    pub fn open_phone_viewer(&mut self, id: PhoneId, from: Option<NSRect>, cx: &mut Context<Self>) {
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

        let _ = viewer.update(cx, |viewer, _, cx| {
            viewer.sheet = None;
            viewer.display = None;
            viewer.menu_bar = None;
            if viewer.phone.as_ref() != Some(&id) {
                viewer.clear_phone_notice();
            }
            viewer.phone = Some(id.clone());
            viewer.collapsing = false;
            viewer.switches += 1;
            cx.notify();
        });

        let Some((_, visible)) = self.host_screen() else {
            return;
        };
        let portrait = info.logical_size().1 >= info.logical_size().0;
        let keys = portrait && !PhoneKey::side_keys(info.platform).is_empty();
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
        self.phone_streams
            .update(cx, |s, cx| s.want(info, "viewer", 90, cx));
        if let Some(peek) = self.peek.handle() {
            let _ = peek.update(cx, |peek, _, cx| {
                peek.active = None;
                peek.active_phone = Some(id);
                cx.notify();
            });
        }
    }

    pub fn refresh_phones(&mut self, cx: &mut Context<Self>) {
        if self.phone_discovering {
            return;
        }
        self.phone_discovering = true;
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async { phone::discover_all() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.phone_discovering = false;
                // Peek's phone tiles: which phones, and their sizes. One
                // phone seen two ways swaps tiles with no change in count.
                let tiles = |shell: &Shell, cx: &Context<Shell>| -> Vec<(PhoneId, (u32, u32))> {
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
                let gone = shell
                    .core
                    .update(cx, |core, cx| core.sync_phones(discovered, cx));
                let infos: Vec<agent_screen_model::phone::PhoneInfo> = shell
                    .core
                    .read(cx)
                    .phones
                    .devices
                    .values()
                    .map(|p| p.info.clone())
                    .collect();
                shell.phone_streams.update(cx, |s, _| {
                    for id in &gone {
                        s.drop_phone(id);
                    }
                    // A phone set up while Peek or the Viewer shows it
                    // starts its picture.
                    for info in &infos {
                        s.update_info(info);
                    }
                });
                if shell.peek.shown() && tiles(shell, cx) != before {
                    shell.show_peek(cx);
                }
                if shell.device_card_shown {
                    shell.sync_device_card(cx);
                }
            });
        })
        .detach();
    }

    pub fn answer_phone_access(&mut self, req_id: u64, allow: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.answer_phone_access(req_id, allow, cx));
        self.sync_card(cx);
    }

    pub fn phone_take_over(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.take_over_phone(&id, cx));
    }

    pub fn phone_hand_back(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.hand_back_phone(&id, cx));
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
    pub fn phone_keep_control(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.keep_control(&id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    /// Take Over on a phone's Help Card: the Viewer opens on the phone in
    /// a Takeover, as for a display.
    pub fn phone_open_for_help(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id.clone(), None, cx);
        self.core
            .update(cx, |core, cx| core.take_over_phone(&id, cx));
        self.sync_card(cx);
    }

    /// Continue on a phone's Help Card: the agent goes on without a
    /// Takeover.
    pub fn phone_continue(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.continue_phone(&id, cx));
        self.sync_card(cx);
    }

    /// Later on a phone's Help Card: the card steps aside until the agent
    /// asks again; the orange icon and Peek still show it.
    pub fn phone_help_later(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.put_off_help(&id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    pub fn phone_disconnect(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.disconnect_phone(&id, true, cx));
    }

    /// Remove a phone/device from Peek and Agent Screen until the user adds it
    /// back from Add Device. Closes its Viewer if open, detaches any live
    /// agent, stops streaming, and persists the removal.
    pub fn remove_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        let affected = self.core.update(cx, |core, cx| core.dismiss_phone(&id, cx));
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
    pub fn restore_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        let restored = self.core.update(cx, |core, cx| core.restore_phone(&id, cx));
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
    pub fn restore_offline_phones(&mut self, cx: &mut Context<Self>) {
        let count = self
            .core
            .update(cx, |core, cx| core.restore_offline_phones(cx));
        if count > 0 {
            if self.peek.shown() {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            self.refresh_phones(cx);
        }
    }
}
