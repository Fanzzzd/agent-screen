//! `StatusNotifierItem` (`ksni`) system tray integration for Linux desktops.
//!
//! Registers cleanly on KDE Plasma, wlroots bars (Waybar/SwayNC), and GNOME with
//! `AppIndicator`, and returns an error cleanly without panicking when
//! `org.kde.StatusNotifierWatcher` is absent (vanilla GNOME).

use agent_screen_model::model::DisplayId;
use ksni::menu::{MenuItem, StandardItem};
use ksni::{Icon, Tray, TrayMethods as _};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

/// Snapshot of one active Agent Display rendered in the tray menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrayDisplayItem {
    pub id: DisplayId,
    pub label: String,
    pub in_takeover: bool,
    pub help_requested: bool,
}

/// Localized menu copy provided by the UI layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrayLabels {
    pub no_displays: &'static str,
    pub help_requested: &'static str,
    pub takeover: &'static str,
    pub working: &'static str,
    pub open_viewer: &'static str,
    pub let_agent_continue: &'static str,
    pub take_over: &'static str,
    pub end_display: &'static str,
    pub quit: &'static str,
}

impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            no_displays: "No active Agent Displays",
            help_requested: "Help Requested",
            takeover: "Takeover",
            working: "Working",
            open_viewer: "Open Viewer",
            let_agent_continue: "Let Agent Continue",
            take_over: "Take Over",
            end_display: "End Display",
            quit: "Quit Agent Screen",
        }
    }
}

/// Complete tray state pushed from the UI coordinator whenever displays change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TraySnapshot {
    pub displays: Vec<TrayDisplayItem>,
    pub active_display: Option<DisplayId>,
    pub labels: TrayLabels,
}

/// User actions emitted by the system tray icon or menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayAction {
    OpenViewer(Option<DisplayId>),
    ToggleTakeover(DisplayId),
    EndDisplay(DisplayId),
    Quit,
}

/// Live handle to a spawned `ksni` `StatusNotifierItem` service.
pub(crate) struct TrayHandle {
    handle: ksni::Handle<AgentScreenTray>,
}

impl TrayHandle {
    /// Spawn the `StatusNotifierItem` on the host session D-Bus.
    pub(crate) async fn spawn(
        initial: TraySnapshot,
        tx: UnboundedSender<TrayAction>,
    ) -> anyhow::Result<Self> {
        let tray = AgentScreenTray {
            snapshot: initial,
            tx,
            icon_normal: Arc::from(build_icon(false)),
            icon_attention: Arc::from(build_icon(true)),
        };
        let handle = tray
            .spawn()
            .await
            .map_err(|err| anyhow::anyhow!("StatusNotifierItem unavailable: {err}"))?;
        Ok(Self { handle })
    }

    /// Push an updated display list to the tray icon and menu.
    pub(crate) async fn update(&self, snapshot: TraySnapshot) {
        self.handle
            .update(move |tray| {
                tray.snapshot = snapshot;
            })
            .await;
    }

    /// Remove the tray icon on shutdown.
    pub(crate) async fn shutdown(&self) {
        self.handle.shutdown().await;
    }
}

struct AgentScreenTray {
    snapshot: TraySnapshot,
    tx: UnboundedSender<TrayAction>,
    icon_normal: Arc<[Icon]>,
    icon_attention: Arc<[Icon]>,
}

impl AgentScreenTray {
    fn needs_attention(&self) -> bool {
        self.snapshot
            .displays
            .iter()
            .any(|d| d.help_requested || d.in_takeover)
    }

    fn target_display(&self) -> Option<&TrayDisplayItem> {
        self.snapshot
            .active_display
            .and_then(|id| self.snapshot.displays.iter().find(|d| d.id == id))
            .or_else(|| self.snapshot.displays.first())
    }
}

impl Tray for AgentScreenTray {
    fn id(&self) -> String {
        "agent-screen".into()
    }

