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
mod updates;
mod widgets;
mod wizard;

pub use autonomy::mode_name;
pub use displays::{park_detail, park_segments};
pub(crate) use widgets::button;

use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::i18n::t;
use crate::mac::aerospace::Ignoring;
use crate::mac::notify;
use crate::mac::permissions::{Permission, Status};
use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::location::Temporary;
pub use agent_screen_model::settings::Pill;
use agent_screen_model::settings::{self as rules, ClientOrder, Confirm, Facts, Pane, Wizard};
use agent_screen_model::update::Channel;
use agent_screen_model::wallpaper::Choice;
use gpui::{
    AnyElement, App, Context, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, Role, StatefulInteractiveElement, Styled, WeakEntity,
    Window, div, prelude::FluentBuilder, px, svg,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const WIDTH: f32 = 760.;
pub const HEIGHT: f32 = 660.;
const SIDEBAR: f32 = 200.;
/// How long a row a click in Needs You led to stays highlighted.
const FLASH: Duration = Duration::from_millis(1500);

pub struct Setup {
    shell: WeakEntity<Shell>,
    this: WeakEntity<Setup>,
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

/// Reset Permissions: asked inline in the Permissions pane first.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ResetStep {
    #[default]
    Idle,
    Confirm,
    Failed(String),
}

/// The update Sparkle downloaded, and whether it runs at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateState {
    pub available: bool,
    pub pending: Option<String>,
    /// Agent Displays agents use, which a restart ends.
    pub agents_using: usize,
}

/// The agent clients as the shell last read them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agents {
    /// None until the first probe ends.
    pub rows: Option<Vec<AgentRow>>,
    /// The client a Connect or Disconnect runs for, or "all".
    pub busy: Option<&'static str>,
    /// The snippet Other MCP Clients last copied.
    pub copied: Option<agent_screen_mcp::install::Snippet>,
    pub prompt: Prompt,
    /// The test prompt was copied, for the wizard's step 3.
    pub prompt_copied: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub id: &'static str,
    pub name: &'static str,
    /// It loads servers only when it starts.
    pub restart: bool,
    pub pill: Pill,
    /// Its last Connect or Disconnect failed.
    pub error: Option<String>,
}

/// A client's pill from its config's state, and whether one of its
/// sessions loaded the tools from this copy.
pub fn pill_of(state: &agent_screen_mcp::install::State, live: bool) -> Pill {
    use agent_screen_mcp::install::State;
    match state {
        State::Connected if live => Pill::Live,
        State::Connected => Pill::Configured,
        State::StalePath(_) => Pill::Stale,
        State::NotConnected => Pill::NotConnected,
        State::InvalidConfig(_) => Pill::Invalid,
    }
}

/// The line under a client: why its last Connect failed, else why its
/// config can't be read.
pub fn row_error(
    state: &agent_screen_mcp::install::State,
    action: Option<String>,
) -> Option<String> {
    use agent_screen_mcp::install::State;
    action.or_else(|| match state {
        State::InvalidConfig(e) => Some(e.clone()),
        _ => None,
    })
}

/// AeroSpace leaves Agent Displays to it: not set up, whether its build
/// has the option or not (Set Up… explains either).
pub fn aerospace_unset(ignoring: Option<Ignoring>) -> bool {
    matches!(ignoring, Some(Ignoring::Available | Ignoring::Unsupported))
}

/// The test prompt, before or after an agent loads the tools.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Prompt {
    #[default]
    Hidden,
    Waiting {
        copied: bool,
    },
    /// The agent that loaded the tools.
    Done(String),
}

/// An Agent Display as Overview lists it: its label and its state in
/// Peek's words.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveDisplay {
    pub label: String,
    pub status: String,
    pub tone: Tone,
}

/// A state's color, picked by the window's theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Green,
    Orange,
    Accent,
    Secondary,
}

impl Tone {
    fn color(self, theme: &Theme) -> Hsla {
        match self {
            Tone::Green => theme.green,
            Tone::Orange => theme.orange,
            Tone::Accent => theme.accent,
            Tone::Secondary => theme.secondary,
        }
    }
}

/// What to ask an agent first.
#[allow(non_snake_case)]
pub fn TEST_PROMPT() -> &'static str {
    t(
        "Use Agent Screen to open Calculator and compute 12 × 34",
        "用 Agent Screen 打开计算器算 12 × 34",
    )
}

