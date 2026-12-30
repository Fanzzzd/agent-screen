use super::elements::{Pending, ReadResult, put_first, window_state};
use super::schema::elements::{ActOnElementParams, ElementActionParam, ElementResultParam};
use super::schema::parameters::tree_scope;
use super::windows::strayed_note;
use super::{Answer, Output, reply_image, text};
use crate::control::{Control, ControlError, ErrorCode, Object};
use crate::protocol::{ControlMethod, DisplayOnlyRequest, FollowUpRequest};
use serde_json::Value;
use std::fmt::Write as _;
use tokio_util::sync::CancellationToken;

pub(super) enum Feedback<'a> {
    Screenshot {
        settle: bool,
    },
    Input {
        reply: Object,
        image: bool,
    },
    Element {
        request: &'a ActOnElementParams,
        reply: Object,
    },
}

impl Feedback<'_> {
    pub(super) async fn read(
        self,
        control: &Control,
        display: i64,
        cancel: &CancellationToken,
    ) -> Result<Answer, ControlError> {
        let (mut content, mut pending) = (Vec::new(), None);
        let result = self
            .collect(control, display, cancel, &mut content, &mut pending)
            .await;
        if cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
        if let Err(error) = result {
            forget_trees(control, display, &error);
            if matches!(self, Self::Screenshot { .. }) {
                return Err(error);
            }
            let mut header = format!(
                "Done on display {display}. The action ran, but {}. Do not repeat the action.",
                error.message
            );
            self.add_details(&mut header);
            content.push(text(header));
        }
        if let Self::Element { reply, .. } = self
            && let Some(note) = reply.get("note").and_then(Value::as_str)
        {
            put_first(&mut content, &mut pending, note);
        }
        Ok((Output::Content(content), pending))
    }

    /// What there is to say of an action more follow in the same call. A
    /// failed follow-up, as when the user takes over, stops them.
    pub(super) async fn before_more(
        self,
        control: &Control,
        display: i64,
        cancel: &CancellationToken,
    ) -> Result<Option<String>, ControlError> {
        let mut content = Vec::new();
        let result = self
            .collect(control, display, cancel, &mut content, &mut None)
            .await;
        if let Err(mut error) = result {
            forget_trees(control, display, &error);
            let mut details = String::new();
            self.add_details(&mut details);
            if !details.is_empty() {
                error.message = format!("{}\n{}", error.message, details.trim());
            }
            return Err(error);
        }
        let said = content.iter().find_map(|part| part["text"].as_str());
        Ok(said
            .and_then(|said| said.strip_prefix(&done_without_picture(display)))
            .map(str::trim)
            .filter(|said| !said.is_empty())
            .map(String::from))
    }

    async fn collect(
        &self,
        control: &Control,
        display: i64,
        cancel: &CancellationToken,
        content: &mut Vec<Value>,
        pending: &mut Option<Pending>,
    ) -> Result<(), ControlError> {
        let (image, settle) = match self {
            Self::Screenshot { settle } => (true, *settle),
            Self::Input { image, .. } => (*image, true),
            Self::Element { request: p, .. } if p.result == Some(ElementResultParam::None) => {
                (p.image.unwrap_or(false), true)
            }
            Self::Element { request: p, reply } => {
                let window = p.window_id.0;
                let scope = tree_scope(p.root, p.max_depth);
                let menu = reply.get("menuOpened") == Some(&Value::Bool(true))
                    || reply.get("popup").is_some_and(|v| v["windowId"].is_u64())
                    || p.action == ElementActionParam::RightClick
                        && matches!(
                            reply.get("route").and_then(Value::as_str),
                            Some("real_input" | "send_input")
                        );
                let image = p
                    .image
                    .unwrap_or_else(|| menu || p.result != Some(ElementResultParam::Changes));
                // macOS menus are outside the window. Capture the display last so the
                // next click uses the same menu positions as the picture.
                let menu_shot = menu && image;
                let target = DisplayOnlyRequest {
                    display_id: display,
                };
                if !menu_shot {
                    control
                        .call_cancellable(ControlMethod::Settle, &target, cancel)
                        .await?;
                }
                let read = window_state(
                    control,
                    (display, window, scope),
                    image && !menu,
                    ReadResult::After(p.result),
                    cancel,
                );
                match read.await {
                    Ok(rows) => {
                        (*content, *pending) = rows;
                        if !menu_shot {
                            return Ok(());
                        }
                    }
                    Err(e) if e.code_kind() == ErrorCode::OffScreen => {
                        content.push(text(format!("Done. Afterwards {}.", e.message)));
                        return Ok(());
                    }
                    // A picture outlasts its tree, as when the action removed the root.
                    Err(e) if image && e.code == "tree_unavailable" => {
                        content.push(text(format!("Tree unavailable: {}.", e.message)));
                    }
                    Err(e)
                        if e.code_kind() == ErrorCode::NotFound
                            && e.turns.is_none()
                            && scope.root.is_none() =>
                    {
                        let list = control
                            .call_cancellable(ControlMethod::ListWindows, &target, cancel)
                            .await?;
                        let Some(windows) = list.get("windows").and_then(Value::as_array) else {
                            return Err(e);
                        };
                        if windows.iter().any(|w| w["windowId"] == window) {
                            return Err(e);
                        }
                        content.push(text(format!("Done. Window {window} is no longer listed on display {display}. Windows now: {}{}", list["windows"],strayed_note(&list))));
                        if !image {
                            return Ok(());
                        }
                    }
                    Err(e) => return Err(e),
                }
                (true, menu_shot)
            }
        };
        let request = FollowUpRequest {
            display_id: display,
            settle,
            news: true,
        };
        self.display_read(control, request, image, cancel, content)
            .await
    }

    async fn display_read(
        &self,
        control: &Control,
        request: FollowUpRequest,
        image: bool,
        cancel: &CancellationToken,
        content: &mut Vec<Value>,
    ) -> Result<(), ControlError> {
        let display = request.display_id;
        let method = if image {
            ControlMethod::Screenshot
        } else {
            ControlMethod::Settle
        };
        let shot = control
            .call_cancellable(method, &request, cancel)
            .await
            .map_err(|mut error| {
                if !matches!(self, Self::Screenshot { .. }) {
                    error.message = format!(
                        "the follow-up {} failed: {}",
                        method.as_ref(),
                        error.message
                    );
                }
                error
            })?;
        let picture = image.then(|| reply_image(&shot)).flatten();
        let mut header = match (self, image) {
            (Self::Screenshot { .. }, _) if picture.is_none() => {
                return Err(ControlError::new(
                    "failed",
                    "the display screenshot was unavailable",
                ));
            }
            (_, true) if picture.is_none() => {
                "The action ran, but no screenshot was returned. Do not repeat the action.".into()
            }
            (Self::Element { .. }, false) => "Done.".to_owned(),
            (Self::Element { .. }, true) => format!("Screenshot of display {display}."),
            (_, false) => done_without_picture(display),
            (_, true) => {
                let width = shot.get("width").unwrap_or(&Value::Null);
                let height = shot.get("height").unwrap_or(&Value::Null);
                format!("{width}×{height} screenshot of display {display}.")
            }
        };
        self.add_details(&mut header);
        header.push_str(&strayed_note(&shot));
        add_note(&mut header, shot.get("popupNote"));
        content.push(text(header));
        content.extend(picture);
        Ok(())
    }

    fn add_details(&self, header: &mut String) {
        let Self::Input { reply, .. } = self else {
            return;
        };
        if let Some(route) = reply.get("route").and_then(Value::as_str) {
            write!(header, " Input route: {route}.").ok();
        }
        if let Some(waited) = reply.get("waitedSeconds").and_then(Value::as_f64) {
            write!(
                header,
                " The request waited {waited} s for the user's answer."
            )
            .ok();
        }
        add_note(header, reply.get("note"));
    }
}

pub(super) fn forget_trees(control: &Control, display: i64, error: &ControlError) {
    if matches!(error.code.as_str(), "ended" | "takeover") {
        control.invalidate_display_trees(display);
    }
}

fn done_without_picture(display: i64) -> String {
    format!("Done on display {display}, without a screenshot.")
}

fn add_note(header: &mut String, note: Option<&Value>) {
    if let Some(note) = note.and_then(Value::as_str) {
        header.push(' ');
        header.push_str(note);
    }
}
