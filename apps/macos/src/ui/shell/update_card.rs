//! The Update card and the watch that installs an update by itself.

use super::Shell;
use crate::i18n::t;
use crate::mac::{native, update};
use crate::ui::cards::update::Shown;
use gpui::Context;
use std::time::Duration;

impl Shell {
    /// Sparkle downloaded an update: the Update card tells the user, once
    /// per version or always when they `followed` it, and the watch installs
    /// it once no display is in use.
    pub(super) fn update_ready(&mut self, followed: bool, cx: &mut Context<Self>) {
        if let Some(version) = update::pending() {
            if followed {
                self.update_notice.show(&version);
            }
            if followed || self.update_notice.ready(&version) {
                update::save_told(&version);
            }
        }
        self.sync_card(cx);
        self.watch_updates(cx);
        self.push_setup(cx);
    }

    /// The update the user follows moved on, or none waits any more.
    pub(super) fn update_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_card(cx);
        self.push_setup(cx);
    }

    /// Check for Updates…: the Update card shows it from here on.
    pub(crate) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        update::check();
        self.sync_card(cx);
    }

    /// Hide, Later, OK or Close on the Update card.
    pub(crate) fn update_close(&mut self, cx: &mut Context<Self>) {
        if update::follow::shown().is_some() {
            update::follow::close();
        } else {
            self.update_notice.dismiss();
        }
        self.sync_card(cx);
    }

    /// Restart to Update in the menu: installs at once, or, while agents use
    /// displays, the Update card says what restarting ends and asks again.
    pub(super) fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(version) = update::pending() else {
            return;
        };
        let agents = agent_screen_model::update::agents_lose(&self.display_uses(cx));
        if self.update_notice.restart_from_menu(&version, agents.len()) {
            update::restart(agents);
        } else {
            // Later on the warning leaves the install to the watch.
            self.watch_updates(cx);
        }
        self.sync_card(cx);
    }

    /// Restart to Update, or Restart Anyway, on the Update card.
    pub(crate) fn update_restart(&mut self, cx: &mut Context<Self>) {
        let agents = agent_screen_model::update::agents_lose(&self.display_uses(cx));
        if self.update_notice.restart(agents.len()) {
            tracing::info!("update: the user chose Restart to Update on the card");
            update::restart(agents);
        }
        self.sync_card(cx);
    }

    /// Show the Update card while the user follows an update, or one waits
    /// that they haven't put off, and no other card or Peek shows; or hide
    /// it.
    pub(super) fn sync_update_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.update_card.clone() else {
            return;
        };
        let pending = update::pending();
        if pending.is_none() {
            if self.update_notice.showing().is_some() {
                update::follow::ready_card_lost_its_update();
            }
            self.update_notice.dismiss();
        }
        // The icon's tooltip names the update until it installs.
        self.icon.set_update(pending);
        let agents = agent_screen_model::update::agents_lose(&self.display_uses(cx)).len();
        if agents == 0 {
            self.update_notice.agents_left();
        }
        let free = self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.crash_card_shown
            && !self.peek.shown();
        let ready = || {
            let version = self.update_notice.showing()?.to_string();
            let warn = self.update_notice.warned().then_some(agents);
            Some(Shown::Ready { version, warn })
        };
        let shown = update::follow::shown()
            .map(Shown::Followed)
            .or_else(ready)
            .filter(|_| free);
        let want = shown.is_some();
        card.update(cx, |card, _, cx| {
            if card.shown != shown {
                card.shown = shown;
                cx.notify();
            }
        })
        .ok();
        if want == self.update_card_shown {
            return;
        }
        self.update_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            tracing::debug!("update card: no screen to show it on");
            self.update_card_shown = false;
            return;
        };
        self.drop_card(
            window,
            screen,
            f64::from(crate::ui::cards::help::WIDTH),
            f64::from(crate::ui::cards::update::height()),
        );
    }

    /// The Update card and its update for `debugCard` and
    /// `debugUpdateState`.
    pub(crate) fn debug_update(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.update_card_shown,
            "showing": self.update_notice.showing(),
            "told": self.update_notice.told(),
            "warned": self.update_notice.warned(),
            "stage": update::follow::stage().map(|stage| stage.as_str()),
            "percent": update::follow::stage().and_then(|stage| stage.percent()),
            "buttons": self.update_card_buttons(),
        })
    }

    /// The buttons the Update card painted, by id.
    fn update_card_buttons(&self) -> Vec<&'static str> {
        crate::ui::kit::painted_buttons()
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| self.update_card_shown && id.starts_with("update-"))
            .collect()
    }

    /// `debugShow`'s `update-…` surfaces: a made-up stage of an update the
    /// user follows, or a button of the card as a click presses it. False
    /// for another surface.
    pub(super) fn debug_update_surface(&mut self, surface: &str, cx: &mut Context<Self>) -> bool {
        use agent_screen_model::update::Stage;
        let version = "0.2.0".to_string();
        match surface {
            "update-checking" => update::follow::preview(Stage::Checking),
            "update-current" => update::follow::preview(Stage::UpToDate),
            "update-available" => update::follow::preview(Stage::Available { version }),
            "update-downloading" => update::follow::preview(Stage::Downloading {
                version,
                received: 14_700_000,
                total: Some(36_600_000),
            }),
            "update-preparing" => update::follow::preview(Stage::Preparing { version }),
            "update-restarting" => update::follow::preview(Stage::Restarting { version }),
            "update-failed" => update::follow::preview(Stage::Failed {
                why: t(
                    "An error occurred while downloading the update. Please try again later.",
                    "下载更新时出错，请稍后重试。",
                )
                .into(),
            }),
            // The card's own buttons, and Check for Updates… in the menu.
            "update-menu-check" => self.check_for_updates(cx),
            "update-card-accept" => update::follow::accept(),
            "update-card-cancel" => update::follow::cancel(),
            "update-card-later" => self.update_close(cx),
            _ => return false,
        }
        self.sync_card(cx);
        true
    }

    /// A preview of the Update card for `debugShow`: a made-up update of
    /// `version` that never restarts the app.
    pub(crate) fn preview_update(&mut self, version: &str, cx: &mut Context<Self>) {
        update::debug_ready(version.to_string());
        if update::pending().as_deref() == Some(version) {
            self.update_notice.show(version);
        }
        self.sync_card(cx);
    }

    /// A downloaded update installs once no display has been in use for
    /// two checks in a row: the restart ends nothing anyone uses, and
    /// agents' MCP servers reconnect. A Review Display holds it, so no
    /// window closes or lands on the user's screen unasked. Meanwhile a
    /// newer version replaces the one that waits.
    fn watch_updates(&mut self, cx: &mut Context<Self>) {
        if self.watching_updates {
            return;
        }
        self.watching_updates = true;
        let every = Duration::from_secs(
            std::env::var("AGENTSCREEN_UPDATE_IDLE_SECS")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|_| {
                    cfg!(debug_assertions) || std::env::var_os("AGENTSCREEN_DEBUG").is_some()
                })
                .unwrap_or(30),
        );
        cx.spawn(async move |this, cx| {
            let mut gate = agent_screen_model::update::Gate::default();
            loop {
                cx.background_executor().timer(every).await;
                // A display being made counts: it is someone's in a moment.
                let Ok(in_use) = this.update(cx, |shell, cx| {
                    agent_screen_model::update::in_use(&shell.display_uses(cx)) + shell.creating
                }) else {
                    return;
                };
                let idle = gate.check(in_use);
                if update::pending().is_some() {
                    update::poll(idle);
                }
                if update::pending().is_none() {
                    this.update(cx, |shell, cx| {
                        shell.watching_updates = false;
                        shell.sync_card(cx);
                    })
                    .ok();
                    return;
                }
            }
        })
        .detach();
    }
}
