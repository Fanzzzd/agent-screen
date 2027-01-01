use super::args::{duration, parse_expect_seconds, require_coordinate, require_text};
use super::feedback::Feedback;
use super::schema::computer::{ComputerActionParam, ComputerParams, ScrollDirectionParam};
use super::windows::strayed_note;
use super::{Answer, Output, reply_image, text};
use crate::control::{Control, ControlError, ErrorCode, Object};
use crate::protocol::{
    ClickRequest, ControlMethod, DisplayOnlyRequest, DragRequest, HoldKeyRequest, InWindow,
    KeyRequest, MouseButtonRequest, MoveRequest, ScrollRequest, TypeRequest, ZoomScreenshotRequest,
};
use agent_screen_model::keychord::{KeyChord, ParseError};
use agent_screen_model::phone::is_phone_handle;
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
    let (display, image) = (p.display_id, p.screenshot.unwrap_or(true));
    let mut steps = vec![p];
    steps.extend(then.into_iter().map(|next| next.on(display)));
    let steps = steps
        .into_iter()
        .map(|step| Request::parse(step, purpose.clone(), control, cancel))
        .collect::<Result<Vec<_>, _>>()?;
    for (i, step) in steps.iter().enumerate() {
        step.check().map_err(|mut error| {
            error.message = format!("Nothing ran. Action {}: {}", i + 1, error.message);
            error
        })?;
    }
    run_in_order(&steps, image).await
}