    fn title(&self) -> String {
        let count = self.snapshot.displays.len();
        if count == 0 {
            "Agent Screen".into()
        } else {
            format!("Agent Screen ({count})")
        }
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        if self.needs_attention() {
            self.icon_attention.to_vec()
        } else {
            self.icon_normal.to_vec()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let target = self.target_display().map(|d| d.id);
        self.tx.send(TrayAction::OpenViewer(target)).ok();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let labels = &self.snapshot.labels;
        let mut items: Vec<MenuItem<Self>> = Vec::new();
        if self.snapshot.displays.is_empty() {
            items.push(MenuItem::Standard(StandardItem {
                label: labels.no_displays.into(),
                enabled: false,
                ..Default::default()
            }));
        } else {
            for disp in &self.snapshot.displays {
                let id = disp.id;
                let suffix = if disp.help_requested {
                    labels.help_requested
                } else if disp.in_takeover {
                    labels.takeover
                } else {
                    labels.working
                };
                items.push(MenuItem::Standard(StandardItem {
                    label: format!("{} - {suffix}", disp.label),
                    activate: Box::new(move |tray: &mut Self| {
                        tray.tx.send(TrayAction::OpenViewer(Some(id))).ok();
                    }),
                    ..Default::default()
                }));
            }
        }

        items.push(MenuItem::Separator);

        items.push(MenuItem::Standard(StandardItem {
            label: labels.open_viewer.into(),
            activate: Box::new(|tray: &mut Self| {
                let target = tray.target_display().map(|d| d.id);
                tray.tx.send(TrayAction::OpenViewer(target)).ok();
            }),
            ..Default::default()
        }));

        if let Some(target) = self.target_display() {
            let id = target.id;
            let action_label = if target.in_takeover {
                labels.let_agent_continue
            } else {
                labels.take_over
            };
            items.push(MenuItem::Standard(StandardItem {
                label: format!("{action_label} ({})", target.label),
                activate: Box::new(move |tray: &mut Self| {
                    tray.tx.send(TrayAction::ToggleTakeover(id)).ok();
                }),
                ..Default::default()
            }));
            items.push(MenuItem::Standard(StandardItem {
                label: format!("{} ({})", labels.end_display, target.label),
                activate: Box::new(move |tray: &mut Self| {
                    tray.tx.send(TrayAction::EndDisplay(id)).ok();
                }),
                ..Default::default()
            }));
        }

        items.push(MenuItem::Separator);
        items.push(MenuItem::Standard(StandardItem {
            label: labels.quit.into(),
            activate: Box::new(|tray: &mut Self| {
                tray.tx.send(TrayAction::Quit).ok();
            }),
            ..Default::default()
        }));
        items
    }
}

/// Generate a crisp 22x22 ARGB32 network-byte-order monitor icon (amber dot when attention needed).
fn build_icon(attention: bool) -> Vec<Icon> {
    const SIZE: usize = 22;
    let mut data = vec![0_u8; SIZE * SIZE * 4];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let idx = (y * SIZE + x) * 4;
            let in_bezel = (2..20).contains(&x) && (3..16).contains(&y);
            let in_screen = (4..18).contains(&x) && (5..14).contains(&y);
            let in_stand = ((9..13).contains(&x) && (16..18).contains(&y))
                || ((6..16).contains(&x) && (18..20).contains(&y));
            let in_dot = attention && (15..20).contains(&x) && (2..7).contains(&y);
            let argb = if in_dot {
                [0xff, 0xff, 0x9f, 0x0a]
            } else if in_screen {
                [0xff, 0x0a, 0x84, 0xff]
            } else if in_bezel || in_stand {
                [0xff, 0xf2, 0xf2, 0xf7]
            } else {
                [0x00, 0x00, 0x00, 0x00]
            };
            data[idx..idx + 4].copy_from_slice(&argb);
        }
    }
    vec![Icon {
        width: 22,
        height: 22,
        data,
    }]
}
