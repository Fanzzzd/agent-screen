use super::bootstrap::TIDIED;
use super::{By, Shell, beep, contains, intersects, offset, rect, thumbnail_pixels};
use crate::i18n::t;
use crate::mac::native::{self, Native};
use crate::model::{DEFAULT_SIZE, DisplayId};
use crate::ui::peek::{self, Peek};
use agent_screen_model::peek as peek_intent;
use agent_screen_model::phone::PhoneId;
use gpui::{App, Context};
use objc2_foundation::NSRect;
use std::cell::Cell;
use std::time::{Duration, Instant};

// Shell policy seams accept observed geometry/events and return render effects.
// Tests drive these same functions without constructing a panel or app.
pub(super) fn peek_activation(
    intent: &mut peek_intent::Intent,
    event: &Native,
    pointer: peek_intent::Pointer,
    now: u64,
) -> peek_intent::Effect {
    intent.pointer(pointer, now, peek_intent::Timing::default());
    match event {
        Native::IconPressed { gesture } => {
            intent.press(*gesture);
            peek_intent::Effect::None
        }
        Native::IconClicked {
            right: false,
            mouse: true,
        } => intent.release(true),
        Native::IconClicked {
            right: false,
            mouse: false,
        } => intent.activate(),
        _ => peek_intent::Effect::None,
    }
}

pub(super) fn peek_outside_press(
    intent: &mut peek_intent::Intent,
    pointer: peek_intent::Pointer,
    hit: peek_intent::Pointer,
    now: u64,
) -> peek_intent::Effect {
    intent.pointer(pointer, now, peek_intent::Timing::default());
    intent.outside_press(hit)
}

pub(super) fn peek_timer_effect(
    intent: &mut peek_intent::Intent,
    timer: peek_intent::Timer,
    pointer: peek_intent::Pointer,
    now: u64,
    allowed: bool,
) -> peek_intent::Effect {
    if !allowed {
        intent.cancel_timer();
        return peek_intent::Effect::None;
    }
    intent.pointer(pointer, now, peek_intent::Timing::default());
    intent.fire(timer, now)
}

impl Shell {
    pub(super) fn peek_now(&self) -> u64 {
        self.peek_clock.elapsed().as_millis() as u64
    }

    pub(super) fn hover_changed(&mut self, cx: &mut Context<Self>) {
        if TIDIED.with(Cell::get) {
            self.peek_intent.stop();
        }
        if (!self.permissions.complete() && !self.peek_shown)
            || self.settle_until.is_some_and(|t| t > Instant::now())
        {
            self.peek_intent.cancel_timer();
        } else {
            self.peek_intent.pointer(
                self.peek_pointer(),
                self.peek_now(),
                peek_intent::Timing::default(),
            );
        }
        self.schedule_peek_timer(cx);
    }

    pub(super) fn schedule_peek_timer(&mut self, cx: &mut Context<Self>) {
        let pending = self.peek_intent.pending();
        if pending == self.peek_timer {
            return;
        }
        self.peek_timer = pending;
        let Some(timer) = pending else {
            return;
        };
        self.after(
            Duration::from_millis(timer.due_ms.saturating_sub(self.peek_now())),
            cx,
            move |shell, cx| {
                if shell.peek_timer == Some(timer) {
                    shell.peek_timer = None;
                }
                if TIDIED.with(Cell::get) {
                    shell.peek_intent.stop();
                    return;
                }
                let allowed = (shell.permissions.complete() || shell.peek_shown)
                    && !shell.settle_until.is_some_and(|t| t > Instant::now())
                    && (shell.peek_shown || shell.icon_rect().is_some() || shell.stage.is_some());
                let (pointer, now) = (shell.peek_pointer(), shell.peek_now());
                let effect =
                    peek_timer_effect(&mut shell.peek_intent, timer, pointer, now, allowed);
                shell.apply_peek_effect(effect, cx);
                shell.schedule_peek_timer(cx);
            },
        );
    }

    pub(super) fn apply_peek_effect(
        &mut self,
        effect: peek_intent::Effect,
        cx: &mut Context<Self>,
    ) {
        match effect {
            peek_intent::Effect::Show => {
                if !self.show_peek(cx) {
                    self.peek_intent.dismiss();
                    self.peek_timer = None;
                }
            }
            peek_intent::Effect::Hide => self.hide_peek(cx),
            peek_intent::Effect::None => {}
        }
    }