/// Runs one action in `window`, which comes forward first, and returns the
/// app's reply to it, with no picture.
pub(super) async fn perform(
    p: ComputerParams,
    window: i64,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Object, ControlError> {
    let mut request = Request::parse(p, None, control, cancel)?;
    request.window = Some(window);
    request.check()?;
    if request.p.action == ComputerActionParam::Wait {
        return request.wait().await.map(|_| Object::new());
    }
    request.send().await
}

/// The most actions one call runs after its first.
const MOST_NEXT_ACTIONS: usize = 20;

/// Runs `steps` until one fails or the user takes over, then shows the display.
async fn run_in_order(steps: &[Request<'_>], image: bool) -> Result<Answer, ControlError> {
    let mut told = Vec::new();
    let mut last = Object::new();
    for (i, step) in steps.iter().enumerate() {
        let name = format!("Action {} ({})", i + 1, step.p.action.as_ref());
        let reply = if step.p.action == ComputerActionParam::Wait {
            step.wait_only().await.map(|_| Object::new())
        } else {
            step.send().await
        }
        .map_err(|error| stopped(&steps[..i], &told, &format!("{name} failed: "), error))?;
        if i + 1 == steps.len() {
            last = reply;
        } else if step.p.action != ComputerActionParam::Wait {
            let said = Feedback::Input {
                reply,
                image: false,
            }
            .before_more(step.control, step.display(), step.cancel)
            .await
            .map_err(|error| stopped(&steps[..=i], &told, "Then ", error))?;
            told.extend(said.map(|said| format!("{name}: {said}")));
        }
    }
    let step = &steps[0];
    let (mut output, pending) = Feedback::Input { reply: last, image }
        .read(step.control, step.display(), step.cancel)
        .await?;
    if let Output::Content(content) = &mut output
        && !told.is_empty()
    {
        content.insert(0, text(told.join("\n")));
    }
    Ok((output, pending))
}

/// `error`, with what this call did before it.
fn stopped(
    ran: &[Request<'_>],
    told: &[String],
    failed: &str,
    mut error: ControlError,
) -> ControlError {
    use ComputerActionParam as A;
    if ran.is_empty() {
        return error;
    }
    let mut message = format!(
        "Actions 1 to {} of this call ran; don't repeat them. {failed}{}",
        ran.len(),
        error.message
    );
    let button = ran
        .iter()
        .rev()
        .map(|step| step.p.action)
        .find(|action| matches!(action, A::LeftMouseDown | A::LeftMouseUp));
    if button == Some(A::LeftMouseDown) {
        message.push_str("\nThe left button may still be down: let go with left_mouse_up.");
    }
    for said in told {
        message.push('\n');
        message.push_str(said);
    }
    error.message = message;
    error
}

struct Request<'a> {
    p: ComputerParams,
    control: &'a Control,
    cancel: &'a CancellationToken,
    real_input: bool,
    purpose: Option<String>,
    expect_seconds: Option<u64>,
    modifiers: Vec<String>,
    /// The window the input is for: keys go to it instead of the one clicked
    /// last, and it comes forward first.
    window: Option<i64>,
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
            window: None,
        })
    }

    fn display(&self) -> i64 {
        self.p.display_id.0
    }

    async fn run(&self) -> Result<Answer, ControlError> {
        use ComputerActionParam as A;
        match self.p.action {
            A::Screenshot => {
                Feedback::Screenshot { settle: false }
                    .read(self.control, self.display(), self.cancel)
                    .await
            }
            A::Zoom => Ok((Output::Content(self.zoom().await?), None)),
            A::CursorPosition => Ok((Output::Content(self.cursor_position().await?), None)),
            A::Wait => self.wait().await,
            _ => {
                Feedback::Input {
                    reply: self.send().await?,
                    image: self.p.screenshot.unwrap_or(true),
                }
                .read(self.control, self.display(), self.cancel)
                .await
            }
        }
    }

    /// Whether the action has what it needs, before any of its call runs.
    fn check(&self) -> Result<(), ControlError> {
        use ComputerActionParam as A;
        let (p, name) = (&self.p, self.p.action.as_ref());
        match p.action {
            A::LeftClick
            | A::RightClick
            | A::MiddleClick
            | A::DoubleClick
            | A::TripleClick
            | A::MouseMove
            | A::Scroll => {
                require_coordinate(p.coordinate, name)?;
            }
            A::LeftClickDrag => {
                require_coordinate(p.start_coordinate, "left_click_drag start")?;
                require_coordinate(p.coordinate, name)?;
            }
            A::Type => {
                require_text(p.text.clone(), name)?;
            }
            A::Key => {
                self.check_keys(KeyChord::parse_sequence)?;
            }
            A::HoldKey => {
                self.check_keys(KeyChord::parse)?;
                duration(p.duration, name, 10.0)?;
            }
            A::Wait => {
                duration(p.duration, name, 30.0)?;
            }
            A::LeftMouseDown | A::LeftMouseUp | A::Screenshot | A::Zoom | A::CursorPosition => {}
        }
        Ok(())
    }

    fn check_keys<T>(
        &self,
        parse: impl FnOnce(&str) -> Result<T, ParseError>,
    ) -> Result<(), ControlError> {
        let keys = require_text(self.p.text.clone(), self.p.action.as_ref())?;
        // A phone and Windows have keys of their own, such as home and win.
        if cfg!(target_os = "macos") && !u32::try_from(self.display()).is_ok_and(is_phone_handle) {
            parse(&keys).map_err(|error| ControlError::invalid(error.to_string()))?;
        }
        Ok(())
    }

    /// Sends the input and returns the app's reply to it.
    async fn send(&self) -> Result<Object, ControlError> {
        use ComputerActionParam as A;
        match self.p.action {
            A::LeftClick | A::RightClick | A::MiddleClick | A::DoubleClick | A::TripleClick => {
                self.click().await
            }
            A::MouseMove => self.mouse_move().await,
            A::LeftClickDrag => self.drag().await,
            A::LeftMouseDown | A::LeftMouseUp => self.mouse_button().await,
            A::HoldKey => self.hold_key().await,
            A::Scroll => self.scroll().await,
            A::Type => self.keyboard(ControlMethod::Type).await,
            A::Key => self.keyboard(ControlMethod::Key).await,
            A::Screenshot | A::Zoom | A::CursorPosition | A::Wait => {
                Err(ControlError::invalid("this action takes no input"))
            }
        }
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
                &self.in_window(ClickRequest {
                    display_id: self.display(),
                    x,
                    y,
                    button: button.to_string(),
                    count,
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                }),
                self.cancel,
            )
            .await
    }

    fn in_window<T>(&self, request: T) -> InWindow<T> {
        InWindow {
            request,
            window_id: self.window,
        }
    }

    async fn mouse_move(&self) -> Result<Object, ControlError> {
        let (x, y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        self.control
            .call_cancellable_wait(
                ControlMethod::Move,
                &self.in_window(MoveRequest {
                    display_id: self.display(),
                    x,
                    y,
                    modifiers: self.modifiers.clone(),
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                }),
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
                &self.in_window(DragRequest {
                    display_id: self.display(),
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                }),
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
                &self.in_window(MouseButtonRequest {
                    display_id: self.display(),
                    modifiers: self.modifiers.clone(),
                    real_input: self.real_input,
                    x,
                    y,
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                }),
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
                &self.in_window(ScrollRequest {
                    display_id: self.display(),
                    x,
                    y,
                    delta_x: dx,
                    delta_y: dy,
                    modifiers: self.modifiers.clone(),
                    purpose: self.purpose.clone(),
                    expect_seconds: self.expect_seconds,
                }),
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
                            window_id: self.window,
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
                            window_id: self.window,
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

    /// Runs here, so it first calls the app, which else ends a display the
    /// agent said it had finished.
    async fn wait_only(&self) -> Result<f64, ControlError> {
        let seconds = duration(self.p.duration, "wait", 30.0)?;
        let request = DisplayOnlyRequest {
            display_id: self.display(),
        };
        self.control
            .call_cancellable(ControlMethod::CursorPosition, &request, self.cancel)
            .await
            .ok();
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(ControlError::cancelled()),
            () = tokio::time::sleep(Duration::from_secs_f64(seconds)) => {}
        }
        Ok(seconds)
    }

    async fn wait(&self) -> Result<Answer, ControlError> {
        let seconds = self.wait_only().await?;
        let waited = text(format!("Waited {seconds} s."));
        if !self.p.screenshot.unwrap_or(true) {
            return Ok((Output::Content(vec![waited]), None));
        }
        let shot = Feedback::Screenshot { settle: true }
            .read(self.control, self.display(), self.cancel)
            .await;
        match shot {
            Ok((Output::Content(mut content), pending)) => {
                content.insert(0, waited);
                Ok((Output::Content(content), pending))
            }
            Ok(answer) => Ok(answer),
            Err(_) if self.cancel.is_cancelled() => Err(ControlError::cancelled()),
            Err(e) if matches!(e.code_kind(), ErrorCode::NotFound | ErrorCode::Ended) => Err(e),
            Err(e) => {
                let note = text(format!("No screenshot: {}.", e.message));
                Ok((Output::Content(vec![waited, note]), None))
            }
        }
    }
}
