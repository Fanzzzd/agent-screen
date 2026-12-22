//! Linux GPUI 0.3 desktop shell coordinator: manages the `ksni` system tray,
//! non-focus-stealing `zwlr_layer_shell_v1` Peek overlay (with GNOME notification
//! fallback), and interactive Desktop Viewer window.

#[cfg(target_os = "linux")]
mod i18n;
#[cfg(target_os = "linux")]
mod overlay;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod portal;
#[cfg(target_os = "linux")]
mod viewer;

#[cfg(target_os = "linux")]
use self::i18n::t;
#[cfg(target_os = "linux")]
use self::overlay::{PeekOverlay, open_layer_shell_overlay};
#[cfg(target_os = "linux")]
use self::viewer::Viewer;
#[cfg(target_os = "linux")]
use crate::core::Core;
#[cfg(target_os = "linux")]
use crate::core::ui_api::UiDisplaySnapshot;
#[cfg(target_os = "linux")]
use crate::linux::notify;
#[cfg(target_os = "linux")]
use crate::linux::tray::{TrayAction, TrayDisplayItem, TrayHandle, TrayLabels, TraySnapshot};
#[cfg(target_os = "linux")]
use agent_screen_model::model::DisplayId;
#[cfg(target_os = "linux")]
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, px, size,
};
#[cfg(target_os = "linux")]
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(target_os = "linux")]
use tokio::sync::mpsc;
#[cfg(target_os = "linux")]
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "linux")]
const VIEWER_WIDTH: f32 = 1040.0;
#[cfg(target_os = "linux")]
const VIEWER_HEIGHT: f32 = 680.0;
#[cfg(target_os = "linux")]
const TRAY_RPC_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const WINDOW_CLOSE_SETTLE: Duration = Duration::from_millis(50);
#[cfg(target_os = "linux")]
const GPU_TEARDOWN_WAIT_MAX: Duration = Duration::from_millis(1000);
#[cfg(target_os = "linux")]
const GPU_TEARDOWN_POLL: Duration = Duration::from_millis(10);

/// Startup behavior options for the Linux desktop shell.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DesktopOptions {
    pub open_viewer_on_start: bool,
    pub smoke_exit_after_ms: Option<u64>,
}

#[cfg(target_os = "linux")]
enum UiEvent {
    DisplaysChanged,
    Present,
    OpenViewer(Option<DisplayId>),
    Quit,
}

#[cfg(target_os = "linux")]
struct ShellState {
    core: Arc<Core>,
    rt: tokio::runtime::Handle,
    viewer: Option<WindowHandle<Viewer>>,
    overlay: Option<WindowHandle<PeekOverlay>>,
    layer_shell_supported: bool,
    open_viewer_tx: mpsc::UnboundedSender<Option<DisplayId>>,
}

