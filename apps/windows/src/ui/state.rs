//! Cross-platform view-model, actions, live preview cache, and readiness checks
//! for the Windows GPUI desktop shell.

use crate::core::{CoreUiSnapshot, DisplaySummary, QueueUiSnapshot, WindowsCore};
use crate::i18n::t;
use crate::tf;
use agent_screen_model::autonomy::Mode;
use gpui::{ImageFrame, RenderImage};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

/// Active tab in the main Windows desktop window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UiTab {
    #[default]
    Peek,
    Viewer,
    Approvals,
    Setup,
}

impl UiTab {
    /// Parse a CLI tab selector (`peek`, `viewer`, `approvals`, `setup`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "peek" => Some(Self::Peek),
            "viewer" => Some(Self::Viewer),
            "approvals" | "queue" => Some(Self::Approvals),
            "setup" | "diagnostics" => Some(Self::Setup),
            _ => None,
        }
    }
}

/// One diagnostic readiness row shown in the Setup & Diagnostics panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticCheck {
    pub label: String,
    pub ok: bool,
    pub detail: String,
}

/// User actions emitted by buttons, tabs, and system tray events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiAction {
    SelectTab(UiTab),
    OpenViewer(u64),
    ToggleTakeover(u64),
    EndDisplay(u64),
    ApproveInputQueue {
        approval: u64,
        reviewed_ids: Vec<u64>,
    },
    DeclineInputQueue {
        approval: u64,
        reviewed_ids: Vec<u64>,
    },
    InterruptInputQueue,
    SetAutonomyMode(Mode),
    RequestYoloConfirm,
    CancelYoloConfirm,
    ConfirmYolo,
    StopAutonomy,
    DismissNotice,
}

/// Cached GPU-ready preview frame rendered via [`gpui::ImageSource::Render`].
///
/// Direct `RenderImage` frames bypass GPUI's unbounded `App::loading_assets`
/// cache and are explicitly dropped with `cx.drop_image` when replaced or pruned.
#[derive(Clone)]
pub struct CachedFrame {
    pub width: u32,
    pub height: u32,
    pub image: Arc<RenderImage>,
}

/// Wrap a tightly packed BGRA8 capture buffer in a GPUI [`RenderImage`]
/// without copying or PNG round-tripping.
pub fn render_image_from_bgra(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let frame = ImageFrame::from_bgra(width, height, bgra, Duration::ZERO).ok()?;
    Some(Arc::new(RenderImage::from_frames([frame])))
}

/// Pure view-model driving the Windows GPUI shell and floating approval popup.
pub struct WindowsUiState {
    pub tab: UiTab,
    pub selected_display: Option<u64>,
    pub snapshot: CoreUiSnapshot,
    pub frames: HashMap<u64, CachedFrame>,
    pub confirming_yolo: bool,
    pub last_notice: Option<String>,
    pub last_error: Option<String>,
}

impl WindowsUiState {
    /// Build initial UI state from a live [`WindowsCore`] snapshot.
    pub fn new(core: &WindowsCore, initial_tab: UiTab) -> Self {
        let snapshot = core.ui_snapshot();
        let selected_display = snapshot.displays.first().map(|d| d.display_id);
        let tab = if initial_tab == UiTab::Peek && !snapshot.diagnostics.sudovda_available {
            UiTab::Setup
        } else {
            initial_tab
        };
        Self {
            tab,
            selected_display,
            snapshot,
            frames: HashMap::new(),
            confirming_yolo: false,
            last_notice: None,
            last_error: None,
        }
    }

