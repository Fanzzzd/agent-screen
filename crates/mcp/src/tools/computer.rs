use super::args::{duration, parse_expect_seconds, require_coordinate, require_text};
use super::feedback::Feedback;
use super::schema::computer::{ComputerActionParam, ComputerParams, ScrollDirectionParam};
use super::windows::strayed_note;
use super::{Answer, Output, reply_image, text};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    ClickRequest, ControlMethod, DisplayOnlyRequest, DragRequest, HoldKeyRequest, KeyRequest,
    MouseButtonRequest, MoveRequest, ScrollRequest, TypeRequest, ZoomScreenshotRequest,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) async fn computer(
    mut p: ComputerParams,
    purpose: Option<String>,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Answer, ControlError> {
    use ComputerActionParam as A;
    let then = p.then.take().unwrap_or_default();
    if then.is_empty() {
        return Request::parse(p, purpose, control, cancel)?.run().await;
    }
    if then.len() > MOST_NEXT_ACTIONS {
        return Err(ControlError::invalid(format!(
            "then takes at most {MOST_NEXT_ACTIONS} actions"
        )));
    }
    let looks = |a: A| matches!(a, A::Screenshot | A::Zoom | A::CursorPosition);
    if looks(p.action) || then.iter().any(|next| looks(next.action)) {
        return Err(ControlError::invalid(
            "then takes input and wait; the call already ends with a screenshot",
        ));
    }
    let (display, screenshot) = (p.display_id, p.screenshot);
    p.screenshot = Some(false);
    // A wait returns no picture of its own.
    let look_after_wait =
        screenshot != Some(false) && then.last().is_some_and(|next| next.action == A::Wait);
    let last = then.len();
    let mut steps = vec![p];
    steps.extend(then.into_iter().enumerate().map(|(i, next)| {
        let shown = if i + 1 == last {
            screenshot
        } else {
            Some(false)
        };
        next.on(display, shown)
    }));
    let mut told = Vec::new();
    for (done, step) in steps.into_iter().enumerate() {
        let action = step.action;
        let ran = match Request::parse(step, purpose.clone(), control, cancel) {
            Ok(request) => request.run().await,
            Err(error) => Err(error),
        };
        let (output, pending) = ran.map_err(|mut error| {
            if done > 0 {
                error.message = format!(
                    "Actions 1 to {done} of this call ran; don't repeat them. Action {} ({}) didn't: {}",
                    done + 1,
                    action.as_ref(),
                    error.message
                );
            }
            error
        })?;
        if done == last {
            let (output, pending) = if look_after_wait {
                Feedback::Screenshot
                    .read(control, display.0, cancel)
                    .await?
            } else {
                (output, pending)
            };
            return Ok((with_notes(told, output), pending));
        }
        if action == A::Wait {
            continue;
        }
        // What an action says beyond that it ran, such as a pop-up it opened.
        let plain = super::feedback::done_without_picture(display.0);
        if let Output::Content(content) = output {
            told.extend(
                content
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .filter(|said| *said != plain)
                    .map(|said| format!("Action {} ({}): {said}", done + 1, action.as_ref())),
            );
        }
    }
    unreachable!("the last action returns")
}

/// The most actions one call runs after its first.
const MOST_NEXT_ACTIONS: usize = 20;

fn with_notes(told: Vec<String>, output: Output) -> Output {
    match output {
        Output::Content(mut content) if !told.is_empty() => {
            content.insert(0, text(told.join("\n")));
            Output::Content(content)
        }
        output => output,
    }
}

struct Request<'a> {
    p: ComputerParams,
    control: &'a Control,
    cancel: &'a CancellationToken,
    real_input: bool,
    purpose: Option<String>,
    expect_seconds: Option<u64>,
    modifiers: Vec<String>,
}

