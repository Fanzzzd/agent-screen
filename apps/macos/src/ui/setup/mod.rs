//! The Settings window: a sidebar of seven panes (Overview, Permissions,
//! Autonomy, Agents, Agent Displays, App Notes, Updates), or on first launch a
//! three-step wizard in its place.
//!
//! It opens on its own when a permission is missing at launch, and from
//! Settings… in the menu bar icon's menu after. The shell keeps its state
//! current; each row turns green as the user grants, without a click here.
//! The rules behind what shows where are in `agent_screen_model::settings`.

mod agents;
mod app_notes;
mod autonomy;
mod displays;
mod overview;
mod permissions;
mod sidebar;
mod state;
mod updates;
mod widgets;
mod wizard;

pub(crate) use autonomy::mode_name;
pub(crate) use displays::{park_detail, park_segments};
pub(crate) use state::{
    AgentRow, Agents, LiveDisplay, MoveStep, Prompt, ResetStep, StatusTone, TEST_PROMPT,
    UpdateState, aerospace_unset, pill_of, preview_rows, row_error,
};

use super::shell::{Shell, tell};
use super::theme;
use crate::mac::aerospace::Ignoring;
use crate::mac::notify;
use crate::mac::permissions::{Permission, Status};
use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::location::Temporary;
pub(crate) use agent_screen_model::settings::Pill;
use agent_screen_model::settings::{self as rules, ClientOrder, Confirm, Facts, Pane, Wizard};
use agent_screen_model::update::Channel;
use agent_screen_model::wallpaper::Choice;
use gpui::{
    AnyElement, App, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder, px,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const WIDTH: f32 = 760.;
pub(crate) const HEIGHT: f32 = 660.;
const SIDEBAR: f32 = 200.;
/// How long a row a click in Needs You led to stays highlighted.
const FLASH: Duration = Duration::from_millis(1500);

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent window flags, each set by a different event"
)]
pub(crate) struct Setup {
    shell: WeakEntity<Shell>,
    this: WeakEntity<Self>,
    /// The window's keys: Tab moves between controls, Escape closes a
    /// confirmation, then the window.
    focus: FocusHandle,
    focused: bool,
    pub status: Status,
    /// The permission whose pane the user was sent to.
    pub waiting: Option<Permission>,
    /// Why that permission appears stuck (duplicate entries, already on, etc.).
    pub stuck_reason: Option<agent_screen_model::assist::StuckReason>,
    /// Screen Recording came on while running, and capture still fails:
    /// macOS applies it to a new process.
    pub restart: bool,
    /// The agents that loaded Agent Screen's tools since it started.
    pub agent: Option<String>,
    /// The client that last loaded the tools, maybe before a restart, and
    /// the day it did.
    pub earlier: Option<(String, String)>,
    /// Each client's state and what runs.
    pub agents: Agents,
    /// Clients whose config has Agent Screen's server.
    pub registered: Vec<&'static str>,
    /// Whether macOS lets Agent Screen notify.
    pub notifications: notify::Auth,
    /// The ColorSync helper (ADR 0009), a setup running, its last error.
    pub colorsync: Option<crate::mac::colorsync::Helper>,
    pub colorsync_busy: bool,
    pub colorsync_error: Option<String>,
    /// The running AeroSpace and its config, None without AeroSpace.
    pub aerospace: Option<Ignoring>,
    /// `OmniWM`'s External Claims capability, when `OmniWM` runs or advertises it.
    pub omniwm: Option<crate::mac::omniwm::Status>,
    /// The user's workspaces AeroSpace pins to a monitor number an Agent
    /// Display took.
    pub pinned: Vec<String>,
    /// The picture the user chose for Agent Displays with Choose….
    pub wallpaper: Option<PathBuf>,
    /// The picture Agent Displays wear.
    pub wallpaper_choice: Choice,
    /// The side of the user's screens Agent Displays park on, and whether
    /// it follows Universal Control (ADR 0026).
    pub park: ParkSetting,
    /// The side Universal Control's stored links ask for.
    pub uc_recommended: Option<Side>,
    /// The feed updates come from: releases or nightly builds (ADR 0012).
    pub update_channel: Channel,
    /// What Sparkle has: whether it runs, and the update waiting.
    pub update: UpdateState,
    /// Whether agents may report Agent Screen bugs (ADR 0024).
    pub reports_on: bool,
    /// Returned windows wait on the Transit Display (ADR 0031).
    pub transit_on: bool,
    /// Every app's note (ADR 0037).
    pub app_notes: agent_screen_model::app_notes::AppNotes,
    /// The bundle runs from the disk image, Downloads or a translocated
    /// copy: a banner asks to move it first.
    pub temporary: Option<Temporary>,
    pub moving: MoveStep,
    pub reset: ResetStep,
    /// A currently-missing permission was previously observed granted on this
    /// instance, signalling a likely stale or revoked TCC entry.
    pub had_missing_before: bool,
    /// The Autonomy Mode, and whether the glow preview's caption shows
    /// (ADR 0025).
    pub autonomy: Mode,
    pub glow_caption: bool,
    /// Whether agents may attach to physical displays, and whether Agent
    /// Screen skips its own app/prompt/secure-input blocks (ADR 0032).
    pub user_displays: bool,
    pub unrestricted: bool,
    /// The one inline confirmation showing, if any.
    pub confirm: Option<Confirm>,
    /// The Agent Displays the shell knows, for Overview.
    pub displays: Vec<LiveDisplay>,
    /// The pane shown, and the wizard while it replaces the sidebar.
    pub pane: Pane,
    pub wizard: Option<Wizard>,
    /// `debugShow setup-pane-…`: panes even while permissions miss.
    pub panes_forced: bool,
    /// The client list's order while the window is open.
    order: ClientOrder,
    /// The row a click in Needs You led to, and since when.
    flash: Option<(String, Instant)>,
    /// That row, until the pane scrolls it into view.
    scroll_to: Option<String>,
    icon: Arc<gpui::Image>,
    /// The built-in wallpapers' thumbnails, by id.
    thumbs: Vec<(&'static str, Arc<gpui::Image>)>,
    /// The pane's scroll, for `debugShow setup-scroll-end`.
    pub scroll: gpui::ScrollHandle,
}

/// The app icon, flat, from AppIcon.icns. Asking macOS for the Icon
/// Composer icon's pixels crashes ImageIO on macOS 26.
const ICON: &[u8] = include_bytes!("../../../assets/app-icon.png");

/// Run `f` on the Settings window after this event.
fn local(
    this: &WeakEntity<Setup>,
    cx: &mut App,
    f: impl FnOnce(&mut Setup, &mut Context<Setup>) + 'static,
) {
    let this = this.clone();
    cx.defer(move |cx| {
        this.update(cx, f).ok();
    });
}

/// Blocks of a pane, in its scroll: a row id names the block it is in,
/// so a jump from Needs You can scroll it into view.
#[derive(Default)]
struct Blocks {
    items: Vec<AnyElement>,
    rows: Vec<(String, usize)>,
}

impl Blocks {
    fn add(&mut self, el: Option<AnyElement>) {
        if let Some(el) = el {
            self.items.push(el);
        }
    }