#[cfg(target_os = "linux")]
impl ShellState {
    async fn open_or_focus_viewer(&mut self, display_id: Option<DisplayId>, cx: &mut AsyncApp) {
        if let Some(handle) = self.viewer {
            let updated = cx.update(|cx| {
                handle.update(cx, |view, window, cx| {
                    if display_id.is_some() {
                        view.select_display(display_id, window, cx);
                    }
                    window.activate_window();
                })
            });
            if updated.is_ok() {
                return;
            }
            self.viewer = None;
        }
        let core = self.core.clone();
        let rt = self.rt.clone();
        let open_task = cx.update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(VIEWER_WIDTH), px(VIEWER_HEIGHT)),
                    cx,
                ))),
                titlebar: Some(TitlebarOptions {
                    title: Some(agent_screen_ui::APP_NAME.into()),
                    ..Default::default()
                }),
                focus: true,
                show: true,
                kind: WindowKind::Normal,
                is_movable: true,
                is_resizable: true,
                is_minimizable: true,
                window_decorations: Some(gpui::WindowDecorations::Client),
                app_id: Some("agent-screen".into()),
                icon: image::load_from_memory(agent_screen_ui::APP_ICON)
                    .ok()
                    .and_then(|source| gpui::BgraImage::from_rgba(source.into_rgba8()).ok())
                    .map(Arc::new),
                ..Default::default()
            };
            cx.open_window(options, move |window, cx| {
                cx.new(|cx| Viewer::new(core, rt, display_id, window, cx))
            })
        });
        match open_task.await {
            Ok(handle) => {
                self.viewer = Some(handle);
            }
            Err(err) => {
                tracing::error!("failed to open Linux Desktop Viewer: {err}");
            }
        }
    }

    async fn sync_displays(&mut self, cx: &mut AsyncApp) {
        let displays = self.core.ui_snapshots();

        let should_open_overlay = cx.update(|cx| {
            let mut viewer_active = false;
            if let Some(handle) = self.viewer {
                let ok = handle.update(cx, |view, window, cx| {
                    view.sync_displays(displays.clone(), window, cx);
                    viewer_active = window.is_window_active();
                });
                if ok.is_err() {
                    self.viewer = None;
                }
            }

            if displays.is_empty() || viewer_active {
                if let Some(handle) = self.overlay.take() {
                    handle
                        .update(cx, |_, window, _| window.remove_window())
                        .ok();
                }
                return None;
            }

            if !self.layer_shell_supported {
                return None;
            }

            if let Some(handle) = self.overlay {
                let ok = handle.update(cx, |overlay, _window, cx| {
                    overlay.update_displays(displays.clone(), cx);
                });
                if ok.is_ok() {
                    return None;
                }
                self.overlay = None;
            }

            Some(open_layer_shell_overlay(
                displays,
                self.open_viewer_tx.clone(),
                cx,
            ))
        });

        if let Some(task) = should_open_overlay {
            match task.await {
                Ok(handle) => {
                    tracing::info!("zwlr_layer_shell_v1 Peek overlay opened");
                    self.overlay = Some(handle);
                }
                Err(err) => {
                    tracing::info!(
                        "zwlr_layer_shell_v1 unavailable ({err}); falling back to tray and desktop notifications without passive focus-stealing windows"
                    );
                    self.layer_shell_supported = false;
                }
            }
        }
    }

    async fn shutdown(&mut self, cx: &mut AsyncApp) {
        cx.update(|cx| {
            if let Some(handle) = self.viewer.take() {
                handle
                    .update(cx, |view, window, _| {
                        view.prepare_close();
                        window.remove_window();
                    })
                    .ok();
            }
            if let Some(handle) = self.overlay.take() {
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            }
            // Close any remaining GPUI windows before quitting so no
            // WaylandWindow outlives WaylandConnection when App drops.
            for window in cx.windows() {
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            }
        });
        // Let GPUI's foreground executor run WaylandWindow::drop's deferred
        // `close()` tasks and flush Wayland destroy requests before stopping
        // the event loop.
        cx.background_executor().timer(WINDOW_CLOSE_SETTLE).await;
        cx.update(|cx| cx.quit());
    }
}

/// Check whether a host desktop display server (`WAYLAND_DISPLAY` or `DISPLAY`) is available.
#[cfg(target_os = "linux")]
pub(crate) fn has_host_display() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
}

/// Run the GPUI 0.3 Linux desktop shell on the main thread until shutdown.
#[cfg(target_os = "linux")]
pub(crate) fn run_desktop(
    core: Arc<Core>,
    rt: &tokio::runtime::Handle,
    shutdown: &CancellationToken,
    opts: DesktopOptions,
) {
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel::<UiEvent>();
    let (open_viewer_tx, open_viewer_rx) = mpsc::unbounded_channel::<Option<DisplayId>>();

    spawn_bridge(core.clone(), rt, shutdown.clone(), ui_tx, open_viewer_rx);

    if let Some(exit_ms) = opts.smoke_exit_after_ms {
        let smoke_shutdown = shutdown.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(exit_ms)).await;
            smoke_shutdown.cancel();
        });
    }

    let rt_handle = rt.clone();
    let app = gpui_platform::application()
        .with_assets(agent_screen_ui::Assets)
        .with_quit_mode(QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        // Pinned GPUI treats WindowKind::LayerShell as a managed window on X11,
        // so only enable the passive Peek overlay when running on Wayland.
        let layer_shell_supported = cx.compositor_name() == "Wayland";
        if !layer_shell_supported {
            tracing::info!(
                "host compositor is {} (not Wayland); disabling Peek overlay to prevent focus theft",
                cx.compositor_name()
            );
        }
        let mut shell = ShellState {
            core: core.clone(),
            rt: rt_handle,
            viewer: None,
            overlay: None,
            layer_shell_supported,
            open_viewer_tx,
        };
        cx.spawn(async move |cx| {
            if opts.open_viewer_on_start {
                shell.open_or_focus_viewer(None, cx).await;
            }
            shell.sync_displays(cx).await;
            while let Some(event) = ui_rx.recv().await {
                match event {
                    UiEvent::DisplaysChanged => {
                        shell.sync_displays(cx).await;
                    }
                    UiEvent::Present => {
                        shell.open_or_focus_viewer(None, cx).await;
                        shell.sync_displays(cx).await;
                    }
                    UiEvent::OpenViewer(id) => {
                        shell.open_or_focus_viewer(id, cx).await;
                        if id.is_none() && let Some(handle) = shell.viewer {
                            cx.update(|cx| handle.update(cx, Viewer::show_peek)).ok();
                        }
                        shell.sync_displays(cx).await;
                    }
                    UiEvent::Quit => {
                        shell.shutdown(cx).await;
                        break;
                    }
                }
            }
        })
        .detach();
    });

    wait_for_gpu_teardown_threads();
    shutdown.cancel();
}

