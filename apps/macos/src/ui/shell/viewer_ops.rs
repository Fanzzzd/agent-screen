use super::{By, Shell, differs, rect};
use crate::mac::native;
use crate::mac::viewer_input;
use crate::model::{DisplayId, Rect};
use crate::phone::stream::PhoneSurface;
use crate::ui::viewer::{HEADER, INSET, Viewer};
use agent_screen_model::viewer_frame;
use gpui::{App, Context};
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::NSRect;
use std::time::{Duration, Instant};

fn bounds(r: NSRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

// Retain Retina detail even if the card moves between displays. Chroma
// samples in a 420f frame cover two pixels in each direction.
fn viewer_pixels(display: (f64, f64), card: (f64, f64)) -> (u32, u32) {
    let width = card.0 - 2. * f64::from(INSET);
    let height = card.1 - f64::from(HEADER + INSET);
    let scale = (width / display.0).min(height / display.1).min(1.);
    let pixels = |side: f64| crate::num::trunc_u32((side * scale).ceil().max(1.)) * 2;
    (pixels(display.0), pixels(display.1))
}

#[test]
fn viewer_capture_fits_the_picture_without_upscaling() {
    assert_eq!(viewer_pixels((2560., 1600.), (816., 560.)), (1600, 1000));
    assert_eq!(viewer_pixels((1080., 1920.), (600., 860.)), (900, 1600));
    assert_eq!(viewer_pixels((640., 400.), (816., 560.)), (1280, 800));
    assert_eq!(viewer_pixels((1280., 800.), (794., 547.)), (1556, 974));
}

impl Shell {
    /// Queue a drag of the bottom-right corner without moving the pointer.
    pub(crate) fn debug_viewer_resize(&self, (dx, dy): (f64, f64)) -> Result<(), String> {
        use objc2_app_kit::NSEventType;
        let Some((_, window)) = &self.viewer else {
            return Err("no Viewer".into());
        };
        if !self.viewer_open || Instant::now() < self.viewer_settled_at {
            return Err("the Viewer is not open and settled".into());
        }
        let frame = native::window_frame(window);
        let card = native::frame(window);
        let x = card.origin.x - frame.origin.x + card.size.width - 17.;
        let y = frame.origin.y + frame.size.height - card.origin.y - 5.;
        let to = (x + dx, y + dy);
        native::post_mouse_event(window, NSEventType::LeftMouseDown, (x, y), 1.)?;
        native::post_mouse_event(window, NSEventType::LeftMouseDragged, to, 1.)?;
        native::post_mouse_event(window, NSEventType::LeftMouseUp, to, 0.)
    }

    /// Queue a click on a display's sidebar tile without moving the pointer.
    pub(crate) fn debug_viewer_pick(&self, id: DisplayId, cx: &App) -> Result<(), String> {
        let Some((viewer, window)) = &self.viewer else {
            return Err("no Viewer".into());
        };
        if !self.viewer_open || Instant::now() < self.viewer_settled_at {
            return Err("the Viewer is not open and settled".into());
        }
        let at = viewer
            .read(cx)
            .map_err(|error| error.to_string())?
            .sidebar_tile(id)
            .ok_or("the sidebar shows no such display")?;
        native::post_click(window, at)
    }

    pub(super) fn viewer_resized(&mut self, cx: &mut Context<Self>) {
        let Some((_, window)) = &self.viewer else {
            return;
        };
        if !self.viewer_open {
            return;
        }
        let frame = native::frame(window);
        self.resting = Some(frame);
        if let Some(id) = self.viewer_display
            && let Some(display) = self.core.read(cx).displays.get(id)
        {
            let pixels = viewer_pixels(
                (display.width, display.height),
                (frame.size.width - self.sidebar_width(cx), frame.size.height),
            );
            self.streams.update(cx, |s, cx| {
                s.want(id, "viewer", crate::mac::display::viewer_fps(), pixels, cx);
            });
        }
    }

    /// The display the Viewer shows, open or not.
    pub(crate) fn viewer_display(&self) -> Option<DisplayId> {
        self.viewer_display
    }

    pub(crate) fn open_viewer(&mut self, id: DisplayId, by: By, cx: &mut Context<Self>) {
        self.open_viewer_from(id, None, by, cx);
    }

    /// Show Review Display `id`, where an Open or Save panel keeps an app
    /// that went home from taking input (#700). An open Viewer stays on the
    /// display the user has it on.
    pub(crate) fn open_review_viewer(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if agent_screen_model::hosted_panel::opens_viewer(self.viewer_open) {
            self.open_viewer(id, By::App, cx);
        } else {
            tracing::info!("display {id}: a panel waits in review; the open Viewer stays as it is");
        }
    }

    /// macOS can move an open Viewer when a display connects. Review
    /// reuses that same window, so it won't run the opening layout again.
    pub(super) fn refit_viewer(&self, cx: &mut Context<Self>) {
        if !self.viewer_open {
            return;
        }
        let generation = self.viewer_generation;
        // Read the live card after AppKit handles the screen change and
        // any opening animation has landed. A close or switch supersedes it.
        let wait = self
            .viewer_settled_at
            .saturating_duration_since(Instant::now());
        self.after(wait, cx, move |shell, _| {
            if !shell.viewer_open || shell.viewer_generation != generation {
                return;
            }
            let Some((_, window)) = &shell.viewer else {
                return;
            };
            let card = bounds(native::frame(window));
            // A new Agent Display or Spare may not be in shell.known yet.
            let visible = native::screens().into_iter().filter_map(|(id, _, area)| {
                let user = match shell.stage {
                    Some(stage) => id == stage,
                    None => !crate::mac::cg::is_agent_screen(id),
                };
                user.then(|| bounds(area))
            });
            if let Some(fit) = viewer_frame::after_screen_change(card, visible) {
                let frame = rect(fit.x, fit.y, fit.width, fit.height);
                shell.resting = Some(frame);
                native::set_frame_later(window, frame);
            }
        });
    }

    fn sidebar_width(&self, cx: &App) -> f64 {
        self.viewer
            .as_ref()
            .and_then(|(viewer, _)| viewer.read(cx).ok())
            .map_or(0., Viewer::sidebar_width)
    }

    /// Show the sidebar while the open Viewer has another display to switch
    /// to. A change during the opening animation waits for the next recount.
    pub(super) fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        if !self.viewer_open
            || self.viewer_display.is_none()
            || Instant::now() < self.viewer_settled_at
        {
            return;
        }
        let Ok(grown) = viewer.update(cx, |viewer, _, cx| viewer.sync_sidebar(cx)) else {
            return;
        };
        if !differs(grown, 0.) {
            return;
        }
        let card = bounds(native::frame(&window));
        let Some(visible) = viewer_frame::visible_around(card, &self.viewer_screens())
            .or_else(|| self.host_screen().map(|(_, visible)| bounds(visible)))
        else {
            return;
        };
        viewer_input::finish_resize();
        let fit = viewer_frame::with_sidebar_change(card, visible, grown);
        let frame = rect(fit.x, fit.y, fit.width, fit.height);
        self.resting = Some(frame);
        native::set_frame_later(&window, frame);
    }

    /// The user's screens as `viewer_frame` takes them.
    fn viewer_screens(&self) -> Vec<(Rect, Rect)> {
        self.user_screens()
            .into_iter()
            .map(|(frame, visible)| (bounds(frame), bounds(visible)))
            .collect()
    }

    /// Open the Viewer on a display. It grows out of `from`, or out of the
    /// menu bar icon. Only the user's switch away from a Takeover is a
    /// Done Signal there; the Viewer coming back withdraws one, whoever
    /// opens it, since the user may be watching again (ADR 0027).
    pub(crate) fn open_viewer_from(
        &mut self,
        id: DisplayId,
        from: Option<NSRect>,
        by: By,
        cx: &mut Context<Self>,
    ) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let Some(size) = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| (d.width, d.height))
        else {
            return;
        };
        if self.viewer_open && self.viewer_display == Some(id) {
            native::order_front(&window);
            return;
        }
        let last = viewer
            .update(cx, |viewer, _, _| {
                std::mem::replace(&mut viewer.last_size, size)
            })
            .unwrap_or_default();
        let same_shape = self.viewer_open
            && self.viewer_phone.is_none()
            && !differs(last.0 * size.1, last.1 * size.0);
        self.switch_viewer(&viewer, Some(id), by, cx);
        self.core.update(cx, |core, cx| {
            if core.displays.note_viewer_back(id, Instant::now()) {
                tracing::info!("display {id}: the user is back; the Control Request goes");
                cx.notify();
            }
        });
        let forwarder = self.core.update(cx, |core, _| core.forwarder(id));
        let count = self
            .peek
            .handle()
            .and_then(|peek| peek.read_with(cx, |p, _| p.counts.get(&id).copied()).ok())
            .flatten()
            .unwrap_or(0);
        show_display(&viewer, id, count, cx);
        viewer_input::show(Some((id, forwarder)));

        let Some((_, host)) = self.host_screen() else {
            return;
        };
        let grown = viewer
            .update(cx, |viewer, _, cx| viewer.sync_sidebar(cx))
            .unwrap_or_default();
        let sidebar = self.sidebar_width(cx);
        self.remember_resting(&window);
        let last = self.resting.map(bounds);
        let kept = last
            .filter(|_| same_shape)
            .map(|card| (card.width + grown, card.height));
        let screens = self.viewer_screens();
        let card = viewer_frame::opening(last, grown, &screens, bounds(host), |room| {
            kept.unwrap_or_else(|| {
                let (w, h) = Viewer::card_size(size, room);
                (w + sidebar, h)
            })
        });
        let frame = rect(card.x, card.y, card.width, card.height);
        self.present_viewer(window, frame, from, cx);
        self.refresh_counts(cx);
        self.streams.update(cx, |s, cx| {
            s.want(
                id,
                "viewer",
                crate::mac::display::viewer_fps(),
                viewer_pixels(size, (card.width - sidebar, card.height)),
                cx,
            );
        });
        self.refresh_menu_bar(cx);
    }

    pub(super) fn switch_viewer(
        &mut self,
        viewer: &gpui::WindowHandle<Viewer>,
        display: Option<DisplayId>,
        by: By,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.viewer_display
            && Some(old) != display
        {
            if self.picker_display(cx).is_some_and(|d| Some(d) != display) {
                self.close_picker(false, cx);
            }
            self.streams
                .update(cx, |s, cx| s.want(old, "viewer", 0, (0, 0), cx));
            if self.viewer_open {
                self.viewer_left(old, by, true, cx);
            }
        }
        self.release_viewer_touch(viewer, cx);
        if self.viewer_phone.take().is_some() {
            self.stop_phone_subscriber(PhoneSurface::Viewer, cx);
        }
        self.viewer_display = display;
    }

    fn release_viewer_touch(
        &mut self,
        viewer: &gpui::WindowHandle<Viewer>,
        cx: &mut Context<Self>,
    ) {
        if let Ok(Some((id, input))) = viewer.update(cx, |v, _, _| v.take_phone_touch_lift()) {
            self.phone_direct_input(id, input, cx);
        }
    }

    pub(super) fn present_viewer(
        &mut self,
        window: Retained<NSWindow>,
        frame: NSRect,
        from: Option<NSRect>,
        cx: &mut Context<Self>,
    ) {
        self.viewer_generation += 1;
        if self.viewer_open {
            native::set_frame_later(&window, frame);
            // A switch can cut an open morph short, whose timer then bails.
            self.set_morphing(false, cx);
        } else {
            // Watching only: the keyboard stays with the user's app until
            // they click into the display.
            let from = from.unwrap_or_else(|| self.anchor());
            let start = viewer_frame::morph_frame(
                bounds(frame),
                bounds(from),
                &self.viewer_screens(),
                native::margin(&window),
            );
            let start = rect(start.x, start.y, start.width, start.height);
            tracing::debug!(
                "viewer opens at {frame:?} from {from:?} (start {start:?}), resting {:?}",
                self.resting
            );
            let shown = window;
            native::later(move || {
                native::set_alpha(&shown, 0.0);
                // Ordering out before placing prevents a rapid reopen that
                // interrupts a closing morph from keeping the prior Space.
                let was_key = native::is_key(&shown);
                if native::is_visible(&shown) {
                    native::order_out(&shown);
                }
                native::set_frame(&shown, start);
                native::order_front(&shown);
                if was_key {
                    native::make_key(&shown);
                }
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
        // Until the open animation lands, the window's frame is in flight.
        self.resting = Some(frame);
        self.viewer_settled_at = Instant::now() + Duration::from_millis(460);
        if let Some(peek) = self.peek.handle() {
            peek.update(cx, |peek, _, cx| {
                peek.active = self.viewer_display;
                peek.active_phone.clone_from(&self.viewer_phone);
                cx.notify();
            })
            .ok();
        }
    }

    /// The open Viewer stops showing display `id`: collapsed, or
    /// `switched` to another display. Every way it goes ends a press the
    /// user held there, since no release reaches the display any more;
    /// only the user's own collapse or switch is a Done Signal, and asks
    /// them at once with the Control Request card (ADR 0027).
    pub(super) fn viewer_left(
        &mut self,
        id: DisplayId,
        by: By,
        switched: bool,
        cx: &mut Context<Self>,
    ) {
        let how = agent_screen_model::takeover_end::Departure::of(by == By::User, switched);
        self.core.update(cx, |core, cx| {
            // A press still waiting for Core is released by this
            // departure, so the guard runs from it.
            core.user_input(cx);
            if core.displays.note_viewer_left(id, Instant::now(), how) {
                tracing::info!("display {id}: the user left the Viewer in a Takeover; asking them");
                cx.notify();
            }
        });
    }

    /// For `debugPhones`: the phone the Viewer shows, Peek's display tile
    /// width and each phone tile's width as Peek lays them out.
    /// Tests: each floating panel, by name, with its whole window and its
    /// card in global top-left points, whether it shows, and whether
    /// WindowServer draws its shadow and outline.
    pub(crate) fn debug_panels(&self) -> serde_json::Value {
        let top_left = |f: NSRect| {
            let top = native::primary_height() - f.origin.y - f.size.height;
            serde_json::json!([f.origin.x, top, f.size.width, f.size.height])
        };
        let panels: [(&str, Option<&Retained<NSWindow>>); 10] = [
            ("peek", self.peek.panel()),
            ("viewer", self.viewer.as_ref().map(|(_, w)| w)),
            ("help", self.card.as_ref().map(|(_, w)| w)),
            ("report", self.report_card.as_ref().map(|(_, w)| w)),
            ("resumed", self.resumed_card.as_ref().map(|(_, w)| w)),
            ("update", self.update_card.as_ref().map(|(_, w)| w)),
            ("device", self.device_card.as_ref().map(|(_, w)| w)),
            ("crash", self.crash_card.as_ref().map(|(_, w)| w)),
            ("picker", self.picker.as_ref().map(|(_, w)| w)),
            ("bar", self.bar.as_ref().map(|(_, w)| w)),
        ];
        panels
            .into_iter()
            .filter_map(|(name, window)| {
                let window = window?;
                Some((
                    name.to_string(),
                    serde_json::json!({
                        "window": top_left(native::window_frame(window)),
                        "card": top_left(native::frame(window)),
                        "visible": native::is_visible(window),
                        "shadow": native::has_shadow(window),
                    }),
                ))
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    /// Collapse the Viewer. A Takeover stays: only 让 … 继续 hands the
    /// display back. The user's collapse is a Done Signal there.
    pub(crate) fn close_viewer(&mut self, by: By, cx: &mut Context<Self>) {
        self.close_picker(false, cx);
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        viewer
            .update(cx, |viewer, _, cx| {
                viewer.sheet = None;
                cx.notify();
            })
            .ok();
        if let Some(peek) = self.peek.handle() {
            peek.update(cx, |peek, _, cx| {
                peek.active = None;
                peek.active_phone = None;
                cx.notify();
            })
            .ok();
        }
        if !self.viewer_open {
            return;
        }
        // A display's card and a phone's collapse alike: the card keeps
        // drawing what it showed while it shrinks, and takes no input
        // (`Viewer::takes_input`) until the step below puts it away.
        viewer
            .update(cx, |viewer, _, cx| {
                viewer.collapsing = true;
                cx.notify();
            })
            .ok();
        self.release_viewer_touch(&viewer, cx);
        self.remember_resting(&window);
        self.viewer_open = false;
        if let Some(id) = self.viewer_display {
            self.viewer_left(id, by, false, cx);
        }
        self.sync_card(cx);
        viewer_input::show(None);
        if let Some(id) = self.viewer_display {
            self.streams
                .update(cx, |s, cx| s.want(id, "viewer", 0, (0, 0), cx));
        }
        if self.viewer_phone.take().is_some() {
            self.stop_phone_subscriber(PhoneSurface::Viewer, cx);
        }
        self.viewer_generation += 1;
        let generation = self.viewer_generation;
        // It shrinks back into the menu bar icon (or in place on another
        // display), fading on the way. The fade waits 140 ms, so the card is
        // seen shrinking first.
        let into = viewer_frame::morph_frame(
            bounds(native::frame(&window)),
            bounds(self.anchor()),
            &self.viewer_screens(),
            native::margin(&window),
        );
        let into = rect(into.x, into.y, into.width, into.height);
        self.set_morphing(true, cx);
        native::animate_frame(&window, into, 0.34, native::Curve::Settle);
        let fading = window.clone();
        self.after(Duration::from_millis(140), cx, move |shell, _| {
            if shell.viewer_generation == generation {
                native::animate_alpha(&fading, 0.0, 0.16, native::Curve::EaseIn);
            }
        });
        self.after(Duration::from_millis(320), cx, move |shell, cx| {
            if shell.viewer_generation == generation {
                native::order_out(&window);
                // The display stays, so reopening it keeps its menu bar and
                // skips the switch crossfade.
                let grown = viewer
                    .update(cx, |viewer, _, cx| {
                        viewer.collapsing = false;
                        viewer.phone = None;
                        viewer.clear_phone_setup_preview();
                        cx.notify();
                        viewer.hide_sidebar(cx)
                    })
                    .unwrap_or_default();
                if let Some(resting) = &mut shell.resting {
                    resting.size.width += grown;
                }
            }
        });
    }

    pub(super) fn set_morphing(&self, morphing: bool, cx: &mut Context<Self>) {
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |viewer, _, cx| {
                    if viewer.morphing != morphing {
                        viewer.morphing = morphing;
                        if !morphing {
                            viewer.landed += 1;
                        }
                        cx.notify();
                    }
                })
                .ok();
        }
    }

    /// Where the card rests: the live frame once the open animation has
    /// landed, which follows the user's drags. Mid-animation the frame is
    /// in flight, so the target stays.
    pub(super) fn remember_resting(&mut self, window: &NSWindow) {
        if self.viewer_open && Instant::now() >= self.viewer_settled_at {
            self.resting = Some(native::frame(window));
        }
    }

    /// Give the Viewer the keyboard, as a click on the display would.
    pub(super) fn take_keyboard(&self) {
        if let Some((_, window)) = &self.viewer {
            native::make_key(window);
        }
    }

    /// Whether the Viewer passes input to phone `id` (`Viewer::takes_input`).
    pub(super) fn viewer_takes_input(&self, id: &str, lift: bool, cx: &App) -> bool {
        self.viewer
            .as_ref()
            .and_then(|(viewer, _)| viewer.read(cx).ok())
            .is_some_and(|viewer| viewer.takes_input(id, lift))
    }

    /// The user's first input takes the display over from its agent.
    pub(crate) fn user_input(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.take_over(id, cx));
    }

    /// The header's main button: step in, hand back, or review.
    pub(crate) fn primary(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let Some((ended, takeover)) = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| (d.is_ended(), d.takeover))
        else {
            return;
        };
        if ended {
            self.dismiss(id, cx);
        } else if takeover {
            self.core.update(cx, |core, cx| core.hand_back(id, cx));
        } else {
            self.user_input(id, cx);
            self.take_keyboard();
        }
    }

    /// Open the display that asked for help, ready to operate. No-op for
    /// displays that do not support Takeover (e.g. physical User Displays).
    pub(crate) fn open_for_help(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if !self
            .core
            .read(cx)
            .displays
            .get(id)
            .is_some_and(|d| d.kind.capabilities().allows_takeover)
        {
            return;
        }
        self.hide_peek(cx);
        self.open_viewer(id, By::User, cx);
        self.user_input(id, cx);
    }
}

fn show_display(
    viewer: &gpui::WindowHandle<Viewer>,
    id: DisplayId,
    count: usize,
    cx: &mut Context<Shell>,
) {
    viewer
        .update(cx, |viewer, _, cx| {
            if viewer.sheet.as_ref().is_some_and(|s| s.display != id) {
                viewer.sheet = None;
            }
            if viewer.display != Some(id) {
                viewer.switches += 1;
                viewer.menu_bar = None;
            }
            viewer.phone = None;
            viewer.collapsing = false;
            viewer.display = Some(id);
            viewer.count = count;
            viewer.drop_target = false;
            cx.notify();
        })
        .ok();
}