impl<'a> Request<'a> {
    fn parse(
        p: ComputerParams,
        purpose: Option<String>,
        control: &'a Control,
        cancel: &'a CancellationToken,
    ) -> Result<Self, ControlError> {
        let real_input = p.real_input.unwrap_or(false);
        if real_input && p.action == ComputerActionParam::MiddleClick {
            return Err(ControlError::invalid(
                agent_screen_model::real_click::UNSUPPORTED_CLICK,
            ));
        }
        if real_input && !agent_screen_model::real_click::takes_real_input(p.action.as_ref()) {
            return Err(ControlError::invalid(
                "real_input applies to left_click, right_click, double_click, triple_click, left_click_drag and left_mouse_down only",
            ));
        }
        let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
        let modifiers = p
            .text
            .as_deref()
            .unwrap_or_default()
            .split('+')
            .filter(|part| !part.is_empty())
            .map(String::from)
            .collect();
        Ok(Self {
            p,
            control,
            cancel,
            real_input,
            purpose,
            expect_seconds,
            modifiers,
        })
    }

    fn display(&self) -> i64 {
        self.p.display_id.0
    }

    async fn run(&self) -> Result<Answer, ControlError> {
        use ComputerActionParam as A;
        let reply = match self.p.action {
            A::Screenshot => {
                return Feedback::Screenshot
                    .read(self.control, self.display(), self.cancel)
                    .await;
            }
            A::LeftClick | A::RightClick | A::MiddleClick | A::DoubleClick | A::TripleClick => {
                self.click().await
            }
            A::MouseMove => self.mouse_move().await,
            A::LeftClickDrag => self.drag().await,
            A::LeftMouseDown | A::LeftMouseUp => self.mouse_button().await,
            A::HoldKey => self.hold_key().await,
            A::Zoom => return Ok((Output::Content(self.zoom().await?), None)),
            A::CursorPosition => return Ok((Output::Content(self.cursor_position().await?), None)),
            A::Scroll => self.scroll().await,
            A::Type => self.keyboard(ControlMethod::Type).await,
            A::Key => self.keyboard(ControlMethod::Key).await,
            A::Wait => return Ok((Output::Content(self.wait().await?), None)),
        }?;
        Feedback::Input {
            reply,
            image: self.p.screenshot.unwrap_or(true),
        }
        .read(self.control, self.display(), self.cancel)
        .await
    }

