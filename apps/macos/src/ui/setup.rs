//! The Settings window: the permissions, the agents, and Agent Displays,
//! each with its state and the one thing to do about it.
//!
//! It opens on its own when a permission is missing at launch, and from
//! Settings… in the menu bar icon's menu after. The shell keeps its state
//! current; each row turns green as the user grants, without a click here.

use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::i18n::t;
use crate::mac::aerospace::Ignoring;
use crate::mac::native::{self, MenuAction, Native};
use crate::mac::notify;
use crate::mac::permissions::{Permission, Status};
use agent_screen_model::arrangement::{ParkChoice, ParkMode, ParkSetting, Side};
use agent_screen_model::autonomy::{Mode, YoloEnd};
use agent_screen_model::location::Temporary;
use agent_screen_model::update::Channel;
use agent_screen_model::wallpaper::{self, Choice};
use gpui::{
    AnyElement, App, Context, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, StyledImage, WeakEntity, Window, div, img,
    prelude::FluentBuilder, px, svg,
};
use std::path::PathBuf;
use std::sync::Arc;

pub const WIDTH: f32 = 520.;
/// The height it opens at; it then fits its content, which grows by a
/// line when a row explains what to do in System Settings.
pub const HEIGHT: f32 = 640.;
/// The tallest it gets; its content scrolls past that.
pub const MAX_HEIGHT: f32 = 760.;

pub struct Setup {
    shell: WeakEntity<Shell>,
    /// The window's keys: Tab moves between buttons, Escape closes it.
    focus: FocusHandle,
    focused: bool,
    /// Centered once its height fits the content.
    centered: std::rc::Rc<std::cell::Cell<bool>>,
    /// The content's own height at the last paint, scrolled or not.
    content_height: std::rc::Rc<std::cell::Cell<gpui::Pixels>>,
    pub status: Status,
    /// The permission whose pane the user was sent to.
    pub waiting: Option<Permission>,
    /// That permission is still off a while after, with Agent Screen in
    /// its list.
    pub still_off: bool,
    /// Screen Recording came on while running, and capture still fails:
    /// macOS applies it to a new process.
    pub restart: bool,
    /// The agents that loaded Agent Screen's tools since it started.
    pub agent: Option<String>,
    /// The client that last loaded the tools, maybe before a restart, and
    /// the day it did.
    pub earlier: Option<(String, String)>,
    /// The Agents section: each client's state and what runs.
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
    /// Whether agents may report Agent Screen bugs (ADR 0024).
    pub reports_on: bool,
    /// Returned windows wait on the Transit Display (ADR 0031).
    pub transit_on: bool,
    /// Every display shares one macOS Space ("Displays have separate
    /// Spaces" off): a row says what that does and where to change it.
    pub spaces_shared: bool,
    /// The bundle runs from the disk image, Downloads or a translocated
    /// copy: a banner asks to move it first.
    pub temporary: Option<Temporary>,
    pub moving: MoveStep,
    pub reset: ResetStep,
    /// The Autonomy Mode, why YOLO last ended by itself, whether YOLO's
    /// confirmation shows, and whether the glow preview's caption does
    /// (ADR 0025).
    pub autonomy: Mode,
    pub yolo_ended: Option<YoloEnd>,
    pub yolo_confirm: bool,
    pub glow_caption: bool,
    /// Whether agents may attach to physical displays (ADR 0032).
    pub user_displays: bool,
    /// Whether Agent Screen skips its own app/prompt/secure-input blocks,
    /// and whether its confirmation shows (ADR 0032).
    pub unrestricted: bool,
    pub unrestricted_confirm: bool,
    icon: Arc<gpui::Image>,
    /// The built-in wallpapers' thumbnails, by id.
    thumbs: Vec<(&'static str, Arc<gpui::Image>)>,
    /// The content's scroll, for `debugShow setup-scroll-end`.
    pub scroll: gpui::ScrollHandle,
}

/// Reset Permissions: asked inline in the Permissions section first.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ResetStep {
    #[default]
    Idle,
    Confirm,
    Failed(String),
}

/// The Agents section as the shell last read it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agents {
    /// None until the first probe ends.
    pub rows: Option<Vec<AgentRow>>,
    /// The client a Connect or Disconnect runs for, or "all".
    pub busy: Option<&'static str>,
    /// The snippet Other MCP Clients last copied.
    pub copied: Option<agent_screen_mcp::install::Snippet>,
    pub prompt: Prompt,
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

/// A client's state as its row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pill {
    /// Configured, and one of its sessions loaded the tools in this run
    /// or the last day.
    Live,
    Configured,
    /// The entry runs a copy of Agent Screen that is gone or elsewhere.
    Stale,
    NotConnected,
    /// The config can't be read; Agent Screen leaves it alone.
    Invalid,
}

impl Pill {
    pub fn of(state: &agent_screen_mcp::install::State, live: bool) -> Pill {
        use agent_screen_mcp::install::State;
        match state {
            State::Connected if live => Pill::Live,
            State::Connected => Pill::Configured,
            State::StalePath(_) => Pill::Stale,
            State::NotConnected => Pill::NotConnected,
            State::InvalidConfig(_) => Pill::Invalid,
        }
    }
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
const ICON: &[u8] = include_bytes!("../../assets/app-icon.png");

impl Setup {
    pub fn new(shell: WeakEntity<Shell>, status: Status, cx: &mut Context<Setup>) -> Setup {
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
        Setup {
            shell,
            focus: cx.focus_handle(),
            focused: false,
            centered: Default::default(),
            content_height: std::rc::Rc::new(std::cell::Cell::new(px(HEIGHT))),
            status,
            waiting: None,
            still_off: false,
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
            reports_on: true,
            transit_on: false,
            spaces_shared: false,
            temporary: None,
            moving: MoveStep::Idle,
            reset: ResetStep::Idle,
            autonomy: crate::autonomy::mode(),
            yolo_ended: None,
            yolo_confirm: false,
            glow_caption: false,
            user_displays: crate::autonomy::user_displays(),
            unrestricted: crate::autonomy::unrestricted(),
            unrestricted_confirm: false,
            icon,
            thumbs,
            scroll: gpui::ScrollHandle::new(),
        }
    }