/// `debugShow setup-agents-…`: made-up rows, one of each state for
/// `setup-agents-mixed`, configured ones for the test prompt.
pub fn preview_rows(surface: &str) -> Vec<AgentRow> {
    let row = |id: &'static str, pill: Pill, error: Option<&str>| {
        let client = agent_screen_mcp::install::client(id).expect("a client in the registry");
        AgentRow {
            id,
            name: client.name,
            restart: client.restart,
            pill,
            error: error.map(str::to_string),
        }
    };
    if surface != "setup-agents-mixed" {
        return vec![
            row("claude-code", Pill::Configured, None),
            row("codex", Pill::Configured, None),
        ];
    }
    vec![
        row("claude-code", Pill::Live, None),
        row("codex", Pill::Configured, None),
        row("claude-desktop", Pill::Configured, None),
        row("cursor", Pill::Stale, None),
        row(
            "zed",
            Pill::Invalid,
            Some("settings.json was left as it is: expected a value at line 4"),
        ),
        row("gemini-cli", Pill::NotConnected, None),
        row("opencode", Pill::NotConnected, None),
    ]
}

/// Move to Applications, while the bundle runs from a temporary place.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum MoveStep {
    #[default]
    Idle,
    /// Applications has an Agent Screen: replace it?
    AskReplace,
    Copying,
    Failed(String),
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
        let _ = this.update(cx, f);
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
    pub fn new(
        shell: WeakEntity<Shell>,
        status: Status,
        window: &mut Window,
        cx: &mut Context<Setup>,
    ) -> Setup {
        let icon = Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            ICON.to_vec(),
        ));
        let thumbs = crate::mac::app::BUILT_IN_PICTURES
            .iter()
            .map(|(id, _, thumb)| {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, thumb.to_vec());
                (*id, Arc::new(image))
            })
            .collect();
        // Fixes made in System Settings, Finder or a config file land while
        // the window is behind: read everything again when it comes back.
        let key = shell.clone();
        cx.observe_window_activation(window, move |_, window, cx| {
            if window.is_window_active() {
                tell(&key, cx, |shell, cx| shell.settings_became_key(cx));
            }
        })
        .detach();
        Setup {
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
    pub fn on_wizard_step_one(&self) -> bool {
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
    pub fn settle(&mut self) {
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
    pub fn go(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.pane != pane {
            self.pane = pane;
            self.scroll.set_offset(gpui::point(px(0.), px(0.)));
            if self.confirm.is_some_and(|c| c.pane() != pane) {
                tell(&self.shell, cx, |shell, cx| shell.close_confirm(cx));
            }
            if pane != Pane::Permissions && self.reset != ResetStep::Idle {
                tell(&self.shell, cx, |shell, cx| shell.cancel_reset(cx));
            }
        }
        cx.notify();
    }

    /// From outside the window (the menu, a script): show `pane`, ending
    /// the wizard if permissions allow.
    pub fn show_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.ready() {
            self.wizard = None;
        }
        self.go(pane, cx);
    }

    /// A click in Needs You: to the pane a fault belongs to, its row
    /// scrolled into view and highlighted for 1.5 s.
    pub fn jump(&mut self, pane: Pane, row: String, cx: &mut Context<Self>) {
        self.go(pane, cx);
        self.flash = Some((row.clone(), Instant::now()));
        self.scroll_to = Some(row);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLASH).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .flash
                    .as_ref()
                    .is_some_and(|(_, at)| at.elapsed() >= FLASH)
                {
                    this.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn flashing(&self, row: &str) -> bool {
        self.flash
            .as_ref()
            .is_some_and(|(r, at)| r == row && at.elapsed() < FLASH)
    }

    /// Skip, Done or Open Settings: the sidebar, at Overview.
    pub fn finish_wizard(&mut self, cx: &mut Context<Self>) {
        self.wizard = None;
        self.pane = Pane::Overview;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        if self.reset != ResetStep::Idle {
            tell(&self.shell, cx, |shell, cx| shell.cancel_reset(cx));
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
                    tell(&self.shell, cx, |shell, cx| shell.cancel_reset(cx));
                }
            }
        }
        cx.notify();
    }

    /// `debugShow setup-wizard-n`: the wizard at step `n`.
    pub fn show_wizard(&mut self, step: u8, cx: &mut Context<Self>) {
        self.panes_forced = false;
        self.wizard = Some(Wizard {
            step,
            returning: false,
        });
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// The jump action for a row of Needs You.
    fn jump_to(&self, pane: Pane, row: String) -> impl Fn(&mut App) + 'static {
        let this = self.this.clone();
        move |cx| {
            let row = row.clone();
            local(&this, cx, move |setup, cx| setup.jump(pane, row, cx))
        }
    }

    fn go_to(&self, pane: Pane) -> impl Fn(&mut App) + 'static {
        let this = self.this.clone();
        move |cx| local(&this, cx, move |setup, cx| setup.go(pane, cx))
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
                        tell(&shell, cx, |shell, cx| shell.close_setup(cx));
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
                    "escape" => tell(&shell, cx, |shell, cx| shell.setup_escape(cx)),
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

impl Setup {
    /// The seven panes, each with its mark, and the version at the foot.
    fn sidebar(&self, theme: &Theme) -> AnyElement {
        let facts = self.facts();
        let pairs = self.pairs();
        let this = self.this.clone();
        let items = Pane::ALL.map(|pane| {
            let (icon, label) = match pane {
                Pane::Overview => ("icons/overview.svg", t("Overview", "概览")),
                Pane::Permissions => ("icons/lock.svg", t("Permissions", "权限")),
                Pane::Autonomy => ("icons/autonomy.svg", t("Autonomy", "自主模式")),
                Pane::Agents => ("icons/clients.svg", "Agent"),
                Pane::Displays => ("icons/display.svg", t("Agent Displays", "Agent 显示器")),
                Pane::AppNotes => ("icons/note.svg", t("App Notes", "应用笔记")),
                Pane::Updates => ("icons/update.svg", t("Updates", "更新")),
            };
            let on = self.pane == pane;
            let mark = match rules::mark(pane, &facts, &pairs) {
                rules::Mark::None => None,
                rules::Mark::Orange => Some(widgets::dot(7., theme.orange).into_any_element()),
                rules::Mark::Red => Some(widgets::dot(7., theme.red).into_any_element()),
                rules::Mark::Count(n) => Some(
                    div()
                        .flex_none()
                        .min_w(px(17.))
                        .h(px(17.))
                        .px(px(5.))
                        .rounded_full()
                        .bg(theme.orange.opacity(0.9))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(gpui::white())
                        .child(n.to_string())
                        .into_any_element(),
                ),
            };
            let trailing = (pane == Pane::Autonomy).then(|| {
                let yolo = self.autonomy == Mode::Yolo;
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(if yolo { theme.red } else { theme.secondary })
                    .when(yolo, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(mode_name(self.autonomy))
            });
            let go = self.go_to(pane);
            div()
                .id(gpui::ElementId::Name(
                    format!("setup-nav-{}", pane.as_str()).into(),
                ))
                .role(Role::Tab)
                .aria_label(label)
                .h(px(30.))
                .px(px(8.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .gap(px(9.))
                .when(on, |d| d.bg(theme.sidebar_selected))
                .when(!on, |d| d.hover(|s| s.bg(theme.control)))
                .active(|s| s.opacity(0.7))
                .on_click(move |_, _, cx| go(cx))
                .child(
                    svg()
                        .path(icon)
                        .flex_none()
                        .size(px(16.))
                        .text_color(if on { theme.accent } else { theme.secondary }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .children(mark)
                .children(trailing)
        });
        let ring = theme.accent;
        let version = env!("CARGO_PKG_VERSION");
        div()
            .w(px(SIDEBAR))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .pt(px(48.))
            .px(px(10.))
            .pb(px(14.))
            .text_color(theme.label)
            .child(
                // One stop for Tab; ↑ and ↓ move between panes.
                div()
                    .id("setup-nav")
                    .role(Role::TabList)
                    .tab_index(0)
                    .rounded(px(9.))
                    .focus_visible(move |s| s.shadow(vec![widgets::ring_shadow(ring)]))
                    .on_key_down(move |e: &KeyDownEvent, _, cx| {
                        let down = match e.keystroke.key.as_str() {
                            "down" => true,
                            "up" => false,
                            _ => return,
                        };
                        local(&this, cx, move |setup, cx| {
                            let next = setup.pane.step(down);
                            setup.go(next, cx);
                        });
                        cx.stop_propagation();
                    })
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(items),
            )
            .child(
                div()
                    .mt_auto()
                    .px(px(8.))
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .truncate()
                    .child(tf!("Version {version}", "版本 {version}")),
            )
            .into_any_element()
    }

    /// The bundle runs from a temporary place: what breaks, and Move to
    /// Applications, which copies it there and opens the copy. It stays
    /// above every pane.
    fn location_banner(&self, why: Temporary, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let detail = match why {
            Temporary::DiskImage => t(
                "Running from the disk image: permissions and agents set up here break once it moves",
                "当前从磁盘映像运行，移动后此处设置的权限和 agent 会失效",
            ),
            Temporary::Downloads => t(
                "Running from Downloads: permissions and agents set up here break once it moves",
                "当前从“下载”运行，移动后此处设置的权限和 agent 会失效",
            ),
            Temporary::Translocated => t(
                "macOS runs a temporary copy: permissions and agents set up here won't last",
                "macOS 正在运行临时副本，此处设置的权限和 agent 不会保留",
            ),
        };
        let note = match &self.moving {
            MoveStep::AskReplace => Some((
                t(
                    "Replace the Agent Screen in Applications?",
                    "替换“应用程序”中的 Agent Screen？",
                )
                .to_string(),
                theme.label,
            )),
            MoveStep::Failed(error) => Some((
                tf!(
                    "Didn't work: {error}. Drag it to Applications in Finder instead.",
                    "未成功：{error}。请在访达中将它拖到“应用程序”。"
                ),
                theme.orange,
            )),
            _ => None,
        };
        let action = match &self.moving {
            MoveStep::Copying => widgets::busy(t("Copying…", "正在拷贝…"), theme),
            MoveStep::AskReplace => {
                let cancel = shell.clone();
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(widgets::key_button(
                        "setup-move-cancel",
                        t("Cancel", "取消"),
                        None,
                        theme,
                        move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_move(cx)),
                    ))
                    .child(widgets::key_button(
                        "setup-move-replace",
                        t("Replace", "替换"),
                        Some(theme.orange),
                        theme,
                        move |cx| {
                            tell(&shell, cx, |shell, cx| shell.move_to_applications(true, cx))
                        },
                    ))
                    .into_any_element()
            }
            step => widgets::key_button(
                "setup-move",
                if matches!(step, MoveStep::Failed(_)) {
                    t("Try Again", "重试")
                } else {
                    t("Move to Applications…", "移至应用程序…")
                },
                Some(theme.orange),
                theme,
                move |cx| {
                    tell(&shell, cx, |shell, cx| {
                        shell.move_to_applications(false, cx)
                    })
                },
            )
            .into_any_element(),
        };
        div()
            .rounded(px(12.))
            .bg(theme.orange.opacity(0.12))
            .border_1()
            .border_color(theme.orange.opacity(0.35))
            .child(
                widgets::row()
                    .title(t("Move to Applications First", "请先移至“应用程序”"))
                    .detail(detail)
                    .note_opt(note)
                    .action(action)
                    .render(theme, false),
            )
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
mod tests {
    use super::*;
    use agent_screen_mcp::install::State;
    use agent_screen_model::arrangement::ParkMode;

    #[test]
    fn an_unreadable_config_says_why_unless_a_connect_failed() {
        let bad = State::InvalidConfig("expected a value at line 4".into());
        assert_eq!(
            row_error(&bad, None).as_deref(),
            Some("expected a value at line 4")
        );
        assert_eq!(
            row_error(&bad, Some("denied".into())).as_deref(),
            Some("denied")
        );
        assert_eq!(row_error(&State::NotConnected, None), None);
    }

    #[test]
    fn stock_aerospace_counts_as_not_set_up() {
        assert!(aerospace_unset(Some(Ignoring::Available)));
        assert!(aerospace_unset(Some(Ignoring::Unsupported)));
        assert!(!aerospace_unset(Some(Ignoring::Yes)));
        assert!(!aerospace_unset(None));
    }

    #[test]
    fn the_side_line_names_the_side_and_warns_only_for_a_manual_conflict() {
        crate::i18n::set_for_test(crate::i18n::Lang::En);
        let auto_left = ParkSetting {
            mode: ParkMode::Auto,
            side: Side::Left,
        };
        assert_eq!(
            park_detail(auto_left, Some(Side::Left)),
            (
                "Auto: left, away from the Mac linked on the right".to_string(),
                false
            )
        );
        assert!(!park_detail(ParkSetting::default(), None).1);
        let manual_right = ParkSetting {
            mode: ParkMode::Manual,
            side: Side::Right,
        };
        let (text, warn) = park_detail(manual_right, Some(Side::Left));
        assert!(warn && text.contains("linked on the right"), "{text}");
        assert!(!park_detail(manual_right, Some(Side::Right)).1);
        assert!(!park_detail(manual_right, None).1);
    }

    #[test]
    fn each_state_has_its_pill() {
        assert_eq!(pill_of(&State::Connected, true), Pill::Live);
        assert_eq!(pill_of(&State::Connected, false), Pill::Configured);
        // A session counts only while the config runs this copy.
        let stale = State::StalePath("/Volumes/x".into());
        assert_eq!(pill_of(&stale, true), Pill::Stale);
        assert_eq!(pill_of(&State::NotConnected, true), Pill::NotConnected);
        assert_eq!(
            pill_of(&State::InvalidConfig("x".into()), false),
            Pill::Invalid
        );
    }

    #[test]
    fn the_mixed_preview_shows_every_state() {
        let rows = preview_rows("setup-agents-mixed");
        for pill in [
            Pill::Live,
            Pill::Configured,
            Pill::Stale,
            Pill::NotConnected,
            Pill::Invalid,
        ] {
            assert!(rows.iter().any(|r| r.pill == pill), "{pill:?}");
        }
        assert!(rows.len() > 5);
        assert!(
            rows.iter()
                .all(|r| agent_screen_mcp::install::client(r.id).is_some())
        );
    }
}