    /// Refresh live state from `core`, returning any pruned [`RenderImage`]s
    /// that the caller must release via `cx.drop_image`.
    pub fn sync(&mut self, core: &WindowsCore) -> Vec<Arc<RenderImage>> {
        self.snapshot = core.ui_snapshot();
        let live_ids: Vec<u64> = self
            .snapshot
            .displays
            .iter()
            .map(|d| d.display_id)
            .collect();
        let mut evicted = Vec::new();
        self.frames.retain(|id, frame| {
            if live_ids.contains(id) {
                true
            } else {
                evicted.push(Arc::clone(&frame.image));
                false
            }
        });
        if let Some(selected) = self.selected_display
            && !live_ids.contains(&selected)
        {
            self.selected_display = live_ids.first().copied();
        }
        if self.selected_display.is_none() {
            self.selected_display = live_ids.first().copied();
        }
        evicted
    }

    /// Update the cached preview frame for `display_id`, returning any replaced
    /// or rejected [`RenderImage`] that the caller must release via `cx.drop_image`.
    pub fn store_frame(
        &mut self,
        display_id: u64,
        width: u32,
        height: u32,
        image: Arc<RenderImage>,
    ) -> Option<Arc<RenderImage>> {
        if !self
            .snapshot
            .displays
            .iter()
            .any(|d| d.display_id == display_id)
        {
            return Some(image);
        }
        self.frames
            .insert(
                display_id,
                CachedFrame {
                    width,
                    height,
                    image,
                },
            )
            .map(|prev| prev.image)
    }

    /// Currently selected Agent Display in the Viewer tab, if any.
    pub fn active_display(&self) -> Option<&DisplaySummary> {
        let id = self.selected_display?;
        self.snapshot.displays.iter().find(|d| d.display_id == id)
    }

    /// Whether the floating non-activating approval popup should be visible.
    pub fn has_pending_approvals(&self) -> bool {
        !self.snapshot.queue.pending.is_empty()
    }

    /// Display IDs whose live WGC frames should be refreshed on the next tick.
    pub fn visible_frame_targets(&self) -> Vec<u64> {
        match self.tab {
            UiTab::Peek => self
                .snapshot
                .displays
                .iter()
                .map(|d| d.display_id)
                .collect(),
            UiTab::Viewer => self.selected_display.into_iter().collect(),
            UiTab::Approvals | UiTab::Setup => Vec::new(),
        }
    }

