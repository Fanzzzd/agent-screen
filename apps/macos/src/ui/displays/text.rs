//! The Displays Window's words: each screen's name, the line under the map
//! and the line per Stored Link diagnosis, in the UI language.

use super::{Applied, Displays};
use crate::i18n::t;
use crate::mac::uc::Snapshot;
use crate::ui::setup::park_detail;
use agent_screen_model::arrangement::{ParkSetting, Side};
use agent_screen_model::inventory::{Class, Inventory, Online};
use agent_screen_model::model::DisplayId;
use agent_screen_model::uc::Diagnosis;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum LineLook {
    Plain,
    Ok,
    Warn,
}

pub(super) fn open_label() -> &'static str {
    t("Open Displays Settings", "打开显示器设置")
}

fn park_label(side: Side) -> &'static str {
    match side {
        Side::Left => t("Park on the Left", "停到左侧"),
        Side::Right => t("Park on the Right", "停到右侧"),
    }
}

pub(super) fn fix_note() -> &'static str {
    t(
        "Come back here after the drag. This window checks the link again.",
        "拖完回到这里，窗口会再次检查链接。",
    )
}

/// The name a user display goes by: macOS's name, or a plain one.
pub(super) fn tile_name(inventory: &Inventory, id: DisplayId) -> String {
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
pub(super) fn hidden_line(inventory: &Inventory) -> Option<String> {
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
pub(super) fn line(d: &Diagnosis, inventory: &Inventory) -> Option<String> {
    Some(match d {
        Diagnosis::OnUser { display, side, .. } => {
            let display = tile_name(inventory, *display);
            match side {
                Some(side) => {
                    let side = side_name(*side);
                    tf!(
                        "The other Mac is linked to the {side} edge of {display}.",
                        "另一台 Mac 链接在{display}{side}。"
                    )
                }
                None => tf!(
                    "The other Mac is linked to {display}.",
                    "另一台 Mac 链接在{display}上。"
                ),
            }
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
pub(super) fn fix_sentence(s: &Snapshot) -> Option<String> {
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

impl Displays {
    /// The line under the map: what the editor does now.
    pub(super) fn arrange_line(&self) -> Option<(String, LineLook)> {
        let s = self.snapshot.as_ref()?;
        let count = s.inventory.ui_tiles().len();
        Some(match &self.applied {
            _ if self.applying => (t("Applying…", "正在应用…").into(), LineLook::Plain),
            Some(Applied::Failed(text)) => (text.clone(), LineLook::Warn),
            Some(Applied::Done) if !self.draft.changed() => (
                t("Arrangement applied.", "排列已应用。").into(),
                LineLook::Ok,
            ),
            _ if count <= 1 => (
                t("1 display connected", "已连接 1 块显示器").into(),
                LineLook::Plain,
            ),
            _ if self.draft.changed() => (
                t(
                    "Not applied yet. Your screens move when you apply.",
                    "尚未应用，点“应用排列”后屏幕才会移动。",
                )
                .into(),
                LineLook::Plain,
            ),
            _ if !self.targets().is_empty() => (
                t("Click + to place the selected display, or drag it to adjust.",
                    "点击 + 放置选中的显示器，也可以拖动微调。").into(),
                LineLook::Plain,
            ),
            _ => (
                t(
                    "Click a display to see open positions, or drag it. Drag the menu bar to change the main display.",
                    "点击显示器查看空位，或直接拖动。拖动菜单栏可设为主显示器。",
                )
                .into(),
                LineLook::Plain,
            ),
        })
    }

    /// Every line of text the window shows now, in the UI language.
    pub(super) fn lines(&self, park: (ParkSetting, Option<Side>)) -> Vec<String> {
        let Some(s) = &self.snapshot else {
            return vec![t("Reading displays…", "正在读取显示器…").to_string()];
        };
        let mut lines: Vec<String> = s
            .inventory
            .ui_tiles()
            .iter()
            .map(|tile| tile_name(&s.inventory, tile.display.id()))
            .collect();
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
            return lines;
        }
        lines.extend(self.arrange_line().map(|(text, _)| text));
        lines.extend(hidden_line(&s.inventory));
        lines.push(t("Agent Displays", "Agent 显示器").into());
        lines.push(park_detail(park.0, park.1).0);
        lines.push(t("Universal Control", "通用控制").into());
        lines.extend(s.diagnoses.iter().filter_map(|d| line(d, &s.inventory)));
        lines
    }

    /// The buttons shown now, by id and label.
    pub(super) fn buttons(&self, park: (ParkSetting, Option<Side>)) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if let Some(s) = &self.snapshot {
            if self.fix {
                out.push(("displays-fix-open", open_label().into()));
                out.push(("displays-fix-done", t("Done", "完成").into()));
                return out;
            }
            if let Some(side) = self.park_offer(park) {
                out.push(("displays-park", park_label(side).into()));
            }
            if s.diagnoses.iter().any(Diagnosis::needs_fix) {
                out.push(("displays-how", t("How to Fix", "修复方法").into()));
            }
        }
        out.push(("displays-open", open_label().into()));
        out
    }

    /// The editor's buttons under the map, by id and label.
    pub(super) fn arrange_buttons(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if !self.arranging() || self.grab.is_some() {
            return out;
        }
        if let Some(id) = self.selected
            && id != self.draft.main()
        {
            out.push(("displays-main", t("Set as Main", "设为主显示器").into()));
        }
        if self.recalled().is_some() {
            out.push((
                "displays-recall",
                t("Load Saved Layout", "载入已存排列").into(),
            ));
        }
        if self.draft.changed() {
            out.push(("displays-reset", t("Reset", "重置").into()));
            out.push(("displays-apply", t("Apply Arrangement", "应用排列").into()));
        }
        out
    }
}