    /// The permission to grant next, top to bottom.
    fn next(&self) -> Option<Permission> {
        self.status.missing().into_iter().next()
    }
}

impl Render for Setup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        if !self.focused {
            window.focus(&self.focus, cx);
            self.focused = true;
        }
        let ready = self.status.complete() && !self.restart;
        let header = if ready {
            let status = match self.agent.clone() {
                Some(agent) => tf!(
                    "{agent} loaded Agent Screen's tools. Ask your agent to create a display: its apps run there, off your screen.",
                    "{agent} 已加载 Agent Screen 的工具。让 agent 创建显示器，它的 app 将在其中运行，不占用你的屏幕。"
                ),
                None if !self.registered.is_empty() => t(
                    "Start a new agent session and ask it to create a display. Its apps run there, off your screen.",
                    "新建一个 agent 会话，让它创建显示器。它的 app 将在其中运行，不占用你的屏幕。",
                )
                .to_string(),
                None => t(
                    "Connect your agent below, then ask it to create a display.",
                    "先在下方接入 agent，再让它创建显示器。",
                )
                .to_string(),
            };
            div()
                .flex()
                .items_center()
                .gap(px(14.))
                .child(img(self.icon.clone()).flex_none().size(px(52.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_size(px(17.))
                                .font_weight(FontWeight::BOLD)
                                .child("Agent Screen"),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.secondary)
                                .child(status),
                        ),
                )
        } else {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(img(self.icon.clone()).size(px(64.)).mb(px(6.)))
                .child(
                    div()
                        .text_size(px(19.))
                        .font_weight(FontWeight::BOLD)
                        .child(t("Get Agent Screen working", "让 Agent Screen 开始工作")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.secondary)
                        .text_center()
                        .max_w(px(380.))
                        .child(t(
                            "Agents use apps on a display beside yours. Agent Screen needs to see that display and to click and type for the agent.",
                            "Agent 在独立的显示器上操作 app。Agent Screen 需要读取该显示器的画面，并代 agent 点击和输入。",
                        )),
                )
        };
        let mut permissions: Vec<AnyElement> = Vec::new();
        if self.reset != ResetStep::Idle {
            permissions.push(self.reset_row(&theme).into_any_element());
        }
        permissions.extend(Permission::ALL.map(|p| self.row(p, &theme).into_any_element()));
        permissions.push(self.notifications_row(&theme).into_any_element());
        // Until setup is done, only what makes the Mac work well with agents.
        let mut displays = vec![self.colorsync_row(&theme).into_any_element()];
        if ready {
            displays.push(self.wallpaper_row(&theme).into_any_element());
            displays.push(self.side_row(&theme).into_any_element());
            displays.push(self.screens_row(&theme).into_any_element());
            if self.aerospace.is_some() || !self.pinned.is_empty() {
                displays.push(self.aerospace_row(&theme).into_any_element());
            }
            if self.spaces_shared {
                displays.push(self.spaces_row(&theme).into_any_element());
            }
            displays.push(self.transit_row(&theme).into_any_element());
        }
        let shell = self.shell.clone();
        let content = div()
            .flex()
            .flex_col()
            .text_color(theme.label)
            .px(px(32.))
            .pt(px(if ready { 36. } else { 44. }))
            .pb(px(6.))
            .when_some(self.temporary, |d, why| {
                d.child(self.location_banner(why, &theme))
            })
            .child(header)
            .child(section_with(
                t("Permissions", "权限"),
                Some({
                    let shell = self.shell.clone();
                    link(
                        "setup-reset",
                        t("Reset Permissions…", "重置权限…"),
                        &theme,
                        move |cx| tell(&shell, cx, |shell, cx| shell.ask_reset(cx)),
                    )
                    .into_any_element()
                }),
                permissions,
                &theme,
            ))
            .child(section(
                t("Autonomy", "自主模式"),
                vec![
                    self.autonomy_row(&theme).into_any_element(),
                    self.user_displays_row(&theme).into_any_element(),
                    self.unrestricted_row(&theme).into_any_element(),
                ],
                &theme,
            ))
            .child(section(
                t("Agents", "Agent"),
                vec![
                    Some(self.clients_row(&theme).into_any_element()),
                    self.client_list(&theme),
                    Some(self.other_clients_row(&theme).into_any_element()),
                    self.prompt_row(&theme),
                    Some(self.reports_row(&theme).into_any_element()),
                ]
                .into_iter()
                .flatten()
                .collect(),
                &theme,
            ))
            .child(section(
                t("Agent Displays", "Agent 显示器"),
                displays,
                &theme,
            ))
            .when(ready, |d| {
                d.child(section(
                    t("Updates", "更新"),
                    vec![self.updates_row(&theme).into_any_element()],
                    &theme,
                ))
            });
        let footer = div()
            .px(px(32.))
            .pt(px(12.))
            .pb(px(20.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    // Wraps instead of pushing the button out.
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(t(
                        "Used only on this Mac. Turn off anytime in System Settings.",
                        "权限仅在本机使用，可随时在系统设置中关闭。",
                    )),
            )
            .child(key_button(
                "setup-close",
                if ready {
                    t("Done", "完成")
                } else {
                    t("Later", "稍后")
                }
                .into(),
                // Connect is the next step until an agent loads the tools.
                (ready && (self.agent.is_some() || !self.registered.is_empty()))
                    .then_some(theme.accent),
                &theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.close_setup(cx)),
            ));
        let close = self.shell.clone();
        div()
            .track_focus(&self.focus)
            .on_key_down(move |e: &KeyDownEvent, window, cx| {
                match e.keystroke.key.as_str() {
                    "tab" if e.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    "escape" => tell(&close, cx, |shell, cx| shell.close_setup(cx)),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .on_children_prepainted({
                let centered = self.centered.clone();
                let tall = self.content_height.clone();
                move |bounds, window, _| {
                    let Some(footer) = bounds.get(1) else {
                        return;
                    };
                    // Content and footer, up to the most that fits a
                    // 13-inch screen: past that the content scrolls.
                    let height = (tall.get() + footer.size.height).min(px(MAX_HEIGHT)).ceil();
                    if (window.viewport_size().height - height).abs() > px(1.) {
                        window.resize(gpui::size(px(WIDTH), height));
                        return;
                    }
                    // It opens at a guessed height and then fits its
                    // content: once it has, center it on its screen.
                    if !centered.replace(true) {
                        center(window);
                    }
                }
            })
            .child(
                div()
                    .on_children_prepainted({
                        let tall = self.content_height.clone();
                        move |bounds, _, _| {
                            if let Some(content) = bounds.first() {
                                tall.set(content.size.height);
                            }
                        }
                    })
                    .id("setup-scroll")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            )
            .child(footer)
    }
}

/// Center the window on its screen, below the menu bar.
fn center(window: &Window) {
    let Some(ns) = native::ns_window(window) else {
        return;
    };
    let Some(screen) = ns.screen() else {
        return;
    };
    let area = screen.visibleFrame();
    let mut frame = native::frame(&ns);
    frame.origin.x = area.origin.x + (area.size.width - frame.size.width) / 2.0;
    frame.origin.y = area.origin.y + ((area.size.height - frame.size.height) / 2.0).max(0.0);
    native::set_frame(&ns, frame);
}

fn green() -> Hsla {
    gpui::rgb(0x30d158).into()
}

/// A titled group of rows.
fn section(title: &str, rows: Vec<AnyElement>, theme: &Theme) -> impl IntoElement {
    section_with(title, None, rows, theme)
}

/// A titled group of rows with a quiet action at the title's right.
fn section_with(
    title: &str,
    trailing: Option<AnyElement>,
    rows: Vec<AnyElement>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .mt(px(16.))
        .flex()
        .flex_col()
        .child(
            div()
                .px(px(4.))
                .pb(px(5.))
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.secondary)
                        .child(title.to_string()),
                )
                .children(trailing),
        )
        .child(
            div()
                .rounded(px(12.))
                .bg(theme.control)
                .flex()
                .flex_col()
                .children(rows.into_iter().enumerate().map(|(i, row)| {
                    div()
                        .when(i > 0, |d| d.border_t_1().border_color(theme.card_border))
                        .child(row)
                })),
        )
}