    fn add_with(&mut self, el: Option<AnyElement>, rows: impl IntoIterator<Item = String>) {
        if let Some(el) = el {
            let ix = self.items.len();
            self.rows.extend(rows.into_iter().map(|r| (r, ix)));
            self.items.push(el);
        }
    }
}

impl Setup {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        status: Status,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let icon = Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::PNG,
            ICON.to_vec(),
        ));
        let thumbs = crate::mac::app::BUILT_IN_PICTURES
            .iter()
            .map(|(id, _, thumb)| {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::PNG, thumb.to_vec());
                (*id, Arc::new(image))
            })
            .collect();
        // Fixes made in System Settings, Finder or a config file land while
        // the window is behind: read everything again when it comes back.
        let key = shell.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                tell(&key, cx, Shell::settings_became_key);
            }
        })
        .detach();
        Self {
            shell,
            this: cx.entity().downgrade(),
            focus: cx.focus_handle(),
            focused: false,
            status,
            waiting: None,
            stuck_reason: None,
            restart: false,
            agent: None,
            earlier: None,
            agents: Agents::default(),
            registered: Vec::new(),
            notifications: notify::Auth::Unknown,
            colorsync: None,
            colorsync_busy: false,
            colorsync_error: None,
            aerospace: None,
            omniwm: None,
            pinned: Vec::new(),
            wallpaper: None,
            wallpaper_choice: Choice::Default,
            park: ParkSetting {
                side: crate::mac::display::side(),
                ..ParkSetting::default()
            },
            uc_recommended: None,
            update_channel: crate::mac::update::channel(),
            update: UpdateState::default(),
            reports_on: true,
            transit_on: false,
            app_notes: crate::app_notes::all(),
            temporary: None,
            moving: MoveStep::Idle,
            reset: ResetStep::Idle,
            had_missing_before: false,
            autonomy: crate::autonomy::mode(),
            glow_caption: false,
            user_displays: crate::autonomy::user_displays(),
            unrestricted: crate::autonomy::unrestricted(),
            confirm: None,
            displays: Vec::new(),
            pane: Pane::Overview,
            wizard: None,
            panes_forced: false,
            order: ClientOrder::default(),
            flash: None,
            scroll_to: None,
            icon,
            thumbs,
            scroll: gpui::ScrollHandle::new(),
        }
    }

    /// Permissions are on and need no reopen.
    fn ready(&self) -> bool {
        self.status.complete() && !self.restart
    }

    /// True while the first-launch wizard is on Step 1 (Turn On Permissions).
    pub(crate) fn on_wizard_step_one(&self) -> bool {
        self.wizard.is_some_and(|w| w.current(self.ready()) == 1)
    }

    /// The permission to grant next, top to bottom.
    fn next(&self) -> Option<Permission> {
        self.status.missing().into_iter().next()
    }

    fn rows(&self) -> &[AgentRow] {
        self.agents.rows.as_deref().unwrap_or_default()
    }

    fn pairs(&self) -> Vec<(&str, Pill)> {
        self.rows().iter().map(|r| (r.id, r.pill)).collect()
    }

    fn connected(&self) -> usize {
        self.rows().iter().filter(|r| r.pill.connected()).count()
    }

    fn park_conflict(&self) -> bool {
        park_detail(self.park, self.uc_recommended).1
    }

    fn facts(&self) -> Facts {
        use crate::mac::colorsync::Helper;
        Facts {
            notifications_denied: self.notifications == notify::Auth::Denied,
            aerospace_unset: aerospace_unset(self.aerospace),
            aerospace_pinned: !self.pinned.is_empty(),
            park_conflict: self.park_conflict(),
            colorsync_outdated: self.colorsync == Some(Helper::Outdated),
            colorsync_failed: self.colorsync_error.is_some(),
            unrestricted: self.unrestricted,
        }
    }

    fn wizard_shown(&self) -> bool {
        self.wizard.is_some()
    }

    /// After the shell pushed new state: the wizard opens while permissions
    /// miss, learns of clients set up before, and the client list places
    /// clients it hasn't seen.
    pub(crate) fn settle(&mut self) {
        let ready = self.ready();
        let connected = self.connected();
        if !ready && self.wizard.is_none() && !self.panes_forced {
            let returning = rules::returning(
                connected + self.registered.len(),
                self.earlier.is_some() || self.agent.is_some(),
            );
            self.wizard = Some(Wizard::open(returning));
            self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        if let Some(wizard) = &mut self.wizard {
            wizard.learn(ready, connected + self.registered.len());
        }
        let pairs: Vec<(&str, Pill)> = self.rows().iter().map(|r| (r.id, r.pill)).collect();
        self.order.settle(&pairs);
    }

    /// Show `pane` with its scroll at the top.
    pub(crate) fn go(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.pane != pane {
            self.pane = pane;
            self.scroll.set_offset(gpui::point(px(0.), px(0.)));
            let view = cx.entity().downgrade();
            if self.confirm.is_some_and(|c| c.pane() != pane) {
                let view = view.clone();
                tell(&self.shell, cx, move |shell, cx| {
                    if view
                        .read_with(cx, |s, _| s.pane)
                        .is_ok_and(|cur| shell.confirm_for_other_pane(cur))
                    {
                        shell.close_confirm(cx);
                    }
                });
            }
            if pane != Pane::Permissions && self.reset != ResetStep::Idle {
                tell(&self.shell, cx, move |shell, cx| {
                    if view
                        .read_with(cx, |s, _| s.pane)
                        .is_ok_and(|cur| cur != Pane::Permissions)
                    {
                        shell.cancel_reset(cx);
                    }
                });
            }
        }
        cx.notify();
    }

    /// From outside the window (the menu, a script): show `pane`, ending
    /// the wizard if permissions allow.
    pub(crate) fn show_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.ready() {
            self.wizard = None;
        }
        self.go(pane, cx);
    }

    /// A click in Needs You: to the pane a fault belongs to, its row
    /// scrolled into view and highlighted for 1.5 s.
    pub(crate) fn jump(&mut self, pane: Pane, row: String, cx: &mut Context<Self>) {
        self.go(pane, cx);
        self.flash = Some((row.clone(), Instant::now()));
        self.scroll_to = Some(row);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            this.update(cx, |this, cx| {
                if this
                    .flash
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= FLASH)
                {
                    this.flash = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn flashing(&self, row: &str) -> bool {
        self.flash
            .as_ref()
            .is_some_and(|(r, at)| r == row && at.elapsed() < FLASH)
    }

    /// Skip, Done or Open Settings: the sidebar, at Overview.
    pub(crate) fn finish_wizard(&mut self, cx: &mut Context<Self>) {
        self.wizard = None;
        self.pane = Pane::Overview;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        if self.reset != ResetStep::Idle {
            tell(&self.shell, cx, Shell::cancel_reset);
        }
        cx.notify();
    }

    /// A step in the rail or the footer: there, scrolled to the top.
    pub(super) fn wizard_go(&mut self, n: u8, cx: &mut Context<Self>) {
        let (ready, connected) = (self.ready(), self.connected());
        if let Some(w) = &mut self.wizard {
            let before = w.current(ready);
            w.go(n, ready, connected);
            let after = w.current(ready);
            if after != before {
                self.scroll.set_offset(gpui::point(px(0.), px(0.)));
                if after != 1 && self.reset != ResetStep::Idle {
                    tell(&self.shell, cx, Shell::cancel_reset);
                }
            }
        }
        cx.notify();
    }

    /// `debugShow setup-wizard-n`: the wizard at step `n`.
    pub(crate) fn show_wizard(&mut self, step: u8, cx: &mut Context<Self>) {
        self.panes_forced = false;
        self.wizard = Some(Wizard {
            step,
            returning: false,
        });
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        if !self.focused {
            window.focus(&self.focus, cx);
            self.focused = true;
        }
        let wizard = self.wizard_shown();
        let mut blocks = Blocks::default();
        let footer = if wizard {
            Some(self.wizard_pane(&mut blocks, &theme))
        } else {
            match self.pane {
                Pane::Overview => self.overview(&mut blocks, &theme),
                Pane::Permissions => self.permissions(&mut blocks, &theme),
                Pane::Autonomy => self.autonomy_pane(&mut blocks, &theme),
                Pane::Agents => self.agents_pane(&mut blocks, &theme),
                Pane::Displays => self.displays_pane(&mut blocks, &theme),
                Pane::AppNotes => self.app_notes_pane(&mut blocks, &theme),
                Pane::Updates => self.updates(&mut blocks, &theme),
            }
            None
        };
        if let Some(row) = self.scroll_to.take()
            && let Some((_, ix)) = blocks.rows.iter().find(|(r, _)| *r == row)
        {
            self.scroll.scroll_to_item(*ix);
        }
        let banner = self
            .temporary
            .map(|why| self.location_banner(why, &theme).into_any_element());
        let has_banner = banner.is_some();
        let pane = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .text_color(theme.label)
            .when_some(banner, |d, banner| {
                d.child(
                    div()
                        .flex_none()
                        .pt(px(44.))
                        .px(px(28.))
                        .pb(px(4.))
                        .child(banner),
                )
            })
            .child(
                div()
                    .id("setup-scroll")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .px(px(28.))
                    .pt(px(if has_banner { 10. } else { 7. }))
                    .pb(px(24.))
                    .children(blocks.items),
            )
            .children(footer);
        let sidebar = if wizard {
            self.wizard_rail(&theme)
        } else {
            self.sidebar(&theme)
        };
        let shell = self.shell.clone();
        let this = self.this.clone();
        div()
            .track_focus(&self.focus)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                let key = e.keystroke.key.as_str();
                let m = e.keystroke.modifiers;
                if m.platform && !m.shift && !m.alt && !m.control {
                    if key == "w" {
                        tell(&shell, cx, Shell::close_setup);
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(pane) = key.parse::<usize>().ok().and_then(Pane::numbered) {
                        local(&this, cx, move |setup, cx| {
                            if !setup.wizard_shown() {
                                setup.go(pane, cx);
                            }
                        });
                        cx.stop_propagation();
                    }
                    return;
                }
                match key {
                    "tab" if m.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    "escape" => tell(&shell, cx, Shell::setup_escape),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .size_full()
            .flex()
            .bg(theme.card)
            .child(sidebar)
            .child(pane)
    }
}

/// The running version as Settings names it: a nightly's with its
/// commit, `0.1.50-nightly.20261204.1 (abc1234)`.
fn running_version() -> String {
    let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
    match build.git_revision.as_deref().and_then(|r| r.get(..7)) {
        Some(short) if agent_screen_model::update::is_nightly_version(&build.package_version) => {
            format!("{} ({short})", build.package_version)
        }
        _ => build.package_version,
    }
}

#[cfg(test)]
mod tests;