    /// Apply a user action against `core`, updating notices, errors, and snapshot,
    /// and returning any evicted [`RenderImage`]s for GPU texture cleanup.
    pub fn apply_action(&mut self, core: &WindowsCore, action: UiAction) -> Vec<Arc<RenderImage>> {
        self.last_error = None;
        self.last_notice = None;
        let mut evicted = Vec::new();
        match action {
            UiAction::SelectTab(tab) => {
                self.tab = tab;
            }
            UiAction::OpenViewer(display_id) => {
                self.selected_display = Some(display_id);
                self.tab = UiTab::Viewer;
            }
            UiAction::ToggleTakeover(display_id) => {
                let next = !core.is_takeover_active(display_id);
                match core.set_takeover(display_id, next) {
                    Ok(true) => {
                        self.last_notice = Some(
                            t(
                                "Takeover active: agent input on this display is paused.",
                                "已接手操作：该显示器上的 Agent 输入已暂停。",
                            )
                            .to_owned(),
                        );
                    }
                    Ok(false) => {
                        self.last_notice = Some(
                            t(
                                "Control handed back to the agent.",
                                "已将控制权交回 Agent。",
                            )
                            .to_owned(),
                        );
                    }
                    Err(err) => {
                        self.last_error = Some(err.message);
                    }
                }
            }
            UiAction::EndDisplay(display_id) => match core.end_display_from_ui(display_id) {
                Ok(()) => {
                    if let Some(removed) = self.frames.remove(&display_id) {
                        evicted.push(removed.image);
                    }
                    self.last_notice =
                        Some(t("Virtual display ended.", "虚拟显示器已关闭。").to_owned());
                }
                Err(err) => {
                    self.last_error = Some(err.message);
                }
            },
            UiAction::ApproveInputQueue {
                approval,
                reviewed_ids,
            } => {
                if core.allow_input_queue_reviewed(approval, &reviewed_ids) {
                    self.last_notice =
                        Some(t("Input request approved.", "已批准输入请求。").to_owned());
                } else {
                    self.last_error = Some(
                        t(
                            "Pending requests changed before confirmation; review the updated queue.",
                            "确认前队列已更新，请重新核对所有待审批请求。",
                        )
                        .to_owned(),
                    );
                }
            }
            UiAction::DeclineInputQueue {
                approval,
                reviewed_ids,
            } => {
                if core.decline_input_queue_reviewed(approval, &reviewed_ids) {
                    self.last_notice =
                        Some(t("Input request declined.", "已拒绝输入请求。").to_owned());
                } else {
                    self.last_error = Some(
                        t(
                            "Pending requests changed before declining; review the updated queue.",
                            "拒绝前队列已更新，请重新核对所有待审批请求。",
                        )
                        .to_owned(),
                    );
                }
            }
            UiAction::InterruptInputQueue => {
                core.notify_user_input();
                self.last_notice =
                    Some(t("Active input loan interrupted.", "已中断当前输入借用。").to_owned());
            }
            UiAction::SetAutonomyMode(mode) => self.apply_autonomy_mode(core, mode),
            UiAction::RequestYoloConfirm => {
                if self.snapshot.queue.mode != Mode::Yolo {
                    self.confirming_yolo = true;
                }
            }
            UiAction::CancelYoloConfirm => {
                self.confirming_yolo = false;
            }
            UiAction::ConfirmYolo => self.apply_autonomy_mode(core, Mode::Yolo),
            UiAction::StopAutonomy => self.apply_stop_autonomy(core),
            UiAction::DismissNotice => {}
        }
        evicted.extend(self.sync(core));
        evicted
    }

    fn apply_autonomy_mode(&mut self, core: &WindowsCore, mode: Mode) {
        self.confirming_yolo = false;
        match core.set_autonomy_mode(mode) {
            Ok(saved) => {
                self.last_notice = Some(autonomy_mode_saved_notice(saved));
            }
            Err(err) => {
                self.last_error = Some(err.message);
            }
        }
    }

    fn apply_stop_autonomy(&mut self, core: &WindowsCore) {
        self.confirming_yolo = false;
        match core.stop_autonomy() {
            Ok(()) => {
                self.last_notice = Some(
                    t(
                        "Autonomy stopped and reset to Ask.",
                        "自动模式已停止并恢复为询问模式。",
                    )
                    .to_owned(),
                );
            }
            Err(err) => {
                self.last_error = Some(err.message);
            }
        }
    }

