//! The Displays window: the user's own screens, drawn to scale without
//! Agent Displays or AeroSpace's closet, and what Universal Control has
//! stored for another Mac. Read-only: it writes no display configuration,
//! no Universal Control preference and no system setting. How to Fix maps
//! what System Settings shows, hidden displays as grey outlines, and opens
//! Displays Settings on the user's click; the user drags there. The window
//! re-reads when it opens, when it becomes key and after a display change,
//! so it confirms the link once the user is back.

use super::help_card::{Tone, button};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use agent_screen_model::arrangement::Side;
use agent_screen_model::inventory::{Class, Inventory, Online};
use agent_screen_model::model::{DisplayId, Rect};
use agent_screen_model::uc::{self, Diagnosis, End, Link};
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, div, px, svg,
};
use std::time::Duration;

pub const WIDTH: f32 = 640.;
pub const HEIGHT: f32 = 460.;
const CANVAS: (f32, f32) = (592., 236.);
const MAP: (f32, f32) = (520., 200.);
/// After a display change, wait this long for the burst to settle, then
/// read once more later: change callbacks have lagged by 4 s.
const SETTLE: Duration = Duration::from_millis(300);
const LATE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);

/// The made-up surfaces `debugShow` opens.
pub const PREVIEWS: [&str; 7] = [
    "displays-ok",
    "displays-closet-link",
    "displays-agent-link",
    "displays-offline-link",
    "displays-edge-held",
    "displays-mirror",
    "displays-fix",
];

pub struct Displays {
    shell: WeakEntity<Shell>,
    snapshot: Option<Snapshot>,
    /// The made-up surface shown instead of a real read, if any.
    preview: Option<&'static str>,
    /// Whether How to Fix shows.
    fix: bool,
    /// Reads finished, for scripts.
    reads: u64,
    generation: u64,
    _watch: Task<()>,
}