/// A row's icon on a tint of its color: green once it's on.
fn badge(icon: &'static str, color: Hsla, on: bool) -> gpui::Div {
    div()
        .flex_none()
        .size(px(34.))
        .rounded(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .bg(color.opacity(if on { 0.18 } else { 0.16 }))
        .child(svg().path(icon).size(px(18.)).text_color(color))
}

/// A row's state when there's nothing to do: a green check and `label`.
fn done(label: &'static str) -> AnyElement {
    let green = green();
    div()
        .flex()
        .items_center()
        .gap(px(5.))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(green)
        .child(
            svg()
                .path("icons/check.svg")
                .size(px(14.))
                .text_color(green),
        )
        .child(label)
        .into_any_element()
}

/// What a row says while something runs.
fn busy(label: &'static str, theme: &Theme) -> AnyElement {
    div()
        .text_size(px(12.))
        .text_color(theme.secondary)
        .child(label)
        .into_any_element()
}

/// One row: its icon, a title, what it does, an optional note under it,
/// and its state or button on the right.
fn item(
    lead: impl IntoElement,
    title: SharedString,
    detail: SharedString,
    note: Option<(String, Hsla)>,
    action: AnyElement,
    theme: &Theme,
) -> impl IntoElement {
    item_with(lead, title, detail, note, None, action, theme)
}

/// A row with `extra` under its text, such as links.
fn item_with(
    lead: impl IntoElement,
    title: SharedString,
    detail: SharedString,
    note: Option<(String, Hsla)>,
    extra: Option<AnyElement>,
    action: AnyElement,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .py(px(10.))
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.secondary)
                        .child(detail),
                )
                .when_some(note, |d, (text, color)| {
                    d.child(div().text_size(px(11.)).text_color(color).child(text))
                })
                .children(extra),
        )
        .child(action)
}

/// A row whose text takes the full width, with its buttons under it at
/// the right: for a question or a warning that needs a sentence.
fn stacked(
    lead: impl IntoElement,
    title: SharedString,
    detail: SharedString,
    note: Option<(String, Hsla)>,
    actions: AnyElement,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex()
        .gap(px(12.))
        .px(px(14.))
        .py(px(10.))
        .child(lead)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.secondary)
                        .child(detail),
                )
                .when_some(note, |d, (text, color)| {
                    d.child(div().text_size(px(11.)).text_color(color).child(text))
                })
                .child(div().mt(px(6.)).flex().justify_end().child(actions)),
        )
}

/// A text button under a row's detail.
fn link(
    id: &'static str,
    label: &'static str,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.accent)
        .hover(|s| s.opacity(0.75))
        .active(|s| s.opacity(0.6))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(label)
}

/// The mode's name, in the menu and Peek.
pub fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t("Ask", "询问"),
        Mode::Auto => t("Auto", "自动"),
        Mode::Yolo => "YOLO",
    }
}

/// The line under the segments, for the chosen mode.
fn mode_line(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t(
            "Agents ask before they take a window, your mouse or your keyboard.",
            "agent 取用窗口、鼠标或键盘前先询问",
        ),
        Mode::Auto => t(
            "Agents take windows you aren’t using and use your mouse and keyboard while they rest. Touch either to stop.",
            "agent 取用你没在用的窗口，在鼠标和键盘空闲时使用，一碰即停",
        ),
        Mode::Yolo => t(
            "Agents take windows, your mouse and your keyboard at once, even while you use them. ⌃⌥⌘. stops them.",
            "agent 立即占用窗口、鼠标和键盘，你正在用也不等；按 ⌃⌥⌘. 停止",
        ),
    }
}

/// Why YOLO turned itself off, until the next change of mode.
pub fn yolo_ended_line(why: YoloEnd) -> &'static str {
    match why {
        YoloEnd::Locked => t(
            "YOLO turned off when your Mac locked.",
            "Mac 锁定后 YOLO 已关闭",
        ),
        YoloEnd::Slept => t(
            "YOLO turned off when your Mac slept.",
            "Mac 睡眠后 YOLO 已关闭",
        ),
        YoloEnd::SwitchedOut => t(
            "YOLO turned off when you switched users.",
            "切换用户后 YOLO 已关闭",
        ),
        YoloEnd::Restarted => t(
            "YOLO turned off when Agent Screen restarted.",
            "Agent Screen 重启后 YOLO 已关闭",
        ),
        // Stop is the user's own act: no line.
        YoloEnd::Stopped => "",
    }
}

impl Setup {
    /// Ask, Auto and YOLO in one control, the chosen mode's line, why YOLO
    /// last ended, "Show the Red Glow", and YOLO's confirmation in place
    /// (ADR 0025).
    fn autonomy_row(&self, theme: &Theme) -> impl IntoElement {
        let segments = [
            (Mode::Ask, t("Ask", "询问")),
            (Mode::Auto, t("Auto", "自动")),
            (Mode::Yolo, "YOLO"),
        ];
        let control = div()
            .flex()
            .flex_none()
            .p(px(2.))
            .gap(px(2.))
            .rounded_full()
            .bg(theme.card)
            .children(segments.map(|(mode, label)| {
                let chosen = self.autonomy == mode;
                let color = if mode == Mode::Yolo {
                    theme.red
                } else {
                    theme.accent
                };
                let shell = self.shell.clone();
                div()
                    .id(gpui::ElementId::Name(
                        format!("setup-autonomy-{}", mode.as_str()).into(),
                    ))
                    .role(Role::Button)
                    .aria_label(label)
                    .h(px(24.))
                    .px(px(14.))
                    .flex()
                    .items_center()
                    .rounded_full()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(chosen, |d| {
                        d.bg(color.opacity(0.9)).text_color(gpui::white())
                    })
                    .when(!chosen, |d| {
                        d.text_color(theme.label)
                            .hover(|s| s.bg(theme.control_hover))
                    })
                    .active(|s| s.opacity(0.7))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .keyboard(
                        move |cx| {
                            tell(&shell, cx, move |shell, cx| {
                                shell.choose_autonomy(mode, crate::autonomy::Source::Settings, cx)
                            })
                        },
                        theme,
                    )
                    .child(label)
            }));
        let glow = {
            let shell = self.shell.clone();
            link(
                "setup-autonomy-glow",
                t("Show the Red Glow", "预览红光"),
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.show_red_glow(cx)),
            )
        };
        let ended = self
            .yolo_ended
            .filter(|_| self.autonomy != Mode::Yolo)
            .map(yolo_ended_line)
            .filter(|line| !line.is_empty());
        let confirm = self.yolo_confirm.then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            div()
                .mt(px(4.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(theme.red.opacity(0.08))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t("Turn on YOLO?", "开启 YOLO？")),
                )
                .child(
                    div().text_size(px(11.5)).text_color(theme.secondary).child(t(
                        "Agents won’t wait for you. Password fields, system prompts and protected apps stay out. YOLO turns off when your Mac locks or sleeps.",
                        "agent 不再等你。密码框、系统提示和受保护的 app 除外。Mac 锁定或睡眠后 YOLO 自动关闭",
                    )),
                )
                .child(
                    div()
                        .mt(px(6.))
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(key_button(
                            "setup-autonomy-yolo-cancel",
                            t("Cancel", "取消").into(),
                            None,
                            theme,
                            move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_yolo(cx)),
                        ))
                        .child(key_button(
                            "setup-autonomy-yolo-confirm",
                            t("Turn On YOLO", "开启 YOLO").into(),
                            Some(theme.red),
                            theme,
                            move |cx| {
                                tell(&go, cx, |shell, cx| {
                                    shell.confirm_yolo(crate::autonomy::Source::Settings, cx)
                                })
                            },
                        )),
                )
        });
        div()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(control)
                    .child(glow),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.secondary)
                    .child(mode_line(self.autonomy)),
            )
            .when_some(ended, |d, line| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.secondary)
                        .child(line),
                )
            })
            .when(self.glow_caption, |d| {
                d.child(div().text_size(px(11.)).text_color(theme.red).child(t(
                    "This glow means an agent has your mouse or keyboard.",
                    "出现红光表示 agent 正在用你的鼠标或键盘",
                )))
            })
            .children(confirm)
    }
}

/// docs/clients.md: each client's config.
pub fn open_client_guide() {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("https://github.com/Fanzzzd/agent-screen/blob/main/docs/clients.md")
        .spawn();
}

