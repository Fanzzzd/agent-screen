//! GPUI 0.3 application runner for Windows: main shell window, floating
//! non-activating Input Queue approval popup, Win32 system tray integration,
//! and background WGC frame refresh loop.

use super::components::ApprovalPopupView;
use super::state::{UiAction, UiTab, render_image_from_bgra};
use super::views::WindowsShellView;
use crate::core::WindowsCore;
use crate::i18n::t;
use crate::win::window_style::{PopupStyleError, SystemTrayHandle, TrayEvent, TrayLabels};
use gpui::{
    App, AppContext, AsyncApp, Bounds, RenderImage, TitlebarOptions, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, point, px, size,
};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const UI_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Run the GPUI 0.3 desktop shell on the main thread until the user quits or
/// `shutdown` is cancelled.
pub fn run_desktop_app(core: Arc<WindowsCore>, shutdown: CancellationToken, initial_tab: UiTab) {
    let tray = match SystemTrayHandle::start(&tray_labels()) {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::warn!(%err, "windows ui: system tray unavailable; continuing with main window");
            None
        }
    };

    let platform = gpui_platform::current_platform(false);
    let app = gpui::Application::with_platform(platform);
    let shutdown_on_exit = shutdown.clone();
    app.run(move |cx: &mut App| {
        let core_bg = Arc::clone(&core);
        let shutdown_bg = shutdown.clone();
        cx.spawn(async move |cx: &mut AsyncApp| {
            let main_handle = open_main_window(Arc::clone(&core_bg), initial_tab, cx).await;
            run_ui_sync_loop(core_bg, main_handle, tray, shutdown_bg, cx).await;
        })
        .detach();
    });
    shutdown_on_exit.cancel();
}

fn tray_labels() -> TrayLabels {
    TrayLabels {
        tooltip: t(
            "Agent Screen · Windows Beta",
            "Agent Screen · Windows 测试版",
        )
        .to_owned(),
        show_panel: t("Show Agent Screen", "打开 Agent Screen").to_owned(),
        setup_diagnostics: t("Setup & Diagnostics", "设置与诊断").to_owned(),
        stop_autonomy: t("Stop Autonomy", "停止自动模式").to_owned(),
        quit: t("Quit", "退出").to_owned(),
    }
}

async fn open_main_window(
    core: Arc<WindowsCore>,
    initial_tab: UiTab,
    cx: &mut AsyncApp,
) -> Option<WindowHandle<WindowsShellView>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(120.), px(90.)),
            size(px(960.), px(640.)),
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(
                t(
                    "Agent Screen · Windows Beta",
                    "Agent Screen · Windows 测试版",
                )
                .into(),
            ),
            ..Default::default()
        }),
        focus: true,
        show: true,
        ..Default::default()
    };
    match cx
        .open_window(options, move |_window, cx| {
            cx.new(|_cx| WindowsShellView::new(core, initial_tab))
        })
        .await
    {
        Ok(handle) => Some(handle),
        Err(err) => {
            tracing::error!(%err, "windows ui: failed to open main window");
            None
        }
    }
}

async fn open_approval_popup(
    core: Arc<WindowsCore>,
    cx: &mut AsyncApp,
) -> Option<WindowHandle<ApprovalPopupView>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(40.), px(40.)),
            size(px(400.), px(320.)),
        ))),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: true,
        is_movable: true,
        ..Default::default()
    };
    let styled_ok = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let styled_flag = Arc::clone(&styled_ok);
    match cx
        .open_window(options, move |window, cx| {
            if let Err(err) = apply_win_no_activate(window) {
                tracing::error!(
                    %err,
                    "windows ui: suppressing approval popup because WS_EX_NOACTIVATE could not be enforced"
                );
                styled_flag.store(false, std::sync::atomic::Ordering::Release);
                window.remove_window();
            }
            cx.new(|_cx| ApprovalPopupView::new(core))
        })
        .await
    {
        Ok(handle) => {
            if styled_ok.load(std::sync::atomic::Ordering::Acquire) {
                Some(handle)
            } else {
                None
            }
        }
        Err(err) => {
            tracing::warn!(%err, "windows ui: failed to open non-activating approval popup");
            None
        }
    }
}

#[cfg(windows)]
fn apply_win_no_activate(window: &gpui::Window) -> Result<(), PopupStyleError> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|err| PopupStyleError::Platform(err.to_string()))?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return Err(PopupStyleError::InvalidHandle);
    };
    crate::win::window_style::apply_no_activate_style(win32.hwnd.get())
}

#[cfg(not(windows))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the Windows signature returning Result<(), PopupStyleError>"
)]
fn apply_win_no_activate(_window: &gpui::Window) -> Result<(), PopupStyleError> {
    Ok(())
}