impl Displays {
    pub fn new(
        shell: WeakEntity<Shell>,
        preview: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |this: &mut Displays, window, cx| {
            if window.is_window_active() {
                this.refresh(cx);
            }
        })
        .detach();
        let watch = cx.spawn(async move |this, cx| {
            let mut seen = crate::mac::cg::display_change_stamp();
            loop {
                cx.background_executor().timer(POLL).await;
                let stamp = crate::mac::cg::display_change_stamp();
                if stamp == seen {
                    continue;
                }
                // Wait until changes stop for SETTLE, then read, and once
                // more LATE after.
                seen = stamp;
                loop {
                    cx.background_executor().timer(SETTLE).await;
                    let now = crate::mac::cg::display_change_stamp();
                    if now == seen {
                        break;
                    }
                    seen = now;
                }
                if this.update(cx, |d, cx| d.refresh(cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(LATE).await;
                if this.update(cx, |d, cx| d.refresh(cx)).is_err() {
                    return;
                }
            }
        });
        let mut this = Self {
            shell,
            snapshot: None,
            preview: None,
            fix: false,
            reads: 0,
            generation: 0,
            _watch: watch,
        };
        this.show(preview, cx);
        this
    }

    /// Show a made-up surface, or the real displays.
    pub fn show(&mut self, preview: Option<&'static str>, cx: &mut Context<Self>) {
        self.preview = preview;
        self.fix = preview == Some("displays-fix");
        match preview.and_then(made_up) {
            Some(snapshot) => {
                self.generation += 1;
                self.snapshot = Some(snapshot);
                self.reads += 1;
                cx.notify();
            }
            None => self.refresh(cx),
        }
    }

    /// Read the displays and the stored link off the main thread. A
    /// preview keeps its made-up data.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        let names = crate::mac::native::screen_names();
        cx.spawn(async move |this, cx| {
            let snapshot = cx
                .background_executor()
                .spawn(async move { crate::mac::uc::snapshot(&names) })
                .await;
            let _ = this.update(cx, |d, cx| {
                if d.generation == generation {
                    // A repaired link shows its confirmation, not the card.
                    if !snapshot.diagnoses.iter().any(|x| x.needs_fix()) {
                        d.fix = false;
                    }
                    d.snapshot = Some(snapshot);
                    d.reads += 1;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn set_fix(&mut self, fix: bool, cx: &mut Context<Self>) {
        self.fix = fix;
        cx.notify();
    }

    /// What the window shows and holds, for `debugDisplaysState`.
    pub fn debug_state(&self) -> serde_json::Value {
        let mut state = match &self.snapshot {
            Some(s) => snapshot_json(s),
            None => serde_json::json!({}),
        };
        state["window"] = serde_json::json!({
            "open": true,
            "preview": self.preview,
            "fix": self.fix,
            "reads": self.reads,
            "lines": self.lines(),
            "buttons": self.buttons().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        });
        state
    }

    /// Every line of text the window shows now, in the UI language.
    fn lines(&self) -> Vec<String> {
        let Some(s) = &self.snapshot else {
            return vec![t("Reading displays…", "正在读取显示器…").to_string()];
        };
        let mut lines: Vec<String> = s
            .inventory
            .ui_tiles()
            .iter()
            .map(|tile| tile_name(&s.inventory, tile.display.id()))
            .collect();
        lines.extend(hidden_line(&s.inventory));
        lines.extend(s.diagnoses.iter().filter_map(|d| line(d, &s.inventory)));
        if self.fix {
            lines.push(
                t(
                    "Link the Other Mac to Your Screen",
                    "把另一台 Mac 链接到你的屏幕",
                )
                .into(),
            );
            lines.extend(fix_sentence(s));
            lines.push(fix_note().into());
        }
        lines
    }

    /// The buttons shown now, by id and label.
    fn buttons(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(s) = &self.snapshot {
            if self.fix {
                out.push(("displays-fix-open", open_label().into()));
                out.push(("displays-fix-done", t("Done", "完成").into()));
                return out;
            }
            if let Some(side) = s.diagnoses.iter().find_map(Diagnosis::park_instead) {
                out.push(("displays-park", park_label(side).into()));
            }
            if s.diagnoses.iter().any(Diagnosis::needs_fix) {
                out.push(("displays-how", t("How to Fix", "修复方法").into()));
            }
        }
        out.push(("displays-open", open_label().into()));
        out
    }
}

/// The snapshot as JSON: classes, tiles and the diagnosis, in English.
pub fn snapshot_json(s: &Snapshot) -> serde_json::Value {
    let rect = |r: &Rect| serde_json::json!([r.x, r.y, r.width, r.height]);
    let classes: Vec<_> = s
        .inventory
        .displays
        .iter()
        .map(|d| {
            let (vendor, model) = crate::mac::cg::vendor_model(d.id);
            serde_json::json!({
                "id": d.id,
                "class": d.class.as_str(),
                "vendor": vendor,
                "model": model,
                "active": d.active,
                "bounds": rect(&d.bounds),
            })
        })
        .collect();
    let tiles: Vec<_> = s
        .inventory
        .ui_tiles()
        .iter()
        .map(|t| {
            let (vendor, model) = crate::mac::cg::vendor_model(t.display.id());
            serde_json::json!({
                "id": t.display.id(),
                "members": t.names.len(),
                "main": t.main,
                "vendor": vendor,
                "model": model,
                "bounds": rect(&t.bounds),
            })
        })
        .collect();
    let counts: serde_json::Map<String, serde_json::Value> = Class::ALL
        .iter()
        .map(|c| (c.as_str().to_string(), s.inventory.count(*c).into()))
        .collect();
    serde_json::json!({
        "classes": classes,
        "counts": counts,
        "hidden": s.inventory.hidden_count(),
        "tiles": tiles,
        "diagnosis": s.diagnoses.iter().map(|d| d.line(&s.inventory)).collect::<Vec<_>>(),
        "fix": s.diagnoses.iter().any(Diagnosis::needs_fix),
    })
}

fn open_label() -> &'static str {
    t("Open Displays Settings", "打开显示器设置")
}

fn park_label(side: Side) -> &'static str {
    match side {
        Side::Left => t("Park on the Left", "停到左侧"),
        Side::Right => t("Park on the Right", "停到右侧"),
    }
}

fn fix_note() -> &'static str {
    t(
        "Come back here after the drag. This window checks the link again.",
        "拖完回到这里，窗口会再次检查链接。",
    )
}

/// The name a user display goes by: macOS's name, or a plain one.
fn tile_name(inventory: &Inventory, id: DisplayId) -> String {
    let Some(d) = inventory.get(id) else {
        return t("a display", "一块显示器").into();
    };
    let mut names = vec![name(d)];
    names.extend(
        inventory
            .displays
            .iter()
            .filter(|m| m.class == Class::MirrorSecondary && m.mirror_of == Some(id))
            .map(name),
    );
    names.join(" + ")
}

fn name(d: &Online) -> String {
    if !d.name.is_empty() {
        d.name.clone()
    } else if d.builtin {
        t("Built-in Display", "内建显示器").into()
    } else {
        t("Display", "显示器").into()
    }
}

/// What a hidden display is called in a sentence.
fn hidden_name(class: Class) -> &'static str {
    match class {
        Class::Closet => t("AeroSpace's hidden display", "AeroSpace 的隐藏屏"),
        _ => t("an Agent Display", "一块 Agent 显示器"),
    }
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => t("left", "左侧"),
        Side::Right => t("right", "右侧"),
    }
}

/// What the canvas leaves out, or nothing when it leaves nothing out.
fn hidden_line(inventory: &Inventory) -> Option<String> {
    let agents = inventory.agent_count();
    let closet = inventory.count(Class::Closet) > 0;
    match (agents, closet) {
        (0, false) => None,
        (0, true) => Some(
            t(
                "AeroSpace's hidden display is not shown",
                "未显示 AeroSpace 的隐藏屏",
            )
            .into(),
        ),
        (1, false) => Some(t("1 Agent Display is not shown", "未显示 1 个 Agent 显示器").into()),
        (1, true) => Some(
            t(
                "1 Agent Display and AeroSpace's hidden display are not shown",
                "未显示 1 个 Agent 显示器和 AeroSpace 的隐藏屏",
            )
            .into(),
        ),
        (n, false) => Some(tf!(
            "{n} Agent Displays are not shown",
            "未显示 {n} 个 Agent 显示器"
        )),
        (n, true) => Some(tf!(
            "{n} Agent Displays and AeroSpace's hidden display are not shown",
            "未显示 {n} 个 Agent 显示器和 AeroSpace 的隐藏屏"
        )),
    }
}

/// The window's line for a diagnosis; None for what only diagnostics say.
fn line(d: &Diagnosis, inventory: &Inventory) -> Option<String> {
    Some(match d {
        Diagnosis::OnUser { display, .. } => {
            let display = tile_name(inventory, *display);
            tf!(
                "The other Mac is linked to {display}.",
                "另一台 Mac 链接在{display}上。"
            )
        }
        Diagnosis::OnHidden {
            class: Class::Closet,
            ..
        } => t(
            "The other Mac is linked to AeroSpace's hidden display. Your pointer can't reach it from your screen.",
            "另一台 Mac 链接在 AeroSpace 的隐藏屏上，指针无法从你的屏幕到达。",
        )
        .into(),
        Diagnosis::OnHidden { .. } => t(
            "The other Mac is linked to an Agent Display. Your pointer can't reach it from your screen.",
            "另一台 Mac 链接在一块 Agent 显示器上，指针无法从你的屏幕到达。",
        )
        .into(),
        Diagnosis::EndpointOffline { .. } => t(
            "The stored link points to a display that isn't connected.",
            "已存的链接指向一块未连接的显示器。",
        )
        .into(),
        Diagnosis::EdgeHeld { side, class, .. } => {
            let (side, holder) = (side_name(*side), hidden_name(*class));
            tf!(
                "No stored link. A Mac on the {side} would attach to {holder}, not your screen.",
                "没有已存的链接。{side}的 Mac 会接到{holder}，接不到你的屏幕。"
            )
        }
        Diagnosis::NoLink => t("No stored link.", "没有已存的链接。").into(),
        Diagnosis::Unreadable(_) | Diagnosis::Ambiguous => return None,
    })
}

/// How to Fix's one sentence, naming the user display to drag against.
fn fix_sentence(s: &Snapshot) -> Option<String> {
    let (display, _) = s
        .diagnoses
        .iter()
        .find_map(|d| d.fix_target(&s.inventory))?;
    let display = tile_name(&s.inventory, display.id());
    Some(tf!(
        "In System Settings, drag the other Mac's screen against {display}.",
        "在系统设置里，把另一台 Mac 的屏幕拖到{display}旁边。"
    ))
}

impl Render for Displays {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let body: AnyElement = match &self.snapshot {
            None => div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.secondary)
                .child(t("Reading displays…", "正在读取显示器…"))
                .into_any_element(),
            Some(s) if self.fix => self.fix_card(s, &theme, cx).into_any_element(),
            Some(s) => self.overview(s, &theme, cx).into_any_element(),
        };
        div()
            .id("displays-window")
            .role(Role::Group)
            .aria_label(SharedString::from(t("Displays", "显示器")))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .text_color(theme.label)
            .px(px(24.))
            .pt(px(36.))
            .pb(px(18.))
            .gap(px(10.))
            .child(body)
    }
}

