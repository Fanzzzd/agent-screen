use super::args::{duration, parse_expect_seconds, require_coordinate, require_text};
use super::schema::computer::{ComputerActionParam, ComputerParams, ScrollDirectionParam};
use super::windows::strayed_note;
use super::{reply_image, text};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    ClickRequest, ControlMethod, DisplayOnlyRequest, DragRequest, FollowUpRequest, HoldKeyRequest,
    KeyRequest, MouseButtonRequest, MoveRequest, ScrollRequest, TypeRequest, ZoomScreenshotRequest,
};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) async fn computer(
    p: ComputerParams,
    purpose: Option<String>,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Vec<Value>, ControlError> {
    let request = Request::parse(p, purpose, control, cancel)?;
    let done = match request.run().await? {
        Step::Reply(content) => return Ok(content),
        Step::Done(done) => done,
    };
    request.follow_up(done).await
}

#[derive(Default)]
struct Done {
    /// What the app said about how an action went in, as beside the user's
    /// window in their front app (#110).
    note: Option<Value>,
    route: Option<String>,
    waited: Option<f64>,
}

impl Done {
    fn from_result(result: &Object) -> Self {
        Self {
            note: result.get("note").cloned(),
            route: route_of(result),
            waited: result.get("waitedSeconds").and_then(Value::as_f64),
        }
    }
}

enum Step {
    /// The action ran; a screenshot or settle follows.
    Done(Done),
    /// The action answers by itself, with no follow-up.
    Reply(Vec<Value>),
}

struct Request<'a> {
    p: ComputerParams,
    control: &'a Control,
    cancel: &'a CancellationToken,
    real_input: bool,
    want_shot: bool,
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
        // Parsed before the action runs: a bad argument must fail first.
        let want_shot = p.action == ComputerActionParam::Screenshot || p.screenshot.unwrap_or(true);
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
            want_shot,
            purpose,
            expect_seconds,
            modifiers,
        })
    }

    fn display(&self) -> i64 {
        self.p.display_id.0
    }

    fn settles(&self) -> bool {
        self.p.action != ComputerActionParam::Screenshot
    }

    async fn run(&self) -> Result<Step, ControlError> {
        use ComputerActionParam as A;
        match self.p.action {
            A::Screenshot => Ok(Step::Done(Done::default())),
            A::LeftClick | A::RightClick | A::MiddleClick | A::DoubleClick | A::TripleClick => {
                self.click().await
            }
            A::MouseMove => self.mouse_move().await,
            A::LeftClickDrag => self.drag().await,
            A::LeftMouseDown | A::LeftMouseUp => self.mouse_button().await,
            A::HoldKey => self.hold_key().await,
            A::Zoom => self.zoom().await,
            A::CursorPosition => self.cursor_position().await,
            A::Scroll => self.scroll().await,
            A::Type => self.keyboard(ControlMethod::Type).await,
            A::Key => self.keyboard(ControlMethod::Key).await,
            A::Wait => self.wait().await,
        }
    }

    async fn click(&self) -> Result<Step, ControlError> {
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
        let result = self
            .control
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
            .await?;
        Ok(Step::Done(Done::from_result(&result)))
    }

    async fn mouse_move(&self) -> Result<Step, ControlError> {
        let (x, y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        let result = self
            .control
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
            .await?;
        Ok(Step::Done(Done::from_result(&result)))
    }

    async fn drag(&self) -> Result<Step, ControlError> {
        let (from_x, from_y) =
            require_coordinate(self.p.start_coordinate, "left_click_drag start")?;
        let (to_x, to_y) = require_coordinate(self.p.coordinate, self.p.action.as_ref())?;
        let result = self
            .control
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
            .await?;
        Ok(Step::Done(Done {
            route: route_of(&result),
            ..Done::default()
        }))
    }

    async fn mouse_button(&self) -> Result<Step, ControlError> {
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
            .await?;
        Ok(Step::Done(Done::default()))
    }

    async fn hold_key(&self) -> Result<Step, ControlError> {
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
            .await?;
        Ok(Step::Done(Done::default()))
    }

    async fn zoom(&self) -> Result<Step, ControlError> {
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
        Ok(Step::Reply(content))
    }

    async fn cursor_position(&self) -> Result<Step, ControlError> {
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
        Ok(Step::Reply(vec![text(match (at.get("x"), at.get("y")) {
            (Some(x), Some(y)) => format!("The pointer is at ({x}, {y}) in screenshot pixels."),
            _ if at.get("onDisplay") == Some(&Value::Bool(false)) => at
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("The pointer is currently on another display.")
                .to_string(),
            _ => "No pointer yet: nothing has clicked or moved on this display.".into(),
        })]))
    }

    async fn scroll(&self) -> Result<Step, ControlError> {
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
            .await?;
        Ok(Step::Done(Done::default()))
    }

    async fn keyboard(&self, method: ControlMethod) -> Result<Step, ControlError> {
        let text = require_text(self.p.text.clone(), method.as_ref())?;
        let via_input_method = self.p.via_input_method.unwrap_or(false);
        let reply = match method {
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
                    .await?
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
                    .await?
            }
        };
        Ok(Step::Done(Done {
            note: reply.get("note").cloned(),
            ..Done::default()
        }))
    }

    async fn wait(&self) -> Result<Step, ControlError> {
        let seconds = duration(self.p.duration, "wait", 30.0)?;
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(ControlError::cancelled()),
            () = tokio::time::sleep(Duration::from_secs_f64(seconds)) => {}
        }
        Ok(Step::Reply(vec![text(format!("Waited {seconds} s."))]))
    }

    async fn follow_up(&self, done: Done) -> Result<Vec<Value>, ControlError> {
        if self.cancel.is_cancelled() {
            return Err(ControlError::cancelled());
        }
        let display = self.display();
        let settle = self.settles();
        let followed = self
            .control
            .call_cancellable(
                if self.want_shot {
                    ControlMethod::Screenshot
                } else {
                    ControlMethod::Settle
                },
                &FollowUpRequest {
                    display_id: display,
                    settle,
                    news: true,
                },
                self.cancel,
            )
            .await;
        let shot = match followed {
            Ok(shot) => shot,
            Err(error) if self.cancel.is_cancelled() => return Err(error),
            // The screenshot is the action itself: nothing ran.
            Err(error) if !settle => return Err(error),
            // The action ran: say so, or the agent repeats it.
            Err(error) => {
                let mut header = format!(
                    "Done on display {display}. The action ran, but the follow-up {} failed: {}.",
                    if self.want_shot {
                        "screenshot"
                    } else {
                        "settle"
                    },
                    error.message
                );
                add_route_and_wait(&mut header, &done);
                add_note(&mut header, done.note.as_ref().and_then(Value::as_str));
                header.push_str(" Do not repeat the action; take a screenshot to see the result.");
                return Ok(vec![text(header)]);
            }
        };
        let mut header = if self.want_shot {
            let width = shot.get("width").unwrap_or(&Value::Null);
            let height = shot.get("height").unwrap_or(&Value::Null);
            format!("{width}×{height} screenshot of display {display}.")
        } else {
            format!("Done on display {display}, without a screenshot.")
        };
        add_route_and_wait(&mut header, &done);
        header.push_str(&strayed_note(&shot));
        add_note(&mut header, done.note.as_ref().and_then(Value::as_str));
        // What the click showed about its app's pop-ups: one that closed at
        // once because the app works in the background (ADR 0028).
        add_note(&mut header, shot.get("popupNote").and_then(Value::as_str));
        let mut content = vec![text(header)];
        if self.want_shot
            && let Some(img) = reply_image(&shot)
        {
            content.push(img);
        }
        Ok(content)
    }
}

fn route_of(result: &Object) -> Option<String> {
    result
        .get("route")
        .and_then(Value::as_str)
        .map(String::from)
}

fn add_route_and_wait(header: &mut String, done: &Done) {
    if let Some(route) = &done.route {
        write!(header, " Input route: {route}.").ok();
    }
    if let Some(waited) = done.waited {
        write!(
            header,
            " The request waited {waited} s for the user's answer."
        )
        .ok();
    }
}

fn add_note(header: &mut String, note: Option<&str>) {
    if let Some(note) = note {
        header.push(' ');
        header.push_str(note);
    }
}