    /// Whether the pointer is on the icon, on Peek, or in the gap between.
    /// Tests on a stage report hover by hand, away from the real pointer.
    pub(super) fn peek_pointer(&self) -> peek_intent::Pointer {
        if self.stage.is_some() {
            return peek_intent::Pointer {
                icon: self.over_icon,
                peek: self.over_card,
            };
        }
        let at = native::mouse_location();
        let on_icon = self.icon.frame().is_some_and(|f| contains(f, at));
        let on_card = self
            .peek
            .as_ref()
            .filter(|_| self.peek_shown)
            .is_some_and(|(_, w)| {
                // Up to the menu bar: Peek hangs 6 pt below the icon.
                let mut f = native::frame(w);
                f.size.height += 8.0;
                contains(f, at)
            });
        peek_intent::Pointer {
            icon: on_icon,
            peek: on_card,
        }
    }

    /// Position sampling repairs missed AppKit/GPUI exit reports. The model
    /// owns the close deadline and keeps icon/Peek/their gap as one region.
    fn watch_pointer(&mut self, cx: &mut Context<Self>) {
        self.watch_generation += 1;
        let generation = self.watch_generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let go_on = this.update(cx, |shell, cx| {
                    if shell.watch_generation != generation || !shell.peek_shown {
                        return false;
                    }
                    shell.hover_changed(cx);
                    true
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Displays appearing or going move screens under the pointer. Ignore
    /// hover for a moment, then follow the pointer again.
    pub(super) fn settle_hover(&mut self, cx: &mut Context<Self>) {
        self.settle_until = Some(Instant::now() + Duration::from_millis(1200));
        self.after(Duration::from_millis(1250), cx, |shell, cx| {
            shell.hover_changed(cx)
        });
    }

    pub fn card_hover(&mut self, over: bool, cx: &mut Context<Self>) {
        self.over_card = over;
        self.hover_changed(cx);
    }

    pub(super) fn after(
        &self,
        delay: Duration,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Shell, &mut Context<Shell>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, f);
        })
        .detach();
    }

    pub(super) fn icon_rect(&self) -> Option<NSRect> {
        let icon = self.icon.frame()?;
        let shown = self
            .user_screens()
            .iter()
            .any(|(frame, _)| intersects(*frame, icon));
        if shown {
            self.icon_home.set(Some(icon));
        }
        shown.then_some(icon)
    }

    /// Where the icon stands on the user's screen while an app on an Agent
    /// Display is frontmost, and macOS draws it in that display's menu bar:
    /// where it last stood on theirs, or as far from the right edge of
    /// their main screen as it is from that display's.
    fn icon_away(&self) -> Option<NSRect> {
        let icon = self.icon.frame()?;
        let (_, there, _) = native::screens()
            .into_iter()
            .find(|(id, frame, _)| self.known.contains(id) && intersects(*frame, icon))?;
        if let Some(home) = self.icon_home.get() {
            return Some(home);
        }
        let (frame, _) = self.user_screens().first().copied()?;
        let right = there.origin.x + there.size.width - icon.origin.x;
        let top = there.origin.y + there.size.height - icon.origin.y;
        Some(rect(
            frame.origin.x + frame.size.width - right,
            frame.origin.y + frame.size.height - top,
            icon.size.width,
            icon.size.height,
        ))
    }

    /// Where the panels drop from: the icon, or the top center of the
    /// user's screen under the pointer.
    pub(super) fn anchor(&self) -> NSRect {
        if let Some(icon) = self.icon_rect().or_else(|| self.icon_away()) {
            return icon;
        }
        let screens = self.user_screens();
        let pointer = native::mouse_location();
        let (frame, visible) = screens
            .iter()
            .find(|(frame, _)| contains(*frame, pointer))
            .or(screens.first())
            .copied()
            .unwrap_or((rect(0.0, 0.0, 1440.0, 900.0), rect(0.0, 0.0, 1440.0, 875.0)));
        rect(
            frame.origin.x + frame.size.width / 2.0 - 12.0,
            visible.origin.y + visible.size.height - 24.0,
            24.0,
            24.0,
        )
    }

    /// The user's screen showing the anchor: frame and visible frame.
    pub(super) fn host_screen(&self) -> Option<(NSRect, NSRect)> {
        let anchor = self.anchor();
        let screens = self.user_screens();
        screens
            .iter()
            .find(|(frame, _)| intersects(*frame, anchor))
            .or(screens.first())
            .copied()
    }