/// Bridge Tokio Core updates, `ksni` tray actions, Help notifications, and shutdown
/// into the GPUI main-thread event loop without polling.
#[cfg(target_os = "linux")]
fn spawn_bridge(
    core: Arc<Core>,
    rt: &tokio::runtime::Handle,
    shutdown: CancellationToken,
    ui_tx: mpsc::UnboundedSender<UiEvent>,
    mut open_viewer_rx: mpsc::UnboundedReceiver<Option<DisplayId>>,
) {
    // Subscribe synchronously before GPUI starts its initial sync and before
    // awaiting tray registration so no display revision in the startup gap
    // can be missed.
    let present = ui_tx.clone();
    let stop = shutdown.clone();
    rt.spawn(async move {
        match crate::linux::activation::serve(move || present.send(UiEvent::Present).is_ok()).await
        {
            Ok(_service) => stop.cancelled().await,
            Err(err) => tracing::info!("desktop activation unavailable: {err}"),
        }
    });
    let mut rev_rx = core.subscribe_ui();
    rt.spawn(async move {
        let (tray_tx, mut tray_rx) = mpsc::unbounded_channel::<TrayAction>();
        let initial_snaps = core.ui_snapshots();
        let tray = tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                ui_tx.send(UiEvent::Quit).ok();
                return;
            }
            res = tokio::time::timeout(
                TRAY_RPC_TIMEOUT,
                TrayHandle::spawn(to_tray_snapshot(&initial_snaps), tray_tx, agent_screen_ui::APP_ICON),
            ) => match res {
                Ok(Ok(handle)) => {
                    tracing::info!("ksni StatusNotifierItem tray registered");
                    Some(handle)
                }
                Ok(Err(err)) => {
                    tracing::info!("{err}; continuing without system tray (GNOME/headless fallback)");
                    None
                }
                Err(_) => {
                    tracing::warn!("StatusNotifierItem registration timed out; continuing without system tray");
                    None
                }
            }
        };

        let mut seen_help: HashMap<DisplayId, Option<String>> = HashMap::new();
        for snap in &initial_snaps {
            seen_help.insert(snap.id, snap.help_reason.clone());
        }

        loop {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {
                    // Deliver Quit to GPUI before bounded tray teardown so a stalled
                    // session bus can never block daemon exit.
                    ui_tx.send(UiEvent::Quit).ok();
                    if let Some(ref handle) = tray {
                        tokio::time::timeout(TRAY_RPC_TIMEOUT, handle.shutdown()).await.ok();
                    }
                    break;
                }
                changed = rev_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let snaps = core.ui_snapshots();
                    ui_tx.send(UiEvent::DisplaysChanged).ok();
                    notify_new_help_requests(&snaps, &mut seen_help);
                    if let Some(ref handle) = tray {
                        tokio::select! {
                            biased;
                            () = shutdown.cancelled() => {
                                ui_tx.send(UiEvent::Quit).ok();
                                tokio::time::timeout(TRAY_RPC_TIMEOUT, handle.shutdown()).await.ok();
                                break;
                            }
                            res = tokio::time::timeout(
                                TRAY_RPC_TIMEOUT,
                                handle.update(to_tray_snapshot(&snaps)),
                            ) => {
                                if res.is_err() {
                                    tracing::warn!("timed out updating StatusNotifierItem tray");
                                }
                            }
                        }
                    }
                }
                Some(target) = open_viewer_rx.recv() => {
                    ui_tx.send(UiEvent::OpenViewer(target)).ok();
                }
                Some(action) = tray_rx.recv() => {
                    handle_tray_action(&core, &shutdown, &ui_tx, action);
                }
            }
        }
    });
}

#[cfg(target_os = "linux")]
fn handle_tray_action(
    core: &Core,
    shutdown: &CancellationToken,
    ui_tx: &mpsc::UnboundedSender<UiEvent>,
    action: TrayAction,
) {
    match action {
        TrayAction::OpenViewer(id) => {
            ui_tx.send(UiEvent::OpenViewer(id)).ok();
        }
        TrayAction::SetTakeover(id, active) => {
            let res = if !active {
                core.ui_hand_back(id)
            } else {
                core.ui_take_over(id).map(|_| {
                    ui_tx.send(UiEvent::OpenViewer(Some(id))).ok();
                })
            };
            if let Err(err) = res {
                tracing::warn!("tray takeover toggle failed for {id}: {err}");
            }
        }
        TrayAction::EndDisplay(id) => {
            if let Err(err) = core.ui_end_display(id) {
                tracing::warn!("tray end display failed for {id}: {err}");
            }
        }
        TrayAction::Quit => {
            shutdown.cancel();
        }
    }
}