async fn handle_tray_events(
    core: &Arc<WindowsCore>,
    main_handle: &mut Option<WindowHandle<WindowsShellView>>,
    tray: Option<&SystemTrayHandle>,
    shutdown: &CancellationToken,
    cx: &mut AsyncApp,
) -> bool {
    let Some(tray_handle) = tray else {
        return false;
    };
    for event in tray_handle.drain_events() {
        match event {
            TrayEvent::TogglePanel => {
                let activated = main_handle.as_ref().is_some_and(|handle| {
                    cx.update(|cx| {
                        handle
                            .update(cx, |_, window, _| window.activate_window())
                            .is_ok()
                    })
                });
                if !activated {
                    *main_handle = open_main_window(Arc::clone(core), UiTab::Peek, cx).await;
                }
            }
            TrayEvent::OpenSetup => {
                let activated = main_handle.as_ref().is_some_and(|handle| {
                    cx.update(|cx| {
                        handle
                            .update(cx, |view, window, cx| {
                                view.trigger(UiAction::SelectTab(UiTab::Setup), cx);
                                window.activate_window();
                            })
                            .is_ok()
                    })
                });
                if !activated {
                    *main_handle = open_main_window(Arc::clone(core), UiTab::Setup, cx).await;
                }
            }
            TrayEvent::StopAutonomy => {
                let handled = main_handle.as_ref().is_some_and(|handle| {
                    cx.update(|cx| {
                        handle
                            .update(cx, |view, _, cx| {
                                view.trigger(UiAction::StopAutonomy, cx);
                            })
                            .is_ok()
                    })
                });
                if !handled && let Err(err) = core.stop_autonomy() {
                    tracing::error!(%err, "windows ui: tray Stop Autonomy persistence error");
                }
            }
            TrayEvent::Quit => {
                shutdown.cancel();
                cx.update(|cx| cx.quit());
                return true;
            }
        }
    }
    false
}

async fn run_ui_sync_loop(
    core: Arc<WindowsCore>,
    mut main_handle: Option<WindowHandle<WindowsShellView>>,
    tray: Option<SystemTrayHandle>,
    shutdown: CancellationToken,
    cx: &mut AsyncApp,
) {
    let mut approval_popup: Option<WindowHandle<ApprovalPopupView>> = None;
    let mut tick_count: u64 = 0;

    loop {
        if shutdown.is_cancelled() {
            cx.update(|cx| cx.quit());
            break;
        }
        if handle_tray_events(&core, &mut main_handle, tray.as_ref(), &shutdown, cx).await {
            break;
        }

        let mut frame_targets = Vec::new();
        let mut need_open_popup = false;
        cx.update(|cx| {
            if let Some(handle) = main_handle.as_ref()
                && let Ok(targets) = handle.update(cx, |view, _, cx| {
                    view.sync_from_core(cx);
                    view.visible_frame_targets()
                })
            {
                frame_targets = targets;
            }

            let has_pending = !core.ui_snapshot().queue.pending.is_empty();
            if has_pending {
                if let Some(popup) = approval_popup.as_ref() {
                    if popup
                        .update(cx, |view, _, cx| view.sync_from_core(cx))
                        .is_err()
                    {
                        approval_popup = None;
                        need_open_popup = true;
                    }
                } else {
                    need_open_popup = true;
                }
            } else if let Some(popup) = approval_popup.take() {
                popup.update(cx, |_, window, _| window.remove_window()).ok();
            }
        });
        if need_open_popup {
            approval_popup = open_approval_popup(Arc::clone(&core), cx).await;
        }

        // Refresh live WGC thumbnails every other tick (~500ms) off the UI thread.
        tick_count = tick_count.wrapping_add(1);
        if tick_count.is_multiple_of(2) && !frame_targets.is_empty() {
            let core_cap = Arc::clone(&core);
            let captured: Vec<(u64, u32, u32, Arc<RenderImage>)> = cx
                .background_executor()
                .spawn(async move {
                    let mut out = Vec::new();
                    for display_id in frame_targets {
                        if let Ok(frame) = core_cap.capture_display_frame(display_id)
                            && let Some(image) =
                                render_image_from_bgra(frame.width, frame.height, frame.bgra)
                        {
                            out.push((display_id, frame.width, frame.height, image));
                        }
                    }
                    out
                })
                .await;
            if !captured.is_empty() {
                cx.update(|cx| {
                    let applied = main_handle.as_ref().is_some_and(|handle| {
                        handle
                            .update(cx, |view, _, cx| {
                                for (display_id, width, height, image) in captured.iter().cloned() {
                                    view.apply_frame(display_id, width, height, image, cx);
                                }
                            })
                            .is_ok()
                    });
                    if !applied {
                        for (_, _, _, image) in captured {
                            cx.drop_image(image, None);
                        }
                    }
                });
            }
        }

        cx.background_executor().timer(UI_POLL_INTERVAL).await;
    }
}
