use super::super::Shell;
use crate::i18n::t;
use crate::phone::{self, ActionKind, ActionRequest};
use agent_screen_model::phone::{PhoneId, PhoneKey, ViewerGesture};
use gpui::{Context, SharedString};

impl Shell {
    pub fn phone_direct_input(
        &mut self,
        id: PhoneId,
        input: phone::DirectInput,
        cx: &mut Context<Self>,
    ) {
        let is_up = matches!(input, phone::DirectInput::PointerUp { .. });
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
                        log::debug!(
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
                        shell.phone_refused(&id, "pointer input", why, cx);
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
                        shell.phone_refused(&id, "pointer input", why, cx);
                    })
                    .ok();
                }
            })
            .detach();
            return;
        }
        self.phone_viewer_job(id, "pointer input", cx, move || {
            phone::dispatch_direct(&info, input)
        });
    }

    /// Run the user's input from the phone's Viewer on the phone's input
    /// queue. When the phone refuses it, the log and the Viewer say why.
    fn phone_viewer_job(
        &mut self,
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
                this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx))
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
        why: String,
        cx: &mut Context<Self>,
    ) {
        log::warn!("phone {id}: the Viewer's {what} failed: {why}");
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
        log::info!(
            "phone {}: the Viewer's input skipped, the phone is not available",
            info.id
        );
        let notice: SharedString = match info.status_note.as_deref().filter(|n| !n.is_empty()) {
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

    pub fn phone_gesture(&mut self, id: PhoneId, gesture: ViewerGesture, cx: &mut Context<Self>) {
        let req = match gesture {
            ViewerGesture::Tap { x, y } => ActionRequest {
                coordinate: Some((x, y)),
                ..ActionRequest::new(ActionKind::Tap)
            },
            ViewerGesture::LongPress { x, y, duration_ms } => ActionRequest {
                coordinate: Some((x, y)),
                duration_ms: Some(duration_ms),
                ..ActionRequest::new(ActionKind::LongPress)
            },
            ViewerGesture::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => ActionRequest {
                coordinate: Some((x2, y2)),
                start_coordinate: Some((x1, y1)),
                duration_ms: Some(duration_ms),
                ..ActionRequest::new(ActionKind::Swipe)
            },
        };
        self.run_phone_viewer_action(id, req, cx);
    }

    pub fn phone_key(&mut self, id: PhoneId, key: PhoneKey, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(
            id,
            ActionRequest {
                key: Some(key.as_str().to_string()),
                ..ActionRequest::new(ActionKind::Key)
            },
            cx,
        );
    }

    pub fn phone_type(&mut self, id: PhoneId, text: String, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(
            id,
            ActionRequest {
                text: Some(text),
                ..ActionRequest::new(ActionKind::Type)
            },
            cx,
        );
    }

    fn run_phone_viewer_action(
        &mut self,
        id: PhoneId,
        mut req: ActionRequest,
        cx: &mut Context<Self>,
    ) {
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
        req.screenshot = needs_shot;
        let what = match req.kind {
            ActionKind::Key => "key",
            ActionKind::Type => "typing",
            ActionKind::Scroll => "scroll",
            _ => "gesture",
        };
        if !needs_shot {
            if req.kind == ActionKind::Type
                && let Some(text) = req.text.take()
            {
                let (tx, rx) = futures::channel::oneshot::channel();
                phone::enqueue_viewer_type(info, text, false, move |res| {
                    tx.send(res.map(|_| ())).ok();
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(why)) = rx.await {
                        this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx))
                            .ok();
                    }
                })
                .detach();
                return;
            }
            self.phone_viewer_job(id, what, cx, move || {
                phone::perform(&info, &req).map(|_| ())
            });
            return;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        phone::enqueue_viewer_job(&id, move || {
            tx.send(phone::perform(&info, &req).map(|out| out.shot))
                .ok();
        });
        cx.spawn(async move |this, cx| {
            let shot = match rx.await {
                Ok(Ok(shot)) => shot,
                Ok(Err(why)) => {
                    this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx))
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