impl Displays {
    fn overview(&self, s: &Snapshot, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles = s.inventory.ui_tiles();
        let rects: Vec<Rect> = tiles.iter().map(|t| t.bounds).collect();
        let linked: Vec<(DisplayId, Option<Side>)> = s
            .diagnoses
            .iter()
            .filter_map(|d| match d {
                Diagnosis::OnUser { display, side, .. } => Some((*display, *side)),
                _ => None,
            })
            .collect();
        let fit = Fit::new(&rects, CANVAS);
        let canvas = div()
            .id("displays-canvas")
            .relative()
            .flex_none()
            .w(px(CANVAS.0))
            .h(px(CANVAS.1))
            .rounded(px(12.))
            .bg(theme.control.opacity(0.5))
            .children(tiles.iter().map(|tile| {
                let id = tile.display.id();
                let edge = linked.iter().find(|(d, _)| *d == id).map(|(_, s)| *s);
                tile_view(
                    fit.place(&tile.bounds),
                    tile_name(&s.inventory, id),
                    Some(size_text(&tile.bounds)),
                    tile.main,
                    TileLook::User {
                        linked: edge.is_some(),
                    },
                    edge.flatten(),
                    theme,
                )
            }));
        let hidden = hidden_line(&s.inventory);
        let diagnoses: Vec<(bool, bool, String)> = s
            .diagnoses
            .iter()
            .filter_map(|d| {
                let ok = matches!(d, Diagnosis::OnUser { .. });
                line(d, &s.inventory).map(|l| (d.needs_fix(), ok, l))
            })
            .collect();
        let buttons = self.buttons();
        let park = s.diagnoses.iter().find_map(Diagnosis::park_instead);
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(canvas)
            .when_some(hidden, |d, hidden| {
                d.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.secondary)
                        .child(hidden),
                )
            })
            .child(
                div()
                    .mt(px(4.))
                    .text_size(px(11.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.secondary)
                    .child(t("Universal Control", "通用控制")),
            )
            .children(diagnoses.into_iter().map(|(fix, ok, text)| {
                let (icon, color) = if fix {
                    ("icons/alert.svg", theme.orange)
                } else if ok {
                    ("icons/check.svg", gpui::rgb(0x34c759).into())
                } else {
                    ("icons/display.svg", theme.secondary)
                };
                div()
                    .flex()
                    .gap(px(8.))
                    .items_start()
                    .child(
                        svg()
                            .path(icon)
                            .flex_none()
                            .mt(px(2.))
                            .size(px(14.))
                            .text_color(color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .line_height(px(18.))
                            .child(text),
                    )
            }))
            .child(div().flex_1())
            .child(self.button_row(buttons, park, theme, cx))
    }

    fn button_row(
        &self,
        buttons: Vec<(&'static str, String)>,
        park: Option<Side>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let preview = self.preview.is_some();
        div()
            .flex_none()
            .flex()
            .justify_end()
            .gap(px(8.))
            .children(buttons.into_iter().map(|(id, label)| {
                let tone = match id {
                    "displays-how" | "displays-fix-open" => Tone::Accent,
                    _ => Tone::Plain,
                };
                let shell = self.shell.clone();
                let entity = cx.entity().downgrade();
                button(id, label, tone, theme)
                    .px(px(16.))
                    .on_click(move |_, _, cx| match id {
                        "displays-open" | "displays-fix-open" => open_settings(),
                        "displays-how" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(true, cx));
                        }
                        "displays-fix-done" => {
                            let _ = entity.update(cx, |d, cx| d.set_fix(false, cx));
                        }
                        // As a click on Settings' side row (#351). A preview's
                        // made-up data moves nothing.
                        "displays-park" if !preview => {
                            if let Some(side) = park {
                                tell(&shell, cx, move |shell, cx| {
                                    shell.choose_park_side(side, cx);
                                });
                            }
                        }
                        _ => {}
                    })
            }))
    }

    fn fix_card(&self, s: &Snapshot, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let target = s.diagnoses.iter().find_map(|d| d.fix_target(&s.inventory));
        let set = s.inventory.uc_set();
        let rects: Vec<Rect> = set.iter().map(|d| d.bounds).collect();
        let fit = Fit::new(&rects, MAP);
        let map = div()
            .id("displays-map")
            .relative()
            .flex_none()
            .w(px(MAP.0))
            .h(px(MAP.1))
            .children(set.iter().map(|d| {
                let target_here = target.is_some_and(|(t, _)| t.id() == d.id);
                let look = if d.class.hidden() {
                    TileLook::Hidden
                } else {
                    TileLook::User {
                        linked: target_here,
                    }
                };
                let label = if d.class.hidden() {
                    String::new()
                } else {
                    tile_name(&s.inventory, d.id)
                };
                tile_view(
                    fit.place(&d.bounds),
                    label,
                    None,
                    d.main,
                    look,
                    target.filter(|_| target_here).and_then(|(_, side)| side),
                    theme,
                )
            }));
        let sentence = fix_sentence(s);
        div()
            .id("displays-fix")
            .role(Role::Dialog)
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(18.))
            .bg(theme.control.opacity(0.5))
            .border_1()
            .border_color(theme.card_border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        svg()
                            .path("icons/display.svg")
                            .size(px(15.))
                            .text_color(theme.accent),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(t(
                                "Link the Other Mac to Your Screen",
                                "把另一台 Mac 链接到你的屏幕",
                            )),
                    ),
            )
            .child(div().flex().justify_center().child(map))
            .children(
                sentence.map(|text| div().text_size(px(12.5)).line_height(px(18.)).child(text)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .child(fix_note()),
            )
            .child(div().flex_1())
            .child(self.button_row(self.buttons(), None, theme, cx))
    }
}

