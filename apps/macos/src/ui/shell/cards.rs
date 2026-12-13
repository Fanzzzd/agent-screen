use super::input_queue::{MIN_QUEUE_HEIGHT, queue_max_height};
use super::{By, Shell, offset, rect, thumbnail_pixels};
use crate::mac::native;
use crate::model::DisplayId;
use crate::ui::cards::help::{self, HelpCard};
use crate::ui::cards::resumed;
use crate::ui::device_card;
use agent_screen_model::card;
use agent_screen_model::phone::PhoneCard;
use agent_screen_model::request::Kind;
use agent_screen_model::takeover_end::Notice;
use gpui::{Context, WindowHandle};
use std::time::Duration;

impl Shell {
    /// Show the Help Card, or the Bug Report Card when no Help Card shows.
    pub(super) fn sync_card(&mut self, cx: &mut Context<Self>) {
        self.sync_help_card(cx);
        self.sync_resumed_card(cx);
        self.sync_report_card(cx);
        self.sync_crash_card(cx);
        self.sync_update_card(cx);
        self.sync_device_card(cx);
    }

    /// The agent ended the Takeover of display `id` itself after a Done
    /// Signal (ADR 0027): its notice joins the queue, and the Resumed card
    /// shows each in turn, with its reason, for `RESUMED_NOTICE`.
    pub(crate) fn agent_resumed(&mut self, id: DisplayId, reason: String, cx: &mut Context<Self>) {
        let agent = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| d.agent_name().to_string())
            .unwrap_or_else(|| "Agent".into());
        self.notices.push(Notice {
            display: id,
            agent,
            reason,
        });
        self.sync_card(cx);
    }

    /// OK on display `id`'s notice: it goes, and the next one shows.
    pub(crate) fn dismiss_resumed(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.notices.dismiss(id);
        self.sync_card(cx);
    }

    /// Take Over on display `id`'s notice: the display opens and is the
    /// user's again, as the Help Card's Take Over does.
    pub(crate) fn resumed_take_over(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if self.notices.dismiss(id).is_none() {
            return;
        }
        log::info!("display {id}: the user took the display over again from the Resumed card");
        self.open_for_help(id, cx);
        self.sync_card(cx);
    }

    /// Show the front notice while no Help Card or Peek shows, or hide it
    /// until they go; it gets its whole time when it shows. A Takeover of
    /// a notice's display, or the display ending, ends that notice.
    fn sync_resumed_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.resumed_card.clone() else {
            return;
        };
        let core = self.core.read(cx);
        self.notices.retain(|id| {
            core.displays
                .get(id)
                .is_some_and(|d| d.is_live() && !d.takeover)
        });
        let want = !self.notices.is_empty() && self.card_shown.is_none() && !self.peek.shown();
        let now = std::time::Instant::now();
        if !want {
            self.notices.hide();
        } else if let Some(deadline) = self.notices.show(now) {
            // A notice starts its time: the card drops again with it.
            self.resumed_card_shown = false;
            self.after(deadline.saturating_duration_since(now), cx, |shell, cx| {
                // The timer may fire a hair early.
                let now = std::time::Instant::now() + Duration::from_millis(100);
                if shell.notices.expire(now) {
                    shell.sync_card(cx);
                }
            });
        }
        let shown = self
            .notices
            .front()
            .filter(|_| want)
            .map(|n| resumed::Shown {
                display: n.display,
                agent: n.agent.clone(),
                reason: n.reason.clone(),
            });
        let _ = card.update(cx, |card, _, cx| {
            if card.shown != shown {
                card.shown = shown;
                cx.notify();
            }
        });
        if want == self.resumed_card_shown {
            return;
        }
        self.resumed_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            log::debug!("resumed card: no screen to show it on");
            self.resumed_card_shown = false;
            return;
        };
        let (w, h) = (f64::from(help::WIDTH), f64::from(resumed::height()));
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// The Resumed card for `debugCard`.
    pub(crate) fn debug_resumed(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.resumed_card_shown,
            "display": self.notices.front().map(|n| n.display),
            "agent": self.notices.front().map(|n| n.agent.clone()),
            "reason": self.notices.front().map(|n| n.reason.clone()),
            "waiting": self.notices.len(),
        })
    }

    /// Open the Add Device card under the menu bar icon and scan for connected
    /// phones/simulators and EraMesh/Tailscale peers immediately.
    pub(crate) fn open_device_card(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.device_card_wanted = true;
        Self::refresh_mesh(cx);
        self.refresh_phones(cx);
        self.sync_card(cx);
    }

    /// Close the Add Device card.
    pub(crate) fn dismiss_device_card(&mut self, cx: &mut Context<Self>) {
        if !self.device_card_wanted && !self.device_card_shown {
            return;
        }
        self.device_card_wanted = false;
        if let Some((_, window)) = &self.device_card {
            native::card_keys_for(window, false);
        }
        self.sync_card(cx);
    }

    /// Recompute Add Device card frame height (for example after inline error
    /// or mesh peer list changes).
    pub(crate) fn sync_device_card_size(&mut self, cx: &mut Context<Self>) {
        if self.device_card_shown {
            self.sync_device_card(cx);
        }
    }

    pub(super) fn sync_device_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.device_card.clone() else {
            return;
        };
        let want = self.device_card_wanted
            && self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.crash_card_shown
            && !self.update_card_shown
            && !self.peek.shown();
        if !want {
            if self.device_card_shown {
                self.device_card_shown = false;
                native::hide_giving_back(&window);
            } else {
                native::card_keys_for(&window, false);
            }
            return;
        }
        let Some((screen, visible)) = self.host_screen() else {
            if self.device_card_shown {
                self.device_card_shown = false;
                native::hide_giving_back(&window);
            } else {
                native::card_keys_for(&window, false);
            }
            return;
        };
        let (removed, active, has_offline) = {
            let core = self.core.read(cx);
            (
                core.phones.dismissed_shown().len(),
                core.phones.shown().len(),
                core.phones.dismissed_offline_count() > 0,
            )
        };
        let remote_suggestions = device_card::mesh_suggestion_count();
        let has_remote_error = card
            .read(cx)
            .is_ok_and(device_card::DeviceCard::has_remote_error);
        let raw_h = device_card::height(
            removed,
            active,
            remote_suggestions,
            has_offline,
            has_remote_error,
        );
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a screen's height in points fits f32"
        )]
        let max_h = (visible.size.height - 16.0).max(f64::from(device_card::MIN_HEIGHT)) as f32;
        let (w, h) = (
            f64::from(device_card::WIDTH),
            f64::from(device_card::clamped_height(raw_h, max_h)),
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let y = (top - h).max(visible.origin.y + 8.0);
        let frame = rect(x.round(), y.round(), w, h);
        if self.device_card_shown {
            let cur = native::frame(&window);
            if (cur.origin.x - frame.origin.x).abs() > 0.5
                || (cur.origin.y - frame.origin.y).abs() > 0.5
                || (cur.size.height - frame.size.height).abs() > 0.5
            {
                native::set_frame_later(&window, frame);
            }
            return;
        }
        self.device_card_shown = true;
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// Show the Help Card for the first open Help Request the user hasn't
    /// put off, or hide it. It steps aside for Peek, and for the Viewer
    /// showing that display.
    fn sync_help_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.card.clone() else {
            return;
        };
        let core = self.core.clone();
        let core = core.read(cx);
        let viewing = self.viewer_open.then_some(self.viewer_display).flatten();
        let selected = card::select(
            &core.displays,
            viewing,
            core.input_queue.card_display(&core.displays),
            self.peek.shown(),
        );
        // The selected kind alone decides what the card renders.
        let input = matches!(selected, Some(card::Card::Input(_)));
        let want = selected.and_then(|selected| {
            let id = selected.display();
            let request = matches!(selected, card::Card::Request(_));
            core.displays.get(id).map(|d| {
                let answers = d.requests.help_answers();
                (id, request, answers, (d.width, d.height))
            })
        });
        // A phone's access, Control or Help Request, when no display asks.
        let viewing_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        let want_phone = if want.is_none() && !self.peek.shown() {
            core.phones.card(viewing_phone.as_deref())
        } else {
            None
        };
        let phone_help = match &want_phone {
            Some(PhoneCard::Help(id)) => core.phones.get(id).map(|p| p.info.clone()),
            _ => None,
        };
        if want.map(|w| (w.0, w.1, w.2)) == self.card_shown
            && self.card_input == input
            && want_phone == self.card_phone
        {
            self.open_reply_draft(cx);
            return;
        }
        if let Some((old, _, _)) = self.card_shown.take() {
            self.streams
                .update(cx, |s, cx| s.want(old, "card", 0, (0, 0), cx));
        }
        if matches!(self.card_phone, Some(PhoneCard::Help(_))) {
            self.stop_phone_subscriber("card", cx);
        }
        self.card_phone = None;
        // The card hides or shows something else: a reply being typed goes,
        // and the keyboard goes back to the user's app, before the window
        // leaves the screen.
        let _ = card.update(cx, HelpCard::close_reply);
        if want.is_none() {
            let Some(phone) = want_phone else {
                let _ = card.update(cx, |card, _, cx| {
                    card.phone = None;
                    cx.notify();
                });
                native::order_out(&window);
                return;
            };
            let Some((screen, _)) = self.host_screen() else {
                return;
            };
            let shown_phone = phone.clone();
            let _ = card.update(cx, |card, _, cx| {
                card.display = None;
                card.input_queue = false;
                card.phone = Some(shown_phone);
                cx.notify();
            });
            // A Help Request shows the phone's picture, as a display's.
            let h = match phone_help {
                Some(info) => {
                    let size = info.logical_size();
                    self.phone_streams
                        .update(cx, |s, cx| s.want(info, "card", 250, cx));
                    help::height(size, false)
                }
                None => help::REQUEST_HEIGHT,
            };
            let (w, h) = (f64::from(help::WIDTH), f64::from(h));
            let anchor = self.anchor();
            let (mid, top) = (
                anchor.origin.x + anchor.size.width / 2.0,
                anchor.origin.y - 6.0,
            );
            let x = (mid - w / 2.0)
                .min(screen.origin.x + screen.size.width - w - 8.0)
                .max(screen.origin.x + 8.0);
            let frame = rect(x.round(), (top - h).round(), w, h);
            native::later(move || {
                native::set_alpha(&window, 0.0);
                native::set_frame(&window, offset(frame, 10.0));
                native::order_front(&window);
                native::animate(&window, frame, 1.0, 0.24);
            });
            self.card_phone = Some(phone);
            self.card_input = false;
            self.card_frame = Some(frame);
            return;
        }
        let Some((id, request, answers, size)) = want else {
            native::order_out(&window);
            return;
        };
        let Some((screen, visible)) = self.host_screen() else {
            return;
        };
        let max_height = queue_max_height(visible);
        let _ = card.update(cx, |card, _, cx| {
            card.display = Some(id);
            card.phone = None;
            card.input_queue = input;
            cx.notify();
        });
        self.streams.update(cx, |s, cx| {
            s.want(id, "card", 4, thumbnail_pixels(size), cx)
        });
        // The queue card's height is its content's, as last painted; a
        // change after the next paint refits it (`fit_card`).
        let (w, h) = if input {
            (
                f64::from(help::WIDTH),
                f64::from(help::queue_height().clamp(MIN_QUEUE_HEIGHT, max_height)),
            )
        } else {
            (
                f64::from(help::WIDTH),
                f64::from(if request {
                    help::REQUEST_HEIGHT
                } else {
                    help::height(size, answers)
                }),
            )
        };
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
        self.card_shown = Some((id, request, answers));
        self.card_input = input;
        self.card_frame = Some(frame);
        self.open_reply_draft(cx);
    }

    /// The card shows the Help Request a too long reply from a
    /// notification was for: open its field with the draft, leaving the
    /// keyboard with the user's app until they click the field. A request
    /// the agent replaced since drops the draft.
    fn open_reply_draft(&mut self, cx: &mut Context<Self>) {
        let Some((id, request, _)) = &self.reply_draft else {
            return;
        };
        let (id, request) = (*id, *request);
        let open = self
            .core
            .read(cx)
            .displays
            .get(id)
            .and_then(|d| d.open_request(Kind::Help))
            .map(|r| r.id);
        if open != Some(request) {
            self.reply_draft = None;
            return;
        }
        if self.card_input || self.card_shown.map(|s| (s.0, s.1)) != Some((id, false)) {
            return;
        }
        let Some((card, _)) = self.card.clone() else {
            return;
        };
        let draft = self.reply_draft.take().map(|d| d.2);
        let _ = card.update(cx, |card, window, cx| {
            card.open_reply(id, draft, false, window, cx)
        });
    }

    /// The queue card painted at a new height: its window follows, its top
    /// staying under the menu bar icon.
    pub(crate) fn fit_card(&mut self, _cx: &mut Context<Self>) {
        let (Some((_, window)), Some(placed)) = (&self.card, self.card_frame) else {
            return;
        };
        if !self.card_input || self.card_shown.is_none() {
            return;
        }
        let max = self
            .host_screen()
            .map_or(640.0, |(_, visible)| queue_max_height(visible));
        let h = f64::from(help::queue_height().clamp(MIN_QUEUE_HEIGHT, max));
        if (h - placed.size.height).abs() < 0.5 {
            return;
        }
        let top = placed.origin.y + placed.size.height;
        let frame = rect(placed.origin.x, top - h, placed.size.width, h);
        self.card_frame = Some(frame);
        let window = window.clone();
        native::later(move || {
            native::animate_frame(&window, frame, 0.18, native::Curve::Settle);
        });
    }

    /// The Help Card's window, for a test hook that types into it.
    pub(crate) fn card_window(&self) -> Option<WindowHandle<HelpCard>> {
        self.card.as_ref().map(|(card, _)| *card)
    }

    /// A click on the Help Card's picture opens the display, as a
    /// notification does. Ignored for displays that have no Viewer (e.g.
    /// physical User Displays).
    pub(crate) fn card_open(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if !self
            .core
            .read(cx)
            .displays
            .get(id)
            .is_some_and(|d| d.kind.capabilities().shows_in_peek)
        {
            return;
        }
        self.hide_peek(cx);
        self.open_viewer(id, By::User, cx);
    }

    /// Later: put this Help Request off. The orange icon and Peek still
    /// show it; a new request from the display brings the card back.
    pub(crate) fn card_later(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, _| core.displays.put_off_help(id));
        self.sync_card(cx);
    }

    #[cfg(debug_assertions)]
    /// Hide the Help Card and forget what it showed, so the next sync
    /// draws it anew for a request still open, in the new language.
    pub(super) fn reset_help_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.card.clone() else {
            return;
        };
        if let Some((old, _, _)) = self.card_shown.take() {
            self.streams
                .update(cx, |s, cx| s.want(old, "card", 0, (0, 0), cx));
        }
        if matches!(self.card_phone, Some(PhoneCard::Help(_))) {
            self.stop_phone_subscriber("card", cx);
        }
        self.card_phone = None;
        self.card_input = false;
        let _ = card.update(cx, HelpCard::close_reply);
        native::order_out(&window);
    }
}
