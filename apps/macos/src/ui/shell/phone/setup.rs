//! Phone setup work started from the Viewer's setup screen and the Add
//! Device card: settings panes, iPhone Mirroring, retries, remote endpoints.

use super::super::Shell;
use crate::phone;
use agent_screen_model::phone::PhoneId;
use gpui::Context;
use std::time::Duration;

impl Shell {
    /// Open macOS System Settings -> Privacy & Security -> Camera so the user
    /// can grant Camera access for 60 FPS CoreMediaIO USB iPhone capture.
    pub(crate) fn open_camera_settings(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera")
            .spawn()
        {
            log::warn!("phone: failed to open System Settings Camera pane: {err}");
            if let Some(id) = self.viewer_phone.clone() {
                self.phone_refused(&id, "open Camera settings", err.to_string(), cx);
            }
        }
    }

    /// Launch macOS iPhone Mirroring when the user clicks Open iPhone Mirroring
    /// in the Viewer setup view or Add Device card, then re-scan phones.
    pub(crate) fn open_iphone_mirroring(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async { phone::open_iphone_mirroring() })
                .await;
            if let Err(err) = res {
                log::warn!("phone: open iPhone Mirroring failed: {err}");
                this.update(cx, |shell, cx| {
                    if let Some(id) = shell.viewer_phone.clone() {
                        shell.phone_refused(&id, "open iPhone Mirroring", err, cx);
                    }
                })
                .ok();
                return;
            }
            for delay_ms in [1200u64, 2500] {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                this.update(cx, Self::refresh_phones).ok();
            }
        })
        .detach();
    }

    /// A callback for phone setup work that runs off the main thread: each
    /// call repaints the Viewer and rescans phones, so progress (a CoreDevice
    /// download, an unlocked iPhone) shows as it happens.
    pub(crate) fn make_phone_changed_cb(cx: &mut Context<Self>) -> phone::driver::Changed {
        use futures::StreamExt;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                this.update(cx, |shell, cx| {
                    if let Some((viewer, _)) = &shell.viewer {
                        viewer.update(cx, |_, _, cx| cx.notify()).ok();
                    }
                    shell.refresh_phones(cx);
                })
                .ok();
            }
        })
        .detach();
        std::sync::Arc::new(move || {
            tx.unbounded_send(()).ok();
        })
    }

    /// Run a data-driven [`phone::setup::SetupAction`] triggered from the phone
    /// Viewer's setup screen (ADR 0037).
    pub(crate) fn run_phone_setup_action(
        &mut self,
        id: PhoneId,
        action: phone::setup::SetupAction,
        cx: &mut Context<Self>,
    ) {
        use phone::setup::SetupAction;

        match action {
            SetupAction::Retry => self.reconnect_phone(&id, cx),
            SetupAction::RetryEndpoint => self.retry_remote_phone(&id, cx),
            SetupAction::RemoveEndpoint => self.remove_phone(id, cx),
            SetupAction::OpenCameraSettings => self.open_camera_settings(cx),
            SetupAction::OpenMirroring => Self::open_iphone_mirroring(cx),
            SetupAction::RestartAdb => Self::restart_adb(cx),
            SetupAction::StartWda | SetupAction::AskTrust | SetupAction::RevealDeveloperMode => {
                let Some(info) = self.core.read(cx).phones.get(&id).map(|p| p.info.clone()) else {
                    return;
                };
                let changed = Self::make_phone_changed_cb(cx);
                if let Err(err) = phone::run_setup(&info, action, changed) {
                    self.phone_refused(&id, "setup", err.message, cx);
                }
            }
        }
    }

    /// Refresh EraMesh and Tailscale peer/forward status off the main thread
    /// and resize/redraw the Add Device card when new peers appear.
    pub(crate) fn refresh_mesh(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let _ = cx
                .background_executor()
                .spawn(async { phone::endpoints::refresh_mesh(true) })
                .await;
            this.update(cx, |shell, cx| {
                if let Some((card, _)) = &shell.device_card {
                    card.update(cx, |_, _, cx| cx.notify()).ok();
                }
                if shell.device_card_shown {
                    shell.sync_device_card(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Persist a remote Android/iOS endpoint (EraMesh / Tailscale / direct TCP)
    /// and scan phones immediately so it connects right away.
    pub(crate) fn add_remote_phone(
        &mut self,
        endpoint: agent_screen_model::remote_phone::RemoteEndpoint,
        cx: &mut Context<Self>,
    ) {
        let added = phone::endpoints::add_endpoint(endpoint);
        let pid = added.phone_id();
        self.core.update(cx, |core, cx| {
            core.restore_phone(&pid, cx);
        });
        if let Some((card, _)) = &self.device_card {
            card.update(cx, |_, _, cx| cx.notify()).ok();
        }
        if self.device_card_shown {
            self.sync_device_card(cx);
        }
        self.refresh_phones(cx);
    }

    /// Clear cached probe/backoff state for `id`, restart its stream while
    /// preserving subscribers (`viewer`/`peek`/`card`), and trigger a fresh
    /// device scan immediately (Reconnect button).
    pub(crate) fn reconnect_phone(&mut self, id: &PhoneId, cx: &mut Context<Self>) {
        if let Some(info) = self.core.read(cx).phones.get(id).map(|p| p.info.clone()) {
            // Try Again streams the driver's progress into the Viewer.
            let changed = Self::make_phone_changed_cb(cx);
            if let Err(err) = phone::run_setup(&info, phone::setup::SetupAction::Retry, changed) {
                self.phone_refused(id, "retry", err.message, cx);
            }
        } else {
            phone::endpoints::retry_endpoint(id);
        }
        self.phone_streams.update(cx, |s, cx| {
            s.retry(id, cx);
        });
        if self.viewer_open
            && self.viewer_phone.as_ref() == Some(id)
            && !self.phone_streams.read(cx).wanted(id)
        {
            let info = self.core.read(cx).phones.get(id).map(|p| p.info.clone());
            if let Some(info) = info {
                self.phone_streams
                    .update(cx, |s, cx| s.want(info, "viewer", 90, cx));
            }
        }
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |v, _, cx| {
                    v.phone_retrying = true;
                    cx.notify();
                })
                .ok();
        }
        self.refresh_phones(cx);
    }

    /// Clear retry backoff for a configured remote phone, restart any active
    /// stream without dropping subscribers, and scan immediately.
    pub(crate) fn retry_remote_phone(&mut self, id: &PhoneId, cx: &mut Context<Self>) {
        phone::endpoints::retry_endpoint(id);
        self.phone_streams.update(cx, |s, cx| {
            s.retry(id, cx);
        });
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |v, _, cx| {
                    v.phone_retrying = true;
                    cx.notify();
                })
                .ok();
        }
        self.refresh_phones(cx);
    }

    /// Restart the local ADB server (`adb kill-server && adb start-server`)
    /// from the Viewer's Android setup card and refresh phones immediately.
    pub(crate) fn restart_adb(cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async { phone::restart_adb() })
                .await;
            this.update(cx, |shell, cx| {
                if let Err(err) = res {
                    if let Some(id) = shell.viewer_phone.clone() {
                        shell.phone_refused(&id, "restart adb", err, cx);
                    }
                } else {
                    shell.refresh_phones(cx);
                }
            })
            .ok();
        })
        .detach();
    }
}
