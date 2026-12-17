use super::super::Shell;
use crate::i18n::t;
use crate::phone::{self, PhoneAction};
use agent_screen_model::phone::{PhoneId, PhoneKey, ViewerGesture};
use gpui::{Context, SharedString};

fn mirroring_closed_notice() -> SharedString {
    t(
        "Open iPhone Mirroring on this Mac to reconnect.",
        "请在这台 Mac 上打开“iPhone 镜像”以重新连接。",
    )
    .into()
}

impl Shell {
    pub(crate) fn phone_direct_input(
        &mut self,
        id: PhoneId,
        input: phone::DirectInput,
        cx: &mut Context<Self>,
    ) {
        let is_up = matches!(input, phone::DirectInput::PointerUp { .. });
        if !self.viewer_takes_input(&id, is_up, cx) {
            return;
        }
        let Some(info) = self.core.update(cx, |core, cx| {
            if core.phones.is_dismissed(&id) {
                return None;
            }
            let info = core.phones.get(&id).map(|p| p.info.clone());
            if info.as_ref().is_some_and(|i| i.available) {
                core.take_over_phone(&id, cx);
            }
            info
        }) else {
            if let phone::DirectInput::PointerUp { x, y, click_count } = input {
                let id_bg = id.clone();
                phone::enqueue_viewer_job(&id, move || {
                    phone::release_direct_press(&id_bg, x, y, click_count);
                });
            }
            return;
        };
        if !info.available {
            if is_up {
                // Best-effort lift when the phone just went unavailable, without
                // starting a new Takeover or flashing an error notice.
                phone::enqueue_viewer_job(&id, move || {
                    if let Err(err) = phone::dispatch_direct(&info, input) {
                        tracing::debug!(
                            "phone {}: best-effort lift after unavailable failed: {err}",
                            info.id
                        );
                    }
                });
                return;
            }
            // Once per press, not for each move of a drag.
            if matches!(input, phone::DirectInput::PointerDown { .. }) {
                self.phone_unavailable(&info, cx);
            }
            return;
        }
        if matches!(input, phone::DirectInput::Scroll { .. }) {
            let (tx, rx) = futures::channel::oneshot::channel();
            phone::enqueue_viewer_scroll(info, input, move |res| {
                tx.send(res).ok();
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Err(why)) = rx.await {
                    this.update(cx, |shell, cx| {
                        shell.phone_refused(&id, "pointer input", &why, cx);
                    })
                    .ok();
                }
            })
            .detach();
            return;
        }
        if let phone::DirectInput::PointerDrag { x, y } = input {
            let (tx, rx) = futures::channel::oneshot::channel();
            phone::enqueue_viewer_drag(info, x, y, move |res| {
                tx.send(res).ok();
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Err(why)) = rx.await {
                    this.update(cx, |shell, cx| {
                        shell.phone_refused(&id, "pointer input", &why, cx);
                    })
                    .ok();
                }
            })
            .detach();
            return;
        }
        Self::phone_viewer_job(id, "pointer input", cx, move || {
            phone::dispatch_direct(&info, input)
        });
    }

    /// Run the user's input from the phone's Viewer on the phone's input
    /// queue. When the phone refuses it, the log and the Viewer say why.
    fn phone_viewer_job(
        id: PhoneId,
        what: &'static str,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        let (tx, rx) = futures::channel::oneshot::channel();
        phone::enqueue_viewer_job(&id, move || {
            tx.send(job()).ok();
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(why)) = rx.await {
                this.update(cx, |shell, cx| shell.phone_refused(&id, what, &why, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// The phone refused the user's input from its Viewer: logged, and the
    /// Viewer says why while it shows the phone.
    pub(super) fn phone_refused(
        &mut self,
        id: &str,
        what: &str,
        why: &str,
        cx: &mut Context<Self>,
    ) {
        tracing::warn!("phone {id}: the Viewer's {what} failed: {why}");
        if why == phone::MIRRORING_WINDOW_CLOSED {
            self.phone_notice(id, mirroring_closed_notice(), cx);
            return;
        }
        let notice: SharedString = tf!(
            "The phone didn't take that: {why}",
            "手机未执行此操作：{why}"
        )
        .into();
        self.phone_notice(id, notice, cx);
    }

    /// The user's input from the Viewer, for a phone that isn't available.
    fn phone_unavailable(
        &mut self,
        info: &agent_screen_model::phone::PhoneInfo,
        cx: &mut Context<Self>,
    ) {
        tracing::info!(
            "phone {}: the Viewer's input skipped, the phone is not available",
            info.id
        );
        let notice: SharedString = match info.status_note.as_deref().filter(|n| !n.is_empty()) {
            Some(phone::MIRRORING_WINDOW_CLOSED) => mirroring_closed_notice(),
            Some(note) => note.to_string().into(),
            None => t("The phone isn't available right now.", "手机当前不可用。").into(),
        };
        self.phone_notice(&info.id, notice, cx);
    }

    fn phone_notice(&mut self, id: &str, notice: SharedString, cx: &mut Context<Self>) {
        if self.viewer_phone.as_deref() != Some(id) {
            return;
        }
        if let Some((viewer, _)) = &self.viewer {
            viewer
                .update(cx, |viewer, _, cx| viewer.show_phone_notice(notice, cx))
                .ok();
        }
    }

    pub(crate) fn phone_gesture(
        &mut self,
        id: PhoneId,
        gesture: ViewerGesture,
        cx: &mut Context<Self>,
    ) {
        let action = match gesture {
            ViewerGesture::Tap { x, y } => PhoneAction::Tap((x, y)),
            ViewerGesture::LongPress { x, y, duration_ms } => PhoneAction::LongPress {
                at: (x, y),
                duration_ms: Some(duration_ms),
            },
            ViewerGesture::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => PhoneAction::Swipe {
                from: (x1, y1),
                to: (x2, y2),
                duration_ms: Some(duration_ms),
            },
        };
        self.run_phone_viewer_action(id, action, cx);
    }

    pub(crate) fn phone_key(&mut self, id: PhoneId, key: PhoneKey, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(id, PhoneAction::Key(key), cx);
    }

    pub(crate) fn phone_type(&mut self, id: PhoneId, text: String, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(id, PhoneAction::Type(text), cx);
    }

    fn run_phone_viewer_action(
        &mut self,
        id: PhoneId,
        action: PhoneAction,
        cx: &mut Context<Self>,
    ) {
        if !self.viewer_takes_input(&id, false, cx) {
            return;
        }
        let Some(info) = self.core.update(cx, |core, cx| {
            if core.phones.is_dismissed(&id) {
                return None;
            }
            // Interacting with an agent-controlled phone in the Viewer starts Takeover.
            core.take_over_phone(&id, cx);
            core.phones.get(&id).map(|p| p.info.clone())
        }) else {
            return;
        };
        if !info.available {
            self.phone_unavailable(&info, cx);
            return;
        }
        // Never attach an inline synchronous PNG screenshot while the Viewer
        // is showing this phone (`stream.rs` already drives CoreMediaIO /
        // MJPEG / scrcpy / SCStream, and inline WDA `/screenshot` serializes
        // `testmanagerd` and stalls `FBMjpegServer` into 2–10s backoff).
        let viewer_showing = self.viewer_open && self.viewer_phone.as_deref() == Some(id.as_str());
        let has_live = self.phone_streams.read(cx).has_live_stream(&id);
        let caps = phone::caps(&info);
        let needs_shot = !viewer_showing
            && !has_live
            && caps.unlock_hint
            && caps.pointer != agent_screen_model::phone_caps::PointerMode::Live;
        let what = match &action {
            PhoneAction::Key(_) => "key",
            PhoneAction::Type(_) => "typing",
            PhoneAction::Scroll(_) => "scroll",
            _ => "gesture",
        };
        if !needs_shot {
            if let PhoneAction::Type(text) = action {
                let (tx, rx) = futures::channel::oneshot::channel();
                phone::enqueue_viewer_type(info, text, false, move |res| {
                    tx.send(res.map(|_| ())).ok();
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(why)) = rx.await {
                        this.update(cx, |shell, cx| shell.phone_refused(&id, what, &why, cx))
                            .ok();
                    }
                })
                .detach();
                return;
            }
            Self::phone_viewer_job(id, what, cx, move || {
                phone::perform(&info, &action, false).map(|_| ())
            });
            return;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        phone::enqueue_viewer_job(&id, move || {
            tx.send(phone::perform(&info, &action, true).map(|out| out.shot))
                .ok();
        });
        cx.spawn(async move |this, cx| {
            let shot = match rx.await {
                Ok(Ok(shot)) => shot,
                Ok(Err(why)) => {
                    this.update(cx, |shell, cx| shell.phone_refused(&id, what, &why, cx))
                        .ok();
                    return;
                }
                Err(_) => return,
            };
            if let Some(shot) = shot {
                this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        core.phones
                            .update_screen_size(&id, (shot.width, shot.height));
                        cx.notify();
                    });
                    shell
                        .phone_streams
                        .update(cx, |s, cx| s.push_png(id, shot.png, cx));
                })
                .ok();
            }
        })
        .detach();
    }
}