    pub(super) fn show_peek(&mut self, cx: &mut Context<Self>) -> bool {
        if self.peek_intent.mode() == peek_intent::Mode::Closed {
            return false;
        }
        let Some((peek, window)) = self.peek.clone() else {
            return false;
        };
        if !self.peek_shown {
            // Ended displays whose windows are all gone close before Peek
            // would show them.
            self.core.update(cx, |core, cx| core.sweep_ended(cx));
            self.refresh_phones(cx);
        }
        let ids = peek::ordered(self.core.read(cx));
        let phone_infos: Vec<agent_screen_model::phone::PhoneInfo> = self
            .core
            .read(cx)
            .phones
            .shown()
            .into_iter()
            .map(|p| p.info.clone())
            .collect();
        let Some((screen, _)) = self.host_screen() else {
            return false;
        };
        let phone_sizes: Vec<(f64, f64)> = phone_infos.iter().map(|p| p.logical_size()).collect();
        let (w, h, tile) = Peek::size(
            ids.len() + self.creating,
            &phone_sizes,
            screen.size.width - 16.0,
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        // Centered under the anchor, inside the screen; a card wider than
        // the screen starts at its left edge.
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);

        let active = self.viewer_open.then_some(self.viewer_display).flatten();
        let active_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        let creating = self.creating;
        let _ = peek.update(cx, |peek, _, cx| {
            peek.shown = true;
            peek.active = active;
            peek.active_phone = active_phone;
            peek.tile = tile;
            peek.pending = creating;
            cx.notify();
        });
        for id in &ids {
            let size = self
                .core
                .read(cx)
                .displays
                .get(*id)
                .map_or(DEFAULT_SIZE, |d| (d.width, d.height));
            self.streams.update(cx, |s, cx| {
                s.want(*id, "peek", 12, thumbnail_pixels(size), cx)
            });
        }
        // A phone Peek no longer shows, as the swapped-out entry of an
        // iPhone seen two ways, stops its picture.
        let keep: Vec<PhoneId> = phone_infos.iter().map(|i| i.id.clone()).collect();
        self.phone_streams
            .update(cx, |s, _| s.keep_subscriber("peek", &keep));
        for info in phone_infos {
            self.phone_streams
                .update(cx, |s, cx| s.want(info, "peek", 1200, cx));
        }
        self.peek_generation += 1;
        if self.peek_shown {
            let now = native::frame(&window);
            if now.size.width != frame.size.width && now.size.height == frame.size.height {
                self.slide_peek(now, frame, cx);
            } else {
                // A new height jumps: the card fills the window again.
                if now.size.width != frame.size.width {
                    self.peek_slides += 1;
                    self.slide_card = None;
                    let _ = peek.update(cx, |peek, _, _| peek.slide = None);
                }
                native::set_frame_later(&window, frame);
            }
        } else {
            self.watch_pointer(cx);
            // It slides 10 pt down out of the menu bar and fades in.
            let guard = self.peek_native_generation.clone();
            guard.set(guard.get().wrapping_add(1));
            let generation = guard.get();
            native::later(move || {
                if guard.get() != generation || TIDIED.with(Cell::get) {
                    return;
                }
                native::set_alpha(&window, 0.0);
                native::set_frame(&window, offset(frame, 10.0));
                native::order_front(&window);
                native::animate(&window, frame, 1.0, 0.24);
            });
        }
        self.peek_shown = true;
        self.device_card_wanted = false;
        self.refresh_counts(cx);
        self.sync_card(cx);
        true
    }

    /// A tile grows in or shrinks out, and the card follows it from `from`
    /// to `to`: the window spans both while the card slides inside it,
    /// then takes `to`, where the card then stands.
    fn slide_peek(&mut self, from: NSRect, to: NSRect, cx: &mut Context<Self>) {
        let Some((peek, window)) = self.peek.clone() else {
            return;
        };
        // A slide still going: it starts where the card stands now.
        let from = self.slide_card.unwrap_or(from);
        let left = from.origin.x.min(to.origin.x);
        let right = (from.origin.x + from.size.width).max(to.origin.x + to.size.width);
        let span = rect(left, to.origin.y, right - left, to.size.height);
        self.peek_slides += 1;
        let generation = self.peek_slides;
        self.slide_card = Some(to);
        let slide = peek::Slide {
            from: ((from.origin.x - left) as f32, from.size.width as f32),
            to: ((to.origin.x - left) as f32, to.size.width as f32),
            started: std::time::Instant::now(),
        };
        let _ = peek.update(cx, |peek, _, cx| {
            peek.slide = Some(slide);
            cx.notify();
        });
        native::set_frame_later(&window, span);
        self.after(
            peek::RESIZE + Duration::from_millis(30),
            cx,
            move |shell, _| {
                if shell.peek_slides != generation || !shell.peek_shown {
                    return;
                }
                shell.slide_card = None;
                // Peek draws the card where the slide left it until the
                // window has this frame, then fills the window.
                if let Some((_, window)) = shell.peek.clone() {
                    native::set_frame_later(&window, to);
                }
            },
        );
    }