    /// Build the ordered readiness checklist shown on the Setup & Diagnostics tab.
    pub fn diagnostic_checks(&self) -> Vec<DiagnosticCheck> {
        let diag = &self.snapshot.diagnostics;
        let driver_detail = if diag.sudovda_available {
            match diag.sudovda_protocol {
                Some(ver) => format!("protocol v{}.{}", ver.major, ver.minor),
                None => t("Driver ready", "驱动就绪").to_owned(),
            }
        } else {
            diag.sudovda_error.clone().unwrap_or_else(|| {
                t(
                    "Install SudoVDA (run apps/windows/scripts/install-sudovda.ps1 as Administrator)",
                    "请以管理员身份运行 apps/windows/scripts/install-sudovda.ps1 安装 SudoVDA 驱动",
                )
                .to_owned()
            })
        };
        let capture_detail = if diag.capture.wgc_supported {
            t(
                "Windows Graphics Capture + Direct3D11 ready",
                "Windows Graphics Capture 与 Direct3D11 就绪",
            )
            .to_owned()
        } else {
            t(
                "WGC capture unavailable on this host",
                "当前主机不支持 WGC 捕获",
            )
            .to_owned()
        };
        let pipe_detail = if diag.pipe_endpoint.is_empty() {
            t(
                "Named Pipe inactive on non-Windows host",
                "非 Windows 主机未启用命名管道",
            )
            .to_owned()
        } else {
            diag.pipe_endpoint.clone()
        };
        let watchdog_ok = diag.watchdog_error.is_none();
        let watchdog_detail = diag
            .watchdog_error
            .clone()
            .unwrap_or_else(|| t("Healthy", "正常").to_owned());

        vec![
            DiagnosticCheck {
                label: t("SudoVDA Virtual Display Driver", "SudoVDA 虚拟显示器驱动").to_owned(),
                ok: diag.sudovda_available,
                detail: driver_detail,
            },
            DiagnosticCheck {
                label: t(
                    "Windows Graphics Capture (WGC)",
                    "Windows Graphics Capture 捕获",
                )
                .to_owned(),
                ok: diag.capture.wgc_supported,
                detail: capture_detail,
            },
            DiagnosticCheck {
                label: t("Named Pipe Control Endpoint", "命名管道控制端点").to_owned(),
                ok: !diag.pipe_endpoint.is_empty(),
                detail: pipe_detail,
            },
            DiagnosticCheck {
                label: t("Watchdog & Cleanup", "看门狗与资源清理").to_owned(),
                ok: watchdog_ok,
                detail: watchdog_detail,
            },
        ]
    }

    /// Snapshot reference to the Input Queue state.
    pub fn queue(&self) -> &QueueUiSnapshot {
        &self.snapshot.queue
    }
}

/// Localized label for an [`Mode`] value.
pub fn autonomy_mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t("Ask", "询问"),
        Mode::Auto => t("Auto", "自动"),
        Mode::Yolo => "YOLO",
    }
}

/// Concise explanation line for the currently selected [`Mode`].
pub fn autonomy_mode_description(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t(
            "Agents ask before borrowing your foreground mouse or keyboard.",
            "Agent 借用前台鼠标或键盘前需先征得您的确认。",
        ),
        Mode::Auto => t(
            "Agents run foreground loans only while your mouse and keyboard are idle. Move either to interrupt.",
            "仅在您的键鼠空闲时执行前台输入借用；一有操作立即中断。",
        ),
        Mode::Yolo => t(
            "Agents run foreground loans immediately until you switch modes or click Stop. Protected apps and UAC stay gated.",
            "立即执行前台输入借用，直到您切换模式或点击停止；受保护应用和 UAC 窗口仍保持拦截。",
        ),
    }
}

/// Grammatically accurate active display count summary.
pub fn active_displays_summary(count: usize) -> String {
    match count {
        0 => t("No active virtual displays", "当前无运行中的虚拟显示器").to_owned(),
        1 => t("1 virtual display active", "当前 1 个虚拟显示器运行中").to_owned(),
        n => tf!("{n} virtual displays active", "当前 {n} 个虚拟显示器运行中"),
    }
}

/// Grammatically accurate window count badge text.
pub fn window_count_label(count: usize) -> String {
    match count {
        1 => t("1 window", "1 个窗口").to_owned(),
        n => tf!("{n} windows", "{n} 个窗口"),
    }
}

fn autonomy_mode_saved_notice(mode: Mode) -> String {
    match mode {
        Mode::Ask => t(
            "Autonomy Mode set to Ask (sealed).",
            "自动模式已设为“询问”（已加密保存）。",
        )
        .to_owned(),
        Mode::Auto => t(
            "Autonomy Mode set to Auto (sealed).",
            "自动模式已设为“自动”（已加密保存）。",
        )
        .to_owned(),
        Mode::Yolo => t(
            "Autonomy Mode set to YOLO (sealed). Press Stop anytime to return to Ask.",
            "自动模式已设为“全自动 (YOLO)”（已加密保存）。随时点击“停止”可恢复询问模式。",
        )
        .to_owned(),
    }
}