fn size_text(r: &Rect) -> String {
    format!("{} × {}", r.width.round() as i64, r.height.round() as i64)
}

#[derive(Clone, Copy)]
enum TileLook {
    User { linked: bool },
    Hidden,
}

/// One display on the canvas or the map. `edge` marks the side the other
/// Mac meets.
fn tile_view(
    at: (f32, f32, f32, f32),
    label: String,
    size: Option<String>,
    main: bool,
    look: TileLook,
    edge: Option<Side>,
    theme: &Theme,
) -> impl IntoElement {
    let (x, y, w, h) = at;
    let (bg, border, width) = match look {
        TileLook::User { linked: true } => (theme.accent.opacity(0.14), theme.accent, 2.),
        TileLook::User { linked: false } => (theme.card, theme.card_border, 1.),
        TileLook::Hidden => (gpui::transparent_black(), theme.secondary.opacity(0.45), 1.),
    };
    let user = matches!(look, TileLook::User { .. });
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .rounded(px(6.))
        .bg(bg)
        .border(px(width))
        .border_color(border)
        .overflow_hidden()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .when(main && user, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px((h * 0.06).clamp(3., 8.)))
                    .bg(theme.menu_strip),
            )
        })
        .when_some(edge, |d, side| {
            let bar = div()
                .absolute()
                .top(px(h * 0.2))
                .h(px(h * 0.6))
                .w(px(4.))
                .rounded_full()
                .bg(theme.accent);
            d.child(match side {
                Side::Left => bar.left(px(2.)),
                Side::Right => bar.right(px(2.)),
            })
        })
        .when(!label.is_empty(), |d| {
            d.child(
                div()
                    .max_w(px((w - 12.).max(0.)))
                    .truncate()
                    .text_size(px(11.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(label),
            )
        })
        .when_some(size, |d, size| {
            d.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.secondary)
                    .child(size),
            )
        })
}