impl Setup {
    /// The bundle runs from a temporary place: what breaks, and Move to
    /// Applications, which copies it there and opens the copy.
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
            MoveStep::Copying => busy(t("Copying…", "正在拷贝…"), theme),
            MoveStep::AskReplace => {
                let cancel = shell.clone();
                div()
                    .flex()
                    .gap(px(8.))
                    .child(key_button(
                        "setup-move-cancel",
                        t("Cancel", "取消").into(),
                        None,
                        theme,
                        move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_move(cx)),
                    ))
                    .child(key_button(
                        "setup-move-replace",
                        t("Replace", "替换").into(),
                        Some(theme.orange),
                        theme,
                        move |cx| {
                            tell(&shell, cx, |shell, cx| shell.move_to_applications(true, cx))
                        },
                    ))
                    .into_any_element()
            }
            step => key_button(
                "setup-move",
                if matches!(step, MoveStep::Failed(_)) {
                    t("Try Again", "重试")
                } else {
                    t("Move to Applications…", "移至应用程序…")
                }
                .into(),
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
            .mb(px(18.))
            .rounded(px(12.))
            .bg(theme.orange.opacity(0.12))
            .border_1()
            .border_color(theme.orange.opacity(0.35))
            .child(stacked(
                badge("icons/alert.svg", theme.orange, false),
                t("Move to Applications First", "请先移至“应用程序”").into(),
                detail.into(),
                note,
                action,
                theme,
            ))
    }

    /// Notifications: optional, so setup is complete without them.
    fn notifications_row(&self, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let on = self.notifications == notify::Auth::Allowed;
        let action = match self.notifications {
            notify::Auth::Allowed => done(t("On", "已开启")),
            notify::Auth::Unknown => div().into_any_element(),
            auth => key_button(
                "setup-notifications",
                if auth == notify::Auth::Denied {
                    t("Open Settings…", "打开设置…")
                } else {
                    t("Allow…", "允许…")
                }
                .into(),
                (self.status.complete() && auth == notify::Auth::NotAsked).then_some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, |shell, _| shell.allow_notifications()),
            )
            .into_any_element(),
        };
        let detail = if self.notifications == notify::Auth::Denied {
            t(
                "Off in System Settings. Turn on Allow Notifications for Agent Screen.",
                "已在系统设置中关闭。请开启 Agent Screen 的“允许通知”。",
            )
        } else {
            t(
                "When an agent needs your help or is done",
                "Agent 需要协助或结束使用显示器时提醒你",
            )
        };
        let color = if on { green() } else { theme.accent };
        item(
            badge("icons/bell.svg", color, on),
            t("Notifications", "通知").into(),
            detail.into(),
            None,
            action,
            theme,
        )
    }

    /// The ColorSync helper: optional, like notifications (ADR 0009).
    fn colorsync_row(&self, theme: &Theme) -> impl IntoElement {
        use crate::mac::colorsync::Helper;
        let shell = self.shell.clone();
        let on = self.colorsync == Some(Helper::Ready);
        let action = if on {
            done(t("On", "已开启"))
        } else if self.colorsync_busy {
            busy(t("Waiting for your password…", "等待输入密码…"), theme)
        } else {
            key_button(
                "setup-colorsync",
                if self.colorsync == Some(Helper::Outdated) {
                    t("Update…", "更新…")
                } else {
                    t("Install…", "安装…")
                }
                .into(),
                None,
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.set_up_colorsync(cx)),
            )
            .into_any_element()
        };
        let detail = match &self.colorsync_error {
            Some(error) => tf!("Didn't work: {error}", "未成功：{error}"),
            None if on => t(
                "Keeps many displays from making your Mac stutter",
                "多块显示器时保持系统流畅",
            )
            .to_string(),
            None => t(
                "Prevents stutter. Needs admin password once",
                "防止卡顿。需输入一次管理员密码",
            )
            .to_string(),
        };
        let color = if on { green() } else { theme.accent };
        item(
            badge("icons/display.svg", color, on),
            t("Smooth Display Changes", "流畅切换显示器").into(),
            detail.into(),
            None,
            action,
            theme,
        )
    }

    /// The picture Agent Displays show: Agent Screen's own, a built-in
    /// one, or the user's, each a thumbnail under the row.
    fn wallpaper_row(&self, theme: &Theme) -> impl IntoElement {
        let detail = match self.wallpaper_choice {
            Choice::Default => t(
                "Names each display. Not in screenshots",
                "标出每块显示器，截图中不含",
            ),
            Choice::BuiltIn(_) => t(
                "Built-in picture. Not in screenshots",
                "内置图片，截图中不含",
            ),
            Choice::Custom => t(
                "Your picture. Not in agents' screenshots",
                "你选的图片，agent 截图中不含",
            ),
        };
        let choose = key_button(
            "setup-wallpaper",
            t("Choose…", "选择…").into(),
            None,
            theme,
            |_| native::send(Native::Menu(MenuAction::ChooseWallpaper)),
        )
        .into_any_element();
        let tiles = Choice::all(self.wallpaper.is_some())
            .into_iter()
            .map(|choice| self.wallpaper_tile(choice, theme).into_any_element());
        div()
            .flex()
            .flex_col()
            .child(item(
                badge("icons/image.svg", theme.accent, false),
                t("Wallpaper", "壁纸").into(),
                detail.into(),
                None,
                choose,
                theme,
            ))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .px(px(14.))
                    .pb(px(12.))
                    .children(tiles),
            )
    }

    /// One wallpaper thumbnail with its name; a click picks it.
    fn wallpaper_tile(&self, choice: Choice, theme: &Theme) -> impl IntoElement {
        let label = match choice {
            Choice::Default => t("Default", "默认"),
            Choice::Custom => t("Yours", "自选"),
            Choice::BuiltIn(id) => wallpaper::BUILT_IN
                .iter()
                .find(|b| b.id == id)
                .map_or(id, |b| t(b.en, b.zh)),
        };
        let picture = match choice {
            // Agent Screen's own in small: its color, a name over a line.
            Choice::Default => {
                let (r, g, b) = agent_screen_model::display_picture::BACKGROUND;
                let rgb = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                let bar = |w: f32, h: f32, alpha: f32| {
                    div()
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(1.))
                        .bg(gpui::white().opacity(alpha))
                };
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .bg(gpui::rgb(rgb))
                    .child(bar(24., 4., 0.95))
                    .child(bar(32., 2., 0.6))
                    .into_any_element()
            }
            Choice::BuiltIn(id) => match self.thumbs.iter().find(|(i, _)| *i == id) {
                Some((_, image)) => img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div().into_any_element(),
            },
            Choice::Custom => match self.wallpaper.clone() {
                Some(path) => img(path)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div().into_any_element(),
            },
        };
        let chosen = self.wallpaper_choice == choice;
        let shell = self.shell.clone();
        div()
            .id(gpui::ElementId::Name(
                format!("setup-wallpaper-{}", choice.as_str()).into(),
            ))
            .role(Role::Button)
            .aria_label(label)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(7.))
            .child(
                div()
                    .h(px(36.))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .border_2()
                    .border_color(if chosen {
                        theme.accent
                    } else {
                        theme.card_border
                    })
                    .child(picture),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_center()
                    .truncate()
                    .when(chosen, |d| {
                        d.text_color(theme.label).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!chosen, |d| d.text_color(theme.secondary))
                    .child(label),
            )
            .active(|s| s.opacity(0.7))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .keyboard(
                move |cx| {
                    tell(&shell, cx, move |shell, cx| {
                        shell.pick_wallpaper(choice, cx)
                    })
                },
                theme,
            )
    }

    /// Which side of the user's screens Agent Displays park on (ADR 0026):
    /// Auto parks away from a Mac linked by Universal Control; Left or
    /// Right keep the user's pick.
    fn side_row(&self, theme: &Theme) -> impl IntoElement {
        let (detail, warn) = park_detail(self.park, self.uc_recommended);
        let control =
            park_segments("setup-displays", self.park, &self.shell, true, theme).into_any_element();
        let badge_color = if warn { theme.orange } else { theme.accent };
        item(
            badge("icons/display.svg", badge_color, false),
            t("Side of Your Screens", "放在屏幕哪一侧").into(),
            detail.into(),
            None,
            control,
            theme,
        )
    }

    /// The update channel (ADR 0012): Stable takes releases, Nightly the
    /// daily builds of main. Names the running version, a nightly's with
    /// its commit, so the user can tell which they have.
    fn updates_row(&self, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let control = segmented(
            "setup-update",
            [
                (
                    Channel::Stable,
                    Channel::Stable.as_str(),
                    t("Stable", "稳定版"),
                ),
                (
                    Channel::Nightly,
                    Channel::Nightly.as_str(),
                    t("Nightly", "每日构建"),
                ),
            ],
            self.update_channel,
            theme,
            move |channel, cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_update_channel(channel, cx);
                })
            },
        );
        let detail = match self.update_channel {
            Channel::Stable => t("Releases only.", "仅正式发布的版本。"),
            Channel::Nightly => t(
                "Daily builds from main before the next release.",
                "来自 main 的每日构建，提前体验新修复。",
            ),
        };
        let version = running_version();
        item(
            badge("icons/check.svg", theme.accent, false),
            t("Update Channel", "更新渠道").into(),
            detail.into(),
            Some((tf!("Version {version}", "版本 {version}"), theme.secondary)),
            control,
            theme,
        )
    }

    /// Opens the Displays window: the user's own screens and where
    /// Universal Control links another Mac.
    fn screens_row(&self, theme: &Theme) -> impl IntoElement {
        let action = key_button(
            "setup-screens",
            t("Show…", "查看…").into(),
            None,
            theme,
            |_| native::send(Native::Menu(MenuAction::OpenDisplays)),
        )
        .into_any_element();
        item(
            badge("icons/display.svg", theme.accent, false),
            t("Your Screens", "你的屏幕").into(),
            t(
                "Where Universal Control links another Mac",
                "通用控制把另一台 Mac 链接在哪里",
            )
            .into(),
            None,
            action,
            theme,
        )
    }

    /// The Transit Display's experimental setting (ADR 0031): a Handover
    /// whose agent stopped waits there, out of sight, until the user
    /// clicks its app.
    fn transit_row(&self, theme: &Theme) -> impl IntoElement {
        let on = self.transit_on;
        let action = key_button(
            "setup-transit",
            if on {
                t("Turn Off", "关闭")
            } else {
                t("Turn On", "开启")
            }
            .into(),
            None,
            theme,
            |_| native::send(Native::Menu(MenuAction::ToggleTransit)),
        )
        .into_any_element();
        item(
            badge(
                "icons/display.svg",
                if on { green() } else { theme.secondary },
                on,
            ),
            t("Returned Windows Wait in Transit", "归还的窗口先放中转区").into(),
            t(
                "Click the app in the Dock to get its window.",
                "点 Dock 里的 app 即可取回窗口。",
            )
            .into(),
            Some((t("Experimental", "实验性").to_string(), theme.orange)),
            action,
            theme,
        )
    }

    /// AeroSpace, when it runs: whether it leaves Agent Displays alone.
    fn aerospace_row(&self, theme: &Theme) -> impl IntoElement {
        let ignoring = self.aerospace == Some(Ignoring::Yes);
        let (color, action) = if !self.pinned.is_empty() {
            (
                theme.orange,
                key_button(
                    "setup-aerospace-config",
                    t("Open Config…", "打开配置…").into(),
                    None,
                    theme,
                    |_| native::send(Native::Menu(MenuAction::OpenAeroSpaceConfig)),
                )
                .into_any_element(),
            )
        } else if ignoring {
            (green(), done(t("On", "已开启")))
        } else {
            (
                theme.accent,
                key_button(
                    "setup-aerospace",
                    t("Set Up…", "配置…").into(),
                    None,
                    theme,
                    |_| native::send(Native::Menu(MenuAction::IgnoreInAeroSpace)),
                )
                .into_any_element(),
            )
        };
        let detail = if ignoring {
            t(
                "Leaves Agent Screen's displays alone",
                "忽略 Agent Screen 的显示器",
            )
        } else {
            t(
                "Otherwise it puts your workspaces on agents' displays",
                "否则会把你的工作区放到 agent 的显示器上",
            )
        };
        let note = (!self.pinned.is_empty()).then(|| {
            (
                tf!(
                    "Workspace {} is pinned to a monitor number an agent uses",
                    "工作区 {} 固定的显示器编号已被 agent 占用",
                    self.pinned.join(", ")
                ),
                theme.orange,
            )
        });
        item(
            badge("icons/tiles.svg", color, ignoring && self.pinned.is_empty()),
            t(
                "Keep AeroSpace Off Agent Displays",
                "让 AeroSpace 忽略 Agent 显示器",
            )
            .into(),
            detail.into(),
            note,
            action,
            theme,
        )
    }

    /// "Displays have separate Spaces" off, while it is: a desktop switch
    /// takes agents' windows off their displays. Open Settings… opens
    /// Desktop & Dock; Agent Screen never changes the setting.
    fn spaces_row(&self, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let action = key_button(
            "setup-spaces",
            t("Open Settings…", "打开设置…").into(),
            None,
            theme,
            move |cx| tell(&shell, cx, |shell, cx| shell.open_spaces_settings(cx)),
        )
        .into_any_element();
        item(
            badge("icons/display.svg", theme.orange, false),
            t("Displays Have Separate Spaces", "显示器具有单独的空间").into(),
            t(
                "Off: switching desktops moves agents' windows away",
                "已关闭：切换桌面会移走 agent 的窗口",
            )
            .into(),
            Some((
                t(
                    "Turn it on in Desktop & Dock > Mission Control, then log out",
                    "请在“桌面与程序坞 > 调度中心”中打开，然后注销",
                )
                .to_string(),
                theme.orange,
            )),
            action,
            theme,
        )
    }

    /// The agent clients: how many were found, Connect All Detected, and
    /// what the agents did with the tools.
    fn clients_row(&self, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let rows = self.agents.rows.as_deref().unwrap_or_default();
        let pending = rows
            .iter()
            .filter(|r| matches!(r.pill, Pill::NotConnected | Pill::Stale))
            .count();
        let loaded = self.agent.is_some();
        let action = if self.agents.busy == Some("all") {
            busy(t("Connecting…", "正在接入…"), theme)
        } else if pending > 0 {
            key_button(
                "setup-connect",
                tf!(
                    "Connect All Detected ({pending})",
                    "一键接入全部 ({pending})"
                )
                .into(),
                self.status.complete().then_some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.connect_client(None, cx)),
            )
            .into_any_element()
        } else if loaded {
            done(t("Connected", "已接入"))
        } else {
            div().into_any_element()
        };
        let detail = match (&self.agent, &self.earlier, &self.agents.rows) {
            (Some(agent), _, _) => tf!("{agent} loaded the tools", "{agent} 已加载工具"),
            (None, _, None) => {
                t("Looking for agent clients…", "正在查找 agent 客户端…").to_string()
            }
            (None, _, Some(rows)) if rows.is_empty() => t(
                "No agent client found. Use Other MCP Clients below",
                "未找到 agent 客户端，请使用下方的其他客户端",
            )
            .to_string(),
            (None, Some((client, day)), _) => tf!(
                "{client} last loaded the tools on {day}",
                "{client} 上次于 {day}加载工具"
            ),
            (None, None, Some(rows)) => tf!(
                "{} found on this Mac",
                "在这台 Mac 上找到 {} 个",
                rows.len()
            ),
        };
        let color = if loaded { green() } else { theme.accent };
        item(
            badge("icons/plus.svg", color, loaded),
            t("MCP Clients", "MCP 客户端").into(),
            detail.into(),
            None,
            action,
            theme,
        )
    }

    /// One row per client: its state and the one thing to do about it.
    /// The list grows with its rows; only the window scrolls.
    fn client_list(&self, theme: &Theme) -> Option<AnyElement> {
        let rows = self.agents.rows.as_ref().filter(|r| !r.is_empty())?;
        let list = div()
            .flex()
            .flex_col()
            .children(rows.iter().enumerate().map(|(i, row)| {
                div()
                    .when(i > 0, |d| d.border_t_1().border_color(theme.card_border))
                    .child(self.client_row(row, theme))
            }));
        Some(list.into_any_element())
    }

    fn client_row(&self, row: &AgentRow, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let id = row.id;
        let (label, color): (String, Hsla) = match row.pill {
            Pill::Live => (t("Live now", "已实时连入").into(), green()),
            Pill::Configured if row.restart => (
                t("Configured · restart the app", "已配置，重启后生效").into(),
                green(),
            ),
            Pill::Configured => (
                t(
                    "Configured · new sessions pick it up",
                    "已配置，新开会话生效",
                )
                .into(),
                green(),
            ),
            Pill::Stale => (t("Old path", "路径已过期").into(), theme.orange),
            Pill::NotConnected => (t("Not connected", "未接入").into(), theme.secondary),
            Pill::Invalid => (t("Config can't be read", "配置格式有误").into(), theme.red),
        };
        let action = if self.agents.busy == Some(id)
            || (self.agents.busy == Some("all")
                && matches!(row.pill, Pill::NotConnected | Pill::Stale))
        {
            busy(t("Working…", "正在处理…"), theme)
        } else {
            let (key, label, prominent): (&'static str, &'static str, bool) = match row.pill {
                Pill::NotConnected => ("connect", t("Connect", "接入"), false),
                Pill::Stale => ("fix", t("Fix Path", "修复路径"), true),
                Pill::Live | Pill::Configured => ("disconnect", t("Disconnect", "断开"), false),
                Pill::Invalid => ("show", t("Show File", "显示文件"), false),
            };
            let button_id: &'static str = match key {
                "connect" => "setup-client-connect",
                "fix" => "setup-client-fix",
                "disconnect" => "setup-client-disconnect",
                _ => "setup-client-show",
            };
            small_button(
                (button_id, id),
                label,
                prominent.then_some(theme.orange),
                theme,
                move |cx| {
                    tell(&shell, cx, move |shell, cx| match key {
                        "disconnect" => shell.disconnect_client(id, cx),
                        "show" => shell.reveal_config(id),
                        _ => shell.connect_client(Some(id), cx),
                    })
                },
            )
            .into_any_element()
        };
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .pl(px(60.))
            .pr(px(14.))
            .py(px(7.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().size(px(7.)).rounded_full().bg(color))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(row.name),
                            )
                            .child(div().text_size(px(11.)).text_color(color).child(label)),
                    )
                    .when_some(row.error.clone(), |d, error| {
                        d.child(
                            div()
                                .pl(px(13.))
                                .text_size(px(11.))
                                .text_color(theme.orange)
                                .child(error),
                        )
                    }),
            )
            .child(action)
    }

    /// Any other MCP client: the config to paste, in each format, and the
    /// guide.
    fn other_clients_row(&self, theme: &Theme) -> impl IntoElement {
        use agent_screen_mcp::install::Snippet;
        let copied = self.agents.copied;
        let copy = |id: &'static str, kind: Snippet, label: &'static str| {
            let shell = self.shell.clone();
            link(
                id,
                if copied == Some(kind) {
                    t("Copied", "已复制")
                } else {
                    label
                },
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.copy_snippet(kind, cx)),
            )
        };
        let links = div()
            .flex()
            .flex_wrap()
            .gap(px(12.))
            .mt(px(2.))
            .child(copy("setup-copy-json", Snippet::Json, "JSON"))
            .child(copy("setup-copy-opencode", Snippet::OpenCode, "OpenCode"))
            .child(copy("setup-copy-toml", Snippet::Toml, "TOML"))
            .child(copy(
                "setup-copy-command",
                Snippet::Command,
                t("Command", "命令"),
            ))
            .child(link(
                "setup-client-guide",
                t("Client Guide", "客户端说明"),
                theme,
                |_| open_client_guide(),
            ));
        item_with(
            badge("icons/tray.svg", theme.secondary, false),
            t("Other MCP Clients", "其他客户端").into(),
            t(
                "Copy the server's config in the format your client takes",
                "按客户端的格式复制服务器配置",
            )
            .into(),
            None,
            Some(links.into_any_element()),
            div().into_any_element(),
            theme,
        )
    }

    /// The first thing to ask an agent, until one loads the tools; then
    /// green.
    fn prompt_row(&self, theme: &Theme) -> Option<AnyElement> {
        let shell = self.shell.clone();
        let (on, detail, action) = match &self.agents.prompt {
            Prompt::Hidden => return None,
            Prompt::Waiting { copied } => (
                false,
                t(
                    "Paste it into a new agent session",
                    "粘贴到新的 agent 会话中",
                )
                .to_string(),
                key_button(
                    "setup-copy-prompt",
                    if *copied {
                        t("Copied", "已复制")
                    } else {
                        t("Copy", "复制")
                    }
                    .into(),
                    (!*copied).then_some(theme.accent),
                    theme,
                    move |cx| tell(&shell, cx, |shell, cx| shell.copy_test_prompt(cx)),
                )
                .into_any_element(),
            ),
            Prompt::Done(agent) => (
                true,
                tf!(
                    "{agent} is using Agent Screen",
                    "{agent} 已在使用 Agent Screen"
                ),
                done(t("Working", "已生效")),
            ),
        };
        let color = if on { green() } else { theme.accent };
        Some(
            item(
                badge("icons/play.svg", color, on),
                TEST_PROMPT().into(),
                detail.into(),
                None,
                action,
                theme,
            )
            .into_any_element(),
        )
    }

    /// Whether agents may view and operate the user's physical displays (ADR 0032).
    fn user_displays_row(&self, theme: &Theme) -> impl IntoElement {
        let on = self.user_displays;
        let shell = self.shell.clone();
        let detail = if on {
            t(
                "Agents can use your main and external displays via use_display under Autonomy Mode",
                "Agent 可在自主模式约束下通过 use_display 使用你的主屏与副屏",
            )
        } else {
            t(
                "Off. Agents only operate on private virtual Agent Displays",
                "已关闭。Agent 仅使用独立的虚拟 Agent 显示器",
            )
        };
        let action = key_button(
            "setup-user-displays",
            if on {
                t("Turn Off", "关闭")
            } else {
                t("Turn On", "开启")
            }
            .into(),
            None,
            theme,
            move |cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_user_displays(!on, crate::autonomy::Source::Settings, cx)
                })
            },
        )
        .into_any_element();
        item(
            badge(
                "icons/display.svg",
                if on { theme.accent } else { theme.secondary },
                on,
            ),
            t("Allow agents on your screens", "允许 agent 使用你的屏幕").into(),
            detail.into(),
            None,
            action,
            theme,
        )
    }

    /// No restrictions (ADR 0032): what it lifts and its confirmation in
    /// place, as YOLO's. Off applies at once.
    fn unrestricted_row(&self, theme: &Theme) -> impl IntoElement {
        let on = self.unrestricted;
        let shell = self.shell.clone();
        let detail = if on {
            t(
                "On. Agent Screen doesn’t stop agents at protected apps, macOS prompts, password fields or kept windows. Stays on until you turn it off",
                "已开启。Agent Screen 不再拦截受保护的 app、系统弹窗、密码框和保留窗口。你关闭前一直开启",
            )
        } else {
            t(
                "Off. Protected apps, macOS prompts, password fields and kept windows stay with you",
                "已关闭。受保护的 app、系统弹窗、密码框和保留窗口仍归你",
            )
        };
        let action = key_button(
            "setup-unrestricted",
            if on {
                t("Turn Off", "关闭")
            } else {
                t("Turn On…", "开启…")
            }
            .into(),
            None,
            theme,
            move |cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_unrestricted(!on, crate::autonomy::Source::Settings, cx)
                })
            },
        )
        .into_any_element();
        let confirm = (self.unrestricted_confirm && !on).then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            div()
                .mx(px(14.))
                .mb(px(12.))
                .p(px(12.))
                .rounded(px(10.))
                .bg(theme.orange.opacity(0.08))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(t("Turn on No restrictions?", "开启「不拦截任何弹窗与 app」？")),
                )
                .child(
                    div().text_size(px(11.5)).text_color(theme.secondary).child(t(
                        "Agents may then use System Settings, password managers and other protected apps, click macOS prompts, type into password fields and Secure Input, and take kept windows. Ask mode and a locked screen still stop them. This is dangerous, and it stays on until you turn it off.",
                        "agent 将可以使用系统设置、密码管理器等受保护的 app，点击系统弹窗，在密码框和安全输入中输入，并取用保留窗口。询问模式和锁屏仍会拦住它们。此项有风险，开启后一直有效，直到你关闭",
                    )),
                )
                .child(
                    div()
                        .mt(px(6.))
                        .flex()
                        .justify_end()
                        .gap(px(8.))
                        .child(key_button(
                            "setup-unrestricted-cancel",
                            t("Cancel", "取消").into(),
                            None,
                            theme,
                            move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_unrestricted(cx)),
                        ))
                        .child(key_button(
                            "setup-unrestricted-confirm",
                            t("Turn On", "开启").into(),
                            Some(theme.orange),
                            theme,
                            move |cx| {
                                tell(&go, cx, |shell, cx| {
                                    shell.confirm_unrestricted(crate::autonomy::Source::Settings, cx)
                                })
                            },
                        )),
                )
        });
        div()
            .flex()
            .flex_col()
            .child(item(
                badge(
                    "icons/alert.svg",
                    if on { theme.orange } else { theme.secondary },
                    on,
                ),
                t("No restrictions", "不拦截任何弹窗与 app").into(),
                detail.into(),
                None,
                action,
                theme,
            ))
            .children(confirm)
    }

    /// Agents' bug reports: on, each waiting on the card for the user, or
    /// off.
    fn reports_row(&self, theme: &Theme) -> impl IntoElement {
        let on = self.reports_on;
        let detail = if on {
            t(
                "Agents' reports wait on a card for your review",
                "Agent 的报告先显示在卡片上供你审阅",
            )
        } else {
            t(
                "Off. Agents only show you their report",
                "已关闭。Agent 仅向你展示报告",
            )
        };
        let action = key_button(
            "setup-reports",
            if on {
                t("Turn Off", "关闭")
            } else {
                t("Turn On", "开启")
            }
            .into(),
            None,
            theme,
            |_| native::send(Native::Menu(MenuAction::ToggleReports)),
        )
        .into_any_element();
        item(
            badge(
                "icons/alert.svg",
                if on { green() } else { theme.secondary },
                on,
            ),
            t("Bug Reports", "问题报告").into(),
            detail.into(),
            None,
            action,
            theme,
        )
    }

    /// Reset Permissions, asked before it runs: what it clears, that it
    /// ends open Agent Displays, and that Settings opens again.
    fn reset_row(&self, theme: &Theme) -> impl IntoElement {
        let cancel = self.shell.clone();
        let go = self.shell.clone();
        let note = match &self.reset {
            ResetStep::Failed(error) => {
                Some((tf!("Didn't work: {error}", "未成功：{error}"), theme.orange))
            }
            _ => None,
        };
        let action = div()
            .flex()
            .gap(px(8.))
            .child(key_button(
                "setup-reset-cancel",
                t("Cancel", "取消").into(),
                None,
                theme,
                move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_reset(cx)),
            ))
            .child(key_button(
                "setup-reset-go",
                t("Reset & Reopen", "重置并重启").into(),
                Some(theme.orange),
                theme,
                move |cx| tell(&go, cx, |shell, cx| shell.reset_permissions(cx)),
            ))
            .into_any_element();
        div().bg(theme.orange.opacity(0.08)).child(stacked(
            badge("icons/alert.svg", theme.orange, false),
            t("Reset Agent Screen's Permissions?", "重置 Agent Screen 的权限？").into(),
            t(
                "Clears only its Screen Recording, Accessibility and Input Monitoring entries, ends open Agent Displays, then reopens Settings",
                "仅清除它的录屏、辅助功能和输入监控条目，结束已打开的 Agent 显示器，然后重新打开设置",
            )
            .into(),
            note,
            action,
            theme,
        ))
    }

    fn row(&self, p: Permission, theme: &Theme) -> impl IntoElement {
        let granted = self.status.has(p);
        let (icon, detail) = match p {
            Permission::ScreenRecording => (
                "icons/display.svg",
                t(
                    "Show agent displays and take screenshots",
                    "显示 Agent 显示器的画面并截图",
                ),
            ),
            Permission::Accessibility => (
                "icons/pointer.svg",
                t(
                    "Click, type and place windows for agents",
                    "代 agent 点击、输入和摆放窗口",
                ),
            ),
        };
        let shell = self.shell.clone();
        let restart_here = p == Permission::ScreenRecording && granted && self.restart;
        let waiting = self.waiting == Some(p) && !granted;
        let stuck = waiting && self.still_off;
        let action = if stuck {
            let reset = shell.clone();
            key_button(
                "setup-reset-still-off",
                t("Reset & Reopen…", "重置并重启…").into(),
                Some(theme.accent),
                theme,
                move |cx| tell(&reset, cx, |shell, cx| shell.ask_reset(cx)),
            )
            .into_any_element()
        } else if restart_here {
            key_button(
                "setup-restart",
                t("Reopen Agent Screen", "重新打开 Agent Screen").into(),
                Some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.relaunch(cx)),
            )
            .into_any_element()
        } else if granted {
            done(t("On", "已开启"))
        } else {
            let next = self.next() == Some(p);
            key_button(
                match p {
                    Permission::ScreenRecording => "setup-grant-screen",
                    Permission::Accessibility => "setup-grant-ax",
                },
                if waiting {
                    t("Open Settings Again", "重新打开设置")
                } else {
                    t("Turn On…", "开启…")
                }
                .into(),
                (next && !waiting).then_some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.grant(p, cx)),
            )
            .into_any_element()
        };
        let note = if restart_here {
            Some((
                t(
                    "Takes effect once Agent Screen reopens",
                    "重新打开 Agent Screen 后生效",
                )
                .to_string(),
                theme.orange,
            ))
        } else if stuck {
            Some((
                t(
                    "Already on? Reset clears the old entry",
                    "已开启仍无效？重置可清除旧条目",
                )
                .to_string(),
                theme.orange,
            ))
        } else if waiting {
            Some((
                t(
                    "Turn on Agent Screen in System Settings. This row updates by itself.",
                    "在系统设置中打开 Agent Screen 的开关，此处会自动更新",
                )
                .to_string(),
                theme.secondary,
            ))
        } else {
            None
        };
        let color = if granted { green() } else { theme.accent };
        let again = stuck.then(|| {
            let shell = self.shell.clone();
            link(
                match p {
                    Permission::ScreenRecording => "setup-grant-screen",
                    Permission::Accessibility => "setup-grant-ax",
                },
                t("Open Settings Again", "重新打开设置"),
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.grant(p, cx)),
            )
            .into_any_element()
        });
        item_with(
            badge(icon, color, granted),
            p.name().into(),
            detail.into(),
            note,
            again,
            action,
            theme,
        )
    }
}

