//! Size the desktop panel at page transitions. Manual resizes last until the next page.
use super::app::to_px;
use super::state::{UiTab, WindowsUiState};
use crate::win::window_placement::{
    WindowRect, WorkArea, compute_main_window_rect, compute_popup_rect, primary_work_area,
};
use agent_screen_ui::{Keyboard as _, desktop, viewer};
use gpui::{Bounds, StatefulInteractiveElement, Window, point, size};

pub(super) fn hide_button(theme: &agent_screen_ui::Theme) -> gpui::Stateful<gpui::Div> {
    viewer::circle(
        "hide-panel",
        "icons/close.svg",
        crate::i18n::t("Hide to tray", "收起到托盘"),
        theme,
    )
    .focusable_button(theme)
    .on_click(|_, window, _| window.remove_window())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Panel {
    Settings,
    Empty,
    Peek { count: usize, alerts: bool },
    Viewer { width: u32, height: u32 },
}

impl Panel {
    pub(super) fn initial(tab: UiTab) -> Self {
        match tab {
            UiTab::Peek => Self::Empty,
            _ => Self::Settings,
        }
    }
    pub(super) fn current(state: &WindowsUiState, alerts: bool) -> Self {
        match state.tab {
            UiTab::Approvals | UiTab::Setup => Self::Settings,
            UiTab::Viewer => state
                .active_display()
                .map_or(Self::Empty, |d| Self::Viewer {
                    width: d.width,
                    height: d.height,
                }),
            UiTab::Peek if state.snapshot.displays.is_empty() => Self::Empty,
            UiTab::Peek => Self::Peek {
                count: state.snapshot.displays.len(),
                alerts,
            },
        }
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Logical panel sizes use integral GPUI metrics and fit the monitor work area"
    )]
    pub(super) fn rect(self, work: Option<WorkArea>) -> WindowRect {
        let mut rect = compute_main_window_rect(work);
        match self {
            Self::Settings => rect,
            Self::Empty => compute_popup_rect(work, rect.width.min(390), rect.height.min(284)),
            Self::Peek { count, alerts } => {
                let (width, height) = desktop::peek_size(count, f32::from(to_px(rect.width)));
                let width = (width as i32).max(if alerts { 404 } else { 0 });
                let height = height as i32 + if alerts { 114 } else { 0 };
                compute_popup_rect(work, width.min(rect.width), height.min(rect.height))
            }
            Self::Viewer { width, height } => {
                let w = f64::from(width.max(1));
                let h = f64::from(height.max(1));
                let insets = (viewer::INSET * 2.) as i32;
                let chrome = (viewer::HEADER + viewer::INSET) as i32;
                let scale = (f64::from((rect.width - insets).max(1)) / w)
                    .min(f64::from((rect.height - chrome).max(1)) / h);
                let fit_w = ((w * scale).round() as i32 + insets)
                    .max(620)
                    .min(rect.width);
                let fit_h = ((h * scale).round() as i32 + chrome)
                    .max(300)
                    .min(rect.height);
                rect.x += (rect.width - fit_w) / 2;
                rect.y += (rect.height - fit_h) / 2;
                rect.width = fit_w;
                rect.height = fit_h;
                rect
            }
        }
    }
    pub(super) fn apply(self, window: &mut Window) {
        if window.is_maximized() {
            return;
        }
        let rect = self.rect(primary_work_area());
        window.set_bounds(
            Bounds::new(
                point(to_px(rect.x), to_px(rect.y)),
                size(to_px(rect.width), to_px(rect.height)),
            ),
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peek_hugs_the_tray_and_viewer_fits_the_picture() {
        let area = Some(WorkArea {
            left: 0,
            top: 0,
            right: 800,
            bottom: 552,
        });
        let peek = Panel::Peek {
            count: 1,
            alerts: false,
        }
        .rect(area);
        assert!(peek.width < 300 && peek.height < 210);
        assert_eq!(peek.x + peek.width, 784);
        assert_eq!(peek.y + peek.height, 536);
        let viewer = Panel::Viewer {
            width: 1280,
            height: 800,
        }
        .rect(area);
        assert!(((viewer.width - 16) * 5 - (viewer.height - 60) * 8).abs() <= 4);
    }
}