#[cfg(target_os = "linux")]
fn to_tray_snapshot(displays: &[UiDisplaySnapshot]) -> TraySnapshot {
    let items: Vec<TrayDisplayItem> = displays
        .iter()
        .map(|d| TrayDisplayItem {
            id: d.id,
            label: d.label.clone(),
            in_takeover: d.user_takeover,
            help_requested: d.help_reason.is_some(),
        })
        .collect();
    let active_display = items
        .iter()
        .find(|d| d.help_requested)
        .or_else(|| items.first())
        .map(|d| d.id);
    TraySnapshot {
        displays: items,
        active_display,
        labels: TrayLabels {
            no_displays: t("No active Agent Displays", "当前没有运行中的 Agent 屏幕"),
            help_requested: t("Help Requested", "请求协助"),
            takeover: t("Takeover", "已接管"),
            working: t("Working", "运行中"),
            open_viewer: t("Open Viewer", "打开 Viewer"),
            let_agent_continue: t("Let Agent Continue", "让 Agent 继续"),
            take_over: t("Take Over", "接管"),
            end_display: t("End Display", "结束显示器"),
            quit: t("Quit Agent Screen", "退出 Agent Screen"),
        },
    }
}

#[cfg(target_os = "linux")]
fn notify_new_help_requests(
    snaps: &[UiDisplaySnapshot],
    seen: &mut HashMap<DisplayId, Option<String>>,
) {
    for snap in snaps {
        let prev = seen.get(&snap.id).and_then(|v| v.as_deref());
        let curr = snap.help_reason.as_deref();
        if let Some(reason) = curr
            && prev != Some(reason)
        {
            let summary = format!("{} {}", snap.label, t("requested help", "请求人工协助"));
            let body = reason.to_string();
            tokio::spawn(async move {
                notify::send_notification(&summary, &body, true).await;
            });
        }
        seen.insert(snap.id, snap.help_reason.clone());
    }
    seen.retain(|id, _| snaps.iter().any(|s| s.id == *id));
}

#[cfg(any(target_os = "linux", test))]
fn is_gpu_teardown_thread(comm: &str) -> bool {
    comm.trim() == "wgpu-atlas-recl"
}

/// Wait briefly after GPUI exits for its detached atlas reclaim thread to finish.
///
/// GPUI's `WgpuAtlas` spawns a detached `wgpu-atlas-reclaim` thread holding an
/// `Arc<wgpu::Device>` that sleeps up to 250 ms between polls and is not joined
/// on drop. Letting `main()` return into `libc::exit` while that thread still
/// holds or destroys a Mesa `lavapipe` device races with `libLLVM` / Mesa
/// process-exit destructors and can `SIGSEGV`. Waiting only on `wgpu-atlas-recl`
/// covers device teardown (including Mesa's synchronous `vkDestroyDevice` join
/// of `llvmpipe-*` workers) without stalling on drivers whose global `:disk$`
/// cache threads stay alive until process exit.
#[cfg(target_os = "linux")]
fn wait_for_gpu_teardown_threads() {
    let start = std::time::Instant::now();
    let deadline = start + GPU_TEARDOWN_WAIT_MAX;
    let mut waited = false;
    loop {
        let active = active_gpu_teardown_threads();
        if active.is_empty() {
            tracing::debug!(
                elapsed_ms = start.elapsed().as_millis(),
                waited,
                "GPUI atlas reclaim teardown check complete"
            );
            return;
        }
        waited = true;
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                threads = ?active,
                "GPU teardown threads still active after {} ms; continuing exit",
                GPU_TEARDOWN_WAIT_MAX.as_millis()
            );
            return;
        }
        std::thread::sleep(GPU_TEARDOWN_POLL);
    }
}

#[cfg(target_os = "linux")]
fn active_gpu_teardown_threads() -> Vec<String> {
    let Ok(entries) = fs_err::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    let mut active = Vec::new();
    for entry in entries.flatten() {
        let Ok(comm) = fs_err::read_to_string(entry.path().join("comm")) else {
            continue;
        };
        if is_gpu_teardown_thread(&comm) {
            active.push(comm.trim().to_owned());
        }
    }
    active
}

#[cfg(test)]
mod tests {
    use super::is_gpu_teardown_thread;

    #[test]
    fn recognizes_gpu_teardown_thread_names() {
        assert!(is_gpu_teardown_thread("wgpu-atlas-recl\n"));
        assert!(!is_gpu_teardown_thread("llvmpipe-0\n"));
        assert!(!is_gpu_teardown_thread("agent-s:disk$0\n"));
        assert!(!is_gpu_teardown_thread("tokio-rt-worker\n"));
        assert!(!is_gpu_teardown_thread("Worker-0\n"));
    }
}