    pub fn hide_peek(&mut self, cx: &mut Context<Self>) {
        self.peek_intent.dismiss();
        self.peek_timer = None;
        self.peek_native_generation
            .set(self.peek_native_generation.get().wrapping_add(1));
        // A slide going stops where it is; the next show sizes afresh.
        self.peek_slides += 1;
        self.slide_card = None;
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |peek, _, _| {
                peek.keys = false;
                peek.focused = None;
                peek.slide = None;
                peek.remind = None;
            });
        }
        // Gone from under the pointer, which GPUI won't report.
        self.over_card = false;
        if !self.peek_shown {
            return;
        }
        self.peek_shown = false;
        self.sync_card(cx);
        self.peek_generation += 1;
        let generation = self.peek_generation;
        let Some((_, window)) = self.peek.clone() else {
            return;
        };
        // Leaving: a slow start, unlike the arrival's soft landing.
        native::animate_frame(
            &window,
            offset(native::frame(&window), 6.0),
            0.14,
            native::Curve::EaseIn,
        );
        native::animate_alpha(&window, 0.0, 0.14, native::Curve::EaseIn);
        self.after(Duration::from_millis(160), cx, move |shell, cx| {
            if shell.peek_generation != generation {
                return;
            }
            native::order_out(&window);
            let ids: Vec<DisplayId> = shell.known.iter().copied().collect();
            for id in ids {
                shell
                    .streams
                    .update(cx, |s, cx| s.want(id, "peek", 0, (0, 0), cx));
            }
            shell.stop_phone_subscriber("peek", cx);
            if let Some((peek, _)) = &shell.peek {
                let _ = peek.update(cx, |peek, _, _| peek.shown = false);
            }
        });
    }

    /// A tile was clicked.
    pub fn select(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let from = self.tile_rect(id, cx);
        self.hide_peek(cx);
        self.open_viewer_from(id, from, By::User, cx);
    }

    /// The thumbnail of a display in Peek, in Cocoa coordinates.
    fn tile_rect(&self, id: DisplayId, cx: &App) -> Option<NSRect> {
        let (_, window) = self.peek.as_ref().filter(|_| self.peek_shown)?;
        let index = peek::ordered(self.core.read(cx))
            .iter()
            .position(|&d| d == id)?;
        let card = native::frame(window);
        let tile = self.peek.as_ref()?.0.read(cx).ok()?.tile;
        let thumb = peek::thumb_height(tile) as f64;
        let step = (tile + peek::SPACING) as f64;
        let top = card.origin.y + card.size.height - peek::PADDING as f64;
        Some(rect(
            card.origin.x + peek::PADDING as f64 + index as f64 * step,
            top - thumb,
            tile as f64,
            thumb,
        ))
    }

    pub fn create_display(&mut self, cx: &mut Context<Self>) {
        // A tile says so at once, whatever macOS takes.
        self.creating += 1;
        if self.peek_shown {
            self.show_peek(cx);
        }
        // A spare of the size, or a new display: macOS takes about half a
        // second for that, off the main thread, so Peek keeps drawing.
        let spare_ids = self.core.read(cx).spare_ids();
        let scope = self.core.read(cx).park_scope();
        let grown = peek::RESIZE + Duration::from_millis(40);
        cx.spawn(async move |shell, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { crate::core::Core::probe_spares(&spare_ids, &scope) })
                .await;
            let Ok(choice) = shell.update(cx, |shell, cx| {
                let spare = shell
                    .core
                    .update(cx, |core, _| core.take_spare_with(DEFAULT_SIZE, &snap));
                match spare {
                    Some((handle, name, resize)) => {
                        let others = shell.core.read(cx).virtual_ids();
                        (Ok((handle, resize, others)), name)
                    }
                    None => {
                        let size = (DEFAULT_SIZE.0 as u32, DEFAULT_SIZE.1 as u32);
                        let (serial, name) = shell.core.update(cx, |core, _| core.next_name(size));
                        let others = shell.core.read(cx).virtual_ids();
                        (Err((serial, others)), name)
                    }
                }
            }) else {
                return;
            };
            let (plan, name) = choice;
            let executor = cx.background_executor().clone();
            let made = cx
                .background_executor()
                .spawn({
                    let name = name.clone();
                    async move {
                        match plan {
                            Ok((handle, resize, others)) => {
                                if resize {
                                    executor.timer(grown).await;
                                }
                                let (w, h) = (DEFAULT_SIZE.0 as u32, DEFAULT_SIZE.1 as u32);
                                let made =
                                    crate::mac::display::reuse_parked(handle, w, h, resize, others)
                                        .await;
                                (made, false)
                            }
                            Err((serial, others)) => {
                                // A new display stops every window on the Mac
                                // from drawing for a moment: start it once the
                                // waiting tile has grown in.
                                executor.timer(grown).await;
                                match crate::mac::display::create_parked(
                                    name,
                                    DEFAULT_SIZE.0 as u32,
                                    DEFAULT_SIZE.1 as u32,
                                    serial,
                                    others,
                                )
                                .await
                                {
                                    Ok(made) => (Some(made), false),
                                    // Paused: the user hears why below.
                                    Err(refused) => (None, refused.is_some()),
                                }
                            }
                        }
                    }
                })
                .await;
            let (made, refused) = made;
            let _ = shell.update(cx, |shell, cx| {
                shell.creating = shell.creating.saturating_sub(1);
                let Some(handle) = made else {
                    if refused {
                        shell.explain_paused(cx);
                    } else {
                        beep();
                    }
                    if shell.peek_shown {
                        shell.show_peek(cx);
                    }
                    return;
                };
                let Some(id) = shell.core.update(cx, |core, cx| {
                    core.adopt(handle, name, DEFAULT_SIZE, None, cx)
                }) else {
                    beep();
                    if shell.peek_shown {
                        shell.show_peek(cx);
                    }
                    return;
                };
                // Its tile takes the waiting one's place.
                if let Some((peek, _)) = &shell.peek {
                    let creating = shell.creating;
                    let _ = peek.update(cx, |peek, _, _| {
                        peek.arrived.insert(id);
                        peek.pending = creating;
                    });
                }
                // Peek stays up and grows a tile; the Viewer opens on the
                // new display, or switches to it when already open.
                shell.after(Duration::from_millis(500), cx, move |shell, cx| {
                    shell.open_viewer(id, By::App, cx)
                });
            });
        })
        .detach();
    }

    /// Say why "+" made no display: one landed on the user's screen, with
    /// Allow New Displays, or parking failed twice. After the current event,
    /// since the alert runs its own loop.
    fn explain_paused(&mut self, cx: &mut Context<Self>) {
        cx.defer(|_| {
            if crate::mac::display::paused_by_mirror() {
                let allow = native::confirm(
                    t("New displays are paused", "已暂停新建显示器"),
                    t(
                        "macOS put the last new display on top of your screen and changed your screen's resolution. Agent Screen couldn't keep that mirror off, so it released the display. A display made now would likely do the same. New displays are allowed again within 30 minutes. If you allow them now, your screen may briefly change resolution again.",
                        "macOS 把上一块新显示器叠在了你的屏幕上，并改变了屏幕分辨率。Agent Screen 未能关闭该镜像，已释放这块显示器。现在新建很可能再次如此。30 分钟内将自动恢复新建。如果现在允许，屏幕分辨率可能再次短暂变化。",
                    ),
                    t("Allow New Displays", "允许新建显示器"),
                );
                if allow {
                    crate::mac::display::allow_new_displays();
                }
            } else {
                native::alert(
                    t("New displays are paused", "已暂停新建显示器"),
                    t(
                        "macOS failed twice in a row to place a new display out of your pointer's way. New displays are paused for up to 10 minutes, or until a display ends.",
                        "macOS 连续两次未能把新显示器放到不挡鼠标的位置。新建显示器已暂停，最长 10 分钟，结束一块显示器后会提前恢复。",
                    ),
                );
            }
        });
    }
}