pub(crate) fn button(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    button_base(id, title.clone(), prominent, theme)
        .on_click(move |_, _, cx| action(cx))
        .child(title)
}

/// A client row's button: smaller, with an id per client.
fn small_button(
    id: (&'static str, &'static str),
    title: &'static str,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.9), color, gpui::white()),
        None => (
            theme.control_hover.opacity(0.6),
            theme.control_hover,
            theme.label,
        ),
    };
    div()
        .id(gpui::ElementId::NamedChild(
            std::sync::Arc::new(gpui::ElementId::Name(id.0.into())),
            id.1.into(),
        ))
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(24.))
        .px(px(11.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(title)
}

/// A Settings button: as `button`, and the keyboard reaches it.
fn key_button(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    button_base(id, title.clone(), prominent, theme)
        .keyboard(action, theme)
        .child(title)
}

fn button_base(
    id: &'static str,
    title: SharedString,
    prominent: Option<Hsla>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.9), color, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => t("left", "左侧"),
        Side::Right => t("right", "右侧"),
    }
}

/// What the side setting does now, in one line, and whether it warns:
/// the user's own pick is the side a Mac linked by Universal Control is
/// on.
pub fn park_detail(park: ParkSetting, recommended: Option<Side>) -> (String, bool) {
    let side = side_name(park.side);
    match (park.mode, recommended) {
        (ParkMode::Auto, Some(_)) => {
            let peer = side_name(park.side.other());
            (
                tf!(
                    "Auto: {side}, away from the Mac linked on the {peer}",
                    "自动：{side}，避开{peer}链接的 Mac"
                ),
                false,
            )
        }
        (ParkMode::Auto, None) => (
            tf!(
                "Auto: {side}, until a Mac is linked on one side",
                "自动：{side}，有 Mac 链接在某一侧时自动避开"
            ),
            false,
        ),
        (ParkMode::Manual, Some(other)) if other != park.side => {
            let peer = side_name(park.side);
            (
                tf!(
                    "A Mac is linked on the {peer}. Choose Auto to keep that edge free",
                    "{peer}链接了一台 Mac。选“自动”可空出这条边"
                ),
                true,
            )
        }
        (ParkMode::Manual, _) => (
            t(
                "Displays in use move when they end",
                "使用中的显示器结束后再移过去",
            )
            .into(),
            false,
        ),
    }
}

