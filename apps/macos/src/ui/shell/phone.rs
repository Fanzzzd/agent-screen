mod actions;
mod setup;

use super::{By, DebugPointerEvent, Shell, rect};
use crate::mac::native;
use crate::mac::viewer_input;
use crate::phone;
use crate::phone::stream::PhoneSurface;
use crate::ui::peek;
use crate::ui::viewer::{self, Viewer};
use agent_screen_model::phone::PhoneId;
use gpui::{App, Context};
use objc2_foundation::NSRect;
use std::time::Duration;

impl Shell {
    pub(crate) fn debug_phones(&self, cx: &App) -> serde_json::Value {
        let catalog = &self.core.read(cx).catalog;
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
            "viewerSetupCode": setup_code,
            "viewerDrawnPhone": drawn.and_then(|v| v.phone.clone()),
            "viewerCollapsing": drawn.is_some_and(|v| v.collapsing),
            "peekShown": self.peek.shown(),
            "peekTile": tile,
            "peekPhoneTiles": phone_tiles,
            "deviceCardShown": self.device_card_shown,
            "addedPhones": catalog.added().map(|(id, _)| id).collect::<Vec<_>>(),
        });
        // Phones the user hasn't added stay out of the user's own instances.
        if agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e") {
            out["foundPhones"] = serde_json::json!(catalog.found.keys().collect::<Vec<_>>());
        }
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
        let Some(info) = self.core.read(cx).phones.get(&id).map(|p| p.info.clone()) else {
            return;
        };
        if self.viewer_open && self.viewer_phone.as_deref() == Some(id.as_str()) {
            native::order_front(&window);
            return;
        }
        self.switch_viewer(&viewer, None, By::User, cx);
        viewer_input::show(None);
        self.viewer_phone = Some(id.clone());

        viewer
            .update(cx, |viewer, _, cx| {
                viewer.sheet = None;
                viewer.display = None;
                viewer.sync_sidebar(cx);
                viewer.menu_bar = None;
                if viewer.phone.as_ref() != Some(&id) {
                    viewer.clear_phone_notice();
                    viewer.clear_phone_setup_preview();
                }
                viewer.phone = Some(id);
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
        let frame = rect(
            (visible.origin.x + (visible.size.width - w) / 2.0).round(),
            (visible.origin.y + (visible.size.height - h) / 2.0).round(),
            w,
            h,
        );
        self.present_viewer(window, frame, from, cx);
        if !info.available {
            let changed = Self::make_phone_changed_cb(cx);
            phone::on_surface_opened(&info, changed);
        }
        self.phone_streams
            .update(cx, |s, cx| s.subscribe(info, PhoneSurface::Viewer, cx));
    }

    fn phone_scan(&self, cx: &Context<Self>) -> phone::hub::Scan {
        let catalog = &self.core.read(cx).catalog;
        let open = self.device_card_wanted;
        catalog.scan(open, open && catalog.network)
    }

    pub(crate) fn refresh_phones(&mut self, cx: &mut Context<Self>) {
        if !self.device_card_wanted && !self.core.read(cx).catalog.tracking() {
            return;
        }
        let generation = self.core.read(cx).catalog.generation;
        let scan = self.phone_scan(cx);
        if self.phone_discovering {
            self.phone_refresh_pending = true;
            return;
        }
        let scope = (scan.local, scan.network);
        self.phone_discovering = true;
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async move { phone::hub::discover(scan) })
                .await;
            this.update(cx, |shell, cx| {
                shell.phone_discovering = false;
                let current = shell.phone_scan(cx);
                if generation != shell.core.read(cx).catalog.generation
                    || scope != (current.local, current.network)
                {
                    shell.phone_refresh_pending = false;
                    shell.refresh_phones(cx);
                    return;
                }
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

    pub(crate) fn next_phone_candidate(&mut self, req: u64, cx: &mut Context<Self>) {
        self.core
            .update(cx, |c, cx| c.next_phone_candidate(req, cx));
        self.card_phone = None;
        self.sync_card(cx);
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
    pub(super) fn stop_phone_subscriber(&mut self, who: PhoneSurface, cx: &mut Context<Self>) {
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
                .filter(|id| !shell.phone_streams.read(cx).wanted(id))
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

    pub(crate) fn forget_endpoint(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(ep) = phone::endpoints::remove_endpoint_returning(id) {
            cx.background_executor()
                .spawn(async move {
                    phone::endpoints::disconnect_remote(&ep);
                })
                .detach();
            self.refresh_phones(cx);
        }
    }

    pub(crate) fn remove_phone(&mut self, id: &str, cx: &mut Context<Self>) {
        let affected = self.core.update(cx, |core, cx| core.remove_device(id, cx));
        for key in &affected {
            if let Some(ep) = phone::endpoints::remove_endpoint_returning(key) {
                cx.background_executor()
                    .spawn(async move {
                        phone::endpoints::disconnect_remote(&ep);
                    })
                    .detach();
            }
        }
        self.routes_changed(cx);
    }

    pub(crate) fn change_phone(&mut self, id: &str, old: Option<&str>, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.choose_route(id, old, cx));
        self.routes_changed(cx);
    }

    pub(crate) fn pair_mirror(&mut self, mir: &str, usb: Option<&str>, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.link_mirror(mir, usb, cx));
        self.routes_changed(cx);
    }

    fn routes_changed(&mut self, cx: &mut Context<Self>) {
        if self.peek.shown() {
            self.show_peek(cx);
        }
        self.sync_card(cx);
        self.refresh_phones(cx);
    }
}