    async fn click(&self) -> Result<Object, ControlError> {
        let (x, y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        let button = match self.p.action {
            ComputerActionParam::RightClick => "right",
            ComputerActionParam::MiddleClick => "middle",
            _ => "left",
        };
        let count = match self.p.action {
            ComputerActionParam::DoubleClick => 2,
            ComputerActionParam::TripleClick => 3,
            _ => 1,
        };
        self.control
            .call_cancellable_wait(
                ControlMethod::Click,
                &ClickRequest {
                    display_id: self.display(),
                    x,
                    y,
                    button: button.to_string(),
                    count,
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn mouse_move(&self) -> Result<Object, ControlError> {
        let (x, y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        self.control
            .call_cancellable_wait(
                ControlMethod::Move,
                &MoveRequest {
                    display_id: self.display(),
                    x,
                    y,
                    modifiers: self.modifiers.clone(),
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn drag(&self) -> Result<Object, ControlError> {
        let (from_x, from_y) =
            require_coordinate(self.p.start_coordinate, "left_click_drag start")?;
        let (to_x, to_y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        self.control
            .call_cancellable_wait(
                ControlMethod::Drag,
                &DragRequest {
                    display_id: self.display(),
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn mouse_button(&self) -> Result<Object, ControlError> {
        let method = if self.p.action == ComputerActionParam::LeftMouseDown {
            ControlMethod::MouseDown
        } else {
            ControlMethod::MouseUp
        };
        let (x, y) = match self.p.coordinate {
            Some(c) => (Some(c.0[0]), Some(c.0[1])),
            None => (None, None),
        };
        self.control
            .call_cancellable_wait(
                method,
                &MouseButtonRequest {
                    display_id: self.display(),
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    x,
                    y,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn hold_key(&self) -> Result<Object, ControlError> {
        self.control
            .call_cancellable_wait(
                ControlMethod::HoldKey,
                &HoldKeyRequest {
                    display_id: self.display(),
                    keys: require_text(self.p.text.clone(), "hold_key")?,
                    seconds: duration(self.p.duration, "hold_key", 10.0)?,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn zoom(&self) -> Result<Vec<Value>, ControlError> {
        let display = self.display();
        let region = self
            .p
            .region
            .ok_or_else(|| ControlError::invalid("region is required for zoom"))?;
        let region_json = json!(region);
        let shot = self
            .control
            .call_cancellable(
                ControlMethod::Screenshot,
                &ZoomScreenshotRequest {
                    display_id: display,
                    region: region.0,
                },
                self.cancel,
            )
            .await?;
        let width = shot.get("width").unwrap_or(&Value::Null);
        let height = shot.get("height").unwrap_or(&Value::Null);
        let mut content = vec![text(format!(
            "{width}×{height} zoom of region {region_json} on display {display}. Its pixels are not screen coordinates.{}",
            strayed_note(&shot)
        ))];
        if let Some(img) = reply_image(&shot) {
            content.push(img);
        }
        Ok(content)
    }

    async fn cursor_position(&self) -> Result<Vec<Value>, ControlError> {
        let at = self
            .control
            .call_cancellable(
                ControlMethod::CursorPosition,
                &DisplayOnlyRequest {
                    display_id: self.display(),
                },
                self.cancel,
            )
            .await?;
        Ok(vec![text(match (at.get("x"), at.get("y")) {
            (Some(x), Some(y)) => format!("The pointer is at ({x}, {y}) in screenshot pixels."),
            _ if at.get("onDisplay") == Some(&Value::Bool(false)) => at
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("The pointer is currently on another display.")
                .to_string(),
            _ => "No pointer yet: nothing has clicked or moved on this display.".into(),
        })])
    }

    async fn scroll(&self) -> Result<Object, ControlError> {
        let (x, y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a scroll amount counts wheel lines, far below 2^53"
        )]
        let amount = self.p.scroll_amount.unwrap_or(3) as f64;
        // Line-based wheel deltas: positive scrolls content up/left into view.
        let (dx, dy) = match self
            .p
            .scroll_direction
            .unwrap_or(ScrollDirectionParam::Down)
        {
            ScrollDirectionParam::Down => (0.0, -amount),
            ScrollDirectionParam::Up => (0.0, amount),
            ScrollDirectionParam::Right => (-amount, 0.0),
            ScrollDirectionParam::Left => (amount, 0.0),
        };
        self.control
            .call_cancellable_wait(
                ControlMethod::Scroll,
                &ScrollRequest {
                    display_id: self.display(),
                    x,
                    y,
                    delta_x: dx,
                    delta_y: dy,
                    modifiers: self.modifiers.clone(),
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                },
                self.cancel,
            )
            .await
    }

    async fn keyboard(&self, method: ControlMethod) -> Result<Object, ControlError> {
        let text = require_text(self.p.text.clone(), method.as_ref())?;
        let via_input_method = self.p.via_input_method.unwrap_or(false);
        match method {
            ControlMethod::Key => {
                self.control
                    .call_cancellable_wait(
                        ControlMethod::Key,
                        &KeyRequest {
                            display_id: self.display(),
                            keys: text,
                            via_input_method,
                            input_source: self.p.input_source.clone(),
                            purpose: self.purpose.clone(),
                            expect_seconds: self.expect_seconds,
                        },
                        self.cancel,
                    )
                    .await
            }
            _ => {
                self.control
                    .call_cancellable_wait(
                        ControlMethod::Type,
                        &TypeRequest {
                            display_id: self.display(),
                            text,
                            via_input_method,
                            input_source: self.p.input_source.clone(),
                            purpose: self.purpose.clone(),
                            expect_seconds: self.expect_seconds,
                        },
                        self.cancel,
                    )
                    .await
            }
        }
    }

    async fn wait(&self) -> Result<Vec<Value>, ControlError> {
        let seconds = duration(self.p.duration, "wait", 30.0)?;
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(ControlError::cancelled()),
            () = tokio::time::sleep(Duration::from_secs_f64(seconds)) => {}
        }
        Ok(vec![text(format!("Waited {seconds} s."))])
    }
}