/// Global display rects scaled to fit a box, centered, with a margin.
struct Fit {
    origin: (f64, f64),
    scale: f64,
    offset: (f64, f64),
}

impl Fit {
    fn new(rects: &[Rect], (w, h): (f32, f32)) -> Fit {
        let margin = 16.;
        let Some(first) = rects.first() else {
            return Fit {
                origin: (0., 0.),
                scale: 1.,
                offset: (0., 0.),
            };
        };
        let all = rects.iter().fold(*first, |a, r| a.union(r));
        let (bw, bh) = (w as f64 - margin * 2., h as f64 - margin * 2.);
        let scale = (bw / all.width.max(1.)).min(bh / all.height.max(1.));
        Fit {
            origin: (all.x, all.y),
            scale,
            offset: (
                margin + (bw - all.width * scale) / 2.,
                margin + (bh - all.height * scale) / 2.,
            ),
        }
    }

    fn place(&self, r: &Rect) -> (f32, f32, f32, f32) {
        let gap = 1.5;
        (
            ((r.x - self.origin.0) * self.scale + self.offset.0 + gap) as f32,
            ((r.y - self.origin.1) * self.scale + self.offset.1 + gap) as f32,
            (r.width * self.scale - gap * 2.).max(4.) as f32,
            (r.height * self.scale - gap * 2.).max(4.) as f32,
        )
    }
}

