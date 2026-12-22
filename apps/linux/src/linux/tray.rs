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
    SetTakeover(DisplayId, bool),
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
        png: &[u8],
    ) -> anyhow::Result<Self> {
        let source =
            image::load_from_memory_with_format(png, image::ImageFormat::Png)?.into_rgba8();
        let tray = AgentScreenTray {
            snapshot: initial,
            tx,
            icon_normal: Arc::from(build_icon(&source, false)),
            icon_attention: Arc::from(build_icon(&source, true)),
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
        self.tx.send(TrayAction::OpenViewer(None)).ok();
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
            let active = !target.in_takeover;
            let action_label = if target.in_takeover {
                labels.let_agent_continue
            } else {
                labels.take_over
            };
            items.push(MenuItem::Standard(StandardItem {
                label: format!("{action_label} ({})", target.label),
                activate: Box::new(move |tray: &mut Self| {
                    tray.tx.send(TrayAction::SetTakeover(id, active)).ok();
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

fn build_icon(source: &image::RgbaImage, attention: bool) -> Vec<Icon> {
    [16_u32, 22, 32, 48]
        .into_iter()
        .map(|size| {
            let mut pixels =
                image::imageops::resize(source, size, size, image::imageops::FilterType::Lanczos3);
            for (x, y, pixel) in pixels.enumerate_pixels_mut() {
                // StatusNotifierItem requires ARGB in network byte order.
                pixel.0.rotate_right(1);
                if attention
                    && x.abs_diff(3 * size / 4).pow(2) + y.abs_diff(size / 4).pow(2)
                        <= (size / 6).pow(2)
                {
                    pixel.0 = [0xff, 0xff, 0x9f, 0x0a];
                }
            }
            Icon {
                width: size.cast_signed(),
                height: size.cast_signed(),
                data: pixels.into_raw(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_uses_argb_at_each_size_and_badges_only_when_needed() {
        let source = image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]));
        let normal = build_icon(&source, false);
        let attention = build_icon(&source, true);
        for ((icon, badge), size) in normal.iter().zip(&attention).zip([16_i32, 22, 32, 48]) {
            assert_eq!((icon.width, icon.height), (size, size));
            assert_eq!(icon.data.len(), (size * size * 4).cast_unsigned() as usize);
            assert!(
                icon.data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| *p == [255, 1, 2, 3])
            );
            assert_eq!(icon.data[..4], badge.data[..4]);
            assert_ne!(icon.data, badge.data);
        }
    }
}