/// The Auto / Left / Right selector, in Settings and the Displays window.
/// `live` false shows it and moves nothing, for a made-up preview.
pub fn park_segments(
    prefix: &'static str,
    park: ParkSetting,
    shell: &WeakEntity<Shell>,
    live: bool,
    theme: &Theme,
) -> gpui::Div {
    let chosen_now = park.choice();
    div()
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded_full()
        .bg(theme.card)
        .children(ParkChoice::ALL.map(|choice| {
            let label = match choice {
                ParkChoice::Auto => t("Auto", "自动"),
                ParkChoice::Side(Side::Left) => t("Left", "左侧"),
                ParkChoice::Side(Side::Right) => t("Right", "右侧"),
            };
            let chosen = chosen_now == choice;
            let shell = shell.clone();
            div()
                .id(gpui::ElementId::Name(
                    format!("{prefix}-{}", choice.as_str()).into(),
                ))
                .role(Role::Button)
                .aria_label(label)
                .h(px(24.))
                .px(px(12.))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .when(chosen, |d| {
                    d.bg(theme.accent.opacity(0.9)).text_color(gpui::white())
                })
                .when(!chosen, |d| {
                    d.text_color(theme.label)
                        .hover(|s| s.bg(theme.control_hover))
                })
                .active(|s| s.opacity(0.7))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .keyboard(
                    move |cx| {
                        if live {
                            tell(&shell, cx, move |shell, cx| {
                                shell.choose_park(choice, cx);
                            })
                        }
                    },
                    theme,
                )
                .child(label)
        }))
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

/// Two or more choices in a pill, the chosen one filled: `id-<name>` for
/// each segment's element id, for scripts and accessibility.
fn segmented<T: Copy + PartialEq + 'static, const N: usize>(
    id: &str,
    options: [(T, &str, &'static str); N],
    chosen: T,
    theme: &Theme,
    pick: impl Fn(T, &mut App) + Clone + 'static,
) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded_full()
        .bg(theme.card)
        .children(options.map(|(value, name, label)| {
            let pick = pick.clone();
            let chosen = chosen == value;
            div()
                .id(gpui::ElementId::Name(format!("{id}-{name}").into()))
                .role(Role::Button)
                .aria_label(label)
                .h(px(24.))
                .px(px(14.))
                .flex()
                .items_center()
                .rounded_full()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .when(chosen, |d| {
                    d.bg(theme.accent.opacity(0.9)).text_color(gpui::white())
                })
                .when(!chosen, |d| {
                    d.text_color(theme.label)
                        .hover(|s| s.bg(theme.control_hover))
                })
                .active(|s| s.opacity(0.7))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .keyboard(move |cx| pick(value, cx), theme)
                .child(label)
        }))
        .into_any_element()
}

/// A button the keyboard reaches: Tab stops on it, Return or Space
/// presses it, and a ring shows it has the keyboard.
pub trait Keyboard: StatefulInteractiveElement + Styled + Sized {
    fn keyboard(self, action: impl Fn(&mut App) + 'static, theme: &Theme) -> Self {
        let action = std::rc::Rc::new(action);
        let press = action.clone();
        let ring = theme.accent;
        self.tab_index(0)
            // A ring outside the button, so the layout doesn't move.
            .focus_visible(move |s| {
                s.shadow(vec![gpui::BoxShadow {
                    color: ring,
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(2.),
                    inset: false,
                }])
            })
            .on_click(move |_, _, cx| action(cx))
            .on_key_down(move |e: &KeyDownEvent, _, cx| {
                if matches!(e.keystroke.key.as_str(), "enter" | "space")
                    && !e.keystroke.modifiers.modified()
                {
                    press(cx);
                    cx.stop_propagation();
                }
            })
    }
}

impl Keyboard for gpui::Stateful<gpui::Div> {}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_mcp::install::State;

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
        assert_eq!(Pill::of(&State::Connected, true), Pill::Live);
        assert_eq!(Pill::of(&State::Connected, false), Pill::Configured);
        // A session counts only while the config runs this copy.
        let stale = State::StalePath("/Volumes/x".into());
        assert_eq!(Pill::of(&stale, true), Pill::Stale);
        assert_eq!(Pill::of(&State::NotConnected, true), Pill::NotConnected);
        assert_eq!(
            Pill::of(&State::InvalidConfig("x".into()), false),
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