/// Open System Settings > Displays on the user's screen. Only a click
/// does; no script presses it.
pub fn open_settings() {
    let _ = std::process::Command::new("/usr/bin/open")
        .arg("x-apple.systempreferences:com.apple.Displays-Settings.extension")
        .spawn();
}

/// The made-up data each preview surface shows, through the same
/// inventory and diagnosis the real read uses. Synthetic UUIDs.
fn made_up(surface: &str) -> Option<Snapshot> {
    fn online(id: DisplayId, class: Class, bounds: Rect, name: &str) -> Online {
        Online {
            id,
            uuid: format!("00000000-0000-0000-0000-{id:012X}"),
            name: name.into(),
            bounds,
            active: true,
            main: false,
            builtin: false,
            mirror_of: None,
            class,
        }
    }
    let uuid = |id: DisplayId| format!("00000000-0000-0000-0000-{id:012X}");
    let peer = "11111111-2222-3333-4444-555555555555".to_string();
    let end = |device: &str, display: String| End {
        device: device.into(),
        display,
    };
    let mut builtin = online(
        1,
        Class::User,
        Rect::new(0., 0., 1728., 1117.),
        t("Built-in Retina Display", "内建视网膜显示器"),
    );
    builtin.main = true;
    builtin.builtin = true;
    let mut displays = vec![builtin];
    let agents = |displays: &mut Vec<Online>, count: u32| {
        for i in 0..count {
            displays.push(online(
                10 + i,
                Class::Ours,
                Rect::new(1728. + 1280. * i as f64, -800., 1280., 800.),
                "",
            ));
        }
    };
    let closet = online(30, Class::Closet, Rect::new(1728., 1117., 1920., 1080.), "");
    let links: Vec<Link> = match surface {
        "displays-ok" => {
            displays.push(online(
                2,
                Class::User,
                Rect::new(-2560., -323., 2560., 1440.),
                "Studio Display",
            ));
            agents(&mut displays, 3);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(1)),
            }]
        }
        "displays-closet-link" | "displays-fix" => {
            agents(&mut displays, 4);
            displays.push(closet);
            // As on the developer's Mac: the peer's built-in display has
            // the same UUID as this one.
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", uuid(1)),
                second: end("HERE", uuid(30)),
            }]
        }
        "displays-agent-link" => {
            agents(&mut displays, 3);
            displays.push(closet);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer),
                second: end("HERE", uuid(12)),
            }]
        }
        "displays-offline-link" => {
            agents(&mut displays, 2);
            vec![Link {
                edge: uc::EDGE_FIRST_LEFT,
                first: end("PEER", peer.clone()),
                second: end("HERE", "99999999-8888-7777-6666-555555555555".into()),
            }]
        }
        "displays-edge-held" => {
            agents(&mut displays, 3);
            vec![]
        }
        "displays-mirror" => {
            let mut tv = online(
                3,
                Class::MirrorSecondary,
                Rect::new(0., 0., 1728., 1117.),
                "TV",
            );
            tv.mirror_of = Some(1);
            displays.push(tv);
            displays.push(online(
                2,
                Class::User,
                Rect::new(1728., 0., 1920., 1080.),
                "DELL U2720Q",
            ));
            vec![]
        }
        _ => return None,
    };
    let inventory = Inventory::new(displays);
    let diagnoses = uc::diagnose(Ok(links), &inventory);
    Some(Snapshot {
        inventory,
        diagnoses,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preview_has_made_up_data_and_the_intended_diagnosis() {
        crate::i18n::set_for_test(crate::i18n::Lang::En);
        let first = |s: &str| made_up(s).unwrap().diagnoses[0].clone();
        assert!(matches!(first("displays-ok"), Diagnosis::OnUser { .. }));
        assert!(matches!(
            first("displays-closet-link"),
            Diagnosis::OnHidden {
                class: Class::Closet,
                ..
            }
        ));
        assert!(matches!(
            first("displays-agent-link"),
            Diagnosis::OnHidden {
                class: Class::Ours,
                ..
            }
        ));
        assert!(matches!(
            first("displays-offline-link"),
            Diagnosis::EndpointOffline { .. }
        ));
        assert_eq!(first("displays-edge-held").park_instead(), Some(Side::Left));
        assert_eq!(first("displays-mirror"), Diagnosis::NoLink);
        assert_eq!(
            made_up("displays-mirror")
                .unwrap()
                .inventory
                .ui_tiles()
                .len(),
            2
        );
        for surface in PREVIEWS {
            assert!(made_up(surface).is_some(), "{surface}");
        }
        assert!(made_up("displays").is_none());
    }

    #[test]
    fn the_hidden_line_names_what_it_leaves_out() {
        crate::i18n::set_for_test(crate::i18n::Lang::En);
        let s = made_up("displays-closet-link").unwrap();
        assert_eq!(
            hidden_line(&s.inventory).as_deref(),
            Some("4 Agent Displays and AeroSpace's hidden display are not shown")
        );
        let mirror = made_up("displays-mirror").unwrap();
        assert_eq!(hidden_line(&mirror.inventory), None);
    }
}
