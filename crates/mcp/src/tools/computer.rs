use super::args::{
    Args, duration, parse_expect_seconds, parse_purpose, require_coordinate, require_text,
};
use super::windows::strayed_note;
use super::{image, text};
use crate::control::{Control, ControlError, Object};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::time::Duration;

const ACTIONS: &[&str] = &[
    "screenshot",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "mouse_move",
    "left_click_drag",
    "left_mouse_down",
    "left_mouse_up",
    "scroll",
    "type",
    "key",
    "hold_key",
    "cursor_position",
    "zoom",
    "wait",
];

pub(super) async fn computer(a: &Args<'_>, control: &Control) -> Result<Vec<Value>, ControlError> {
    let request = Request::parse(a, control)?;
    let done = match request.run().await? {
        Step::Reply(content) => return Ok(content),
        Step::Done(done) => done,
    };
    request.follow_up(done).await
}

/// What an action told the app's reply: how it went in, and for how long
/// the app waited on the user.
#[derive(Default)]
struct Done {
    /// What the app said about how an action went in, as beside the user's
    /// window in their front app (#110).
    note: Option<Value>,
    route: Option<String>,
    waited: Option<f64>,
}

enum Step {
    /// The action ran; a screenshot or settle follows.
    Done(Done),
    /// The action answers by itself, with no follow-up.
    Reply(Vec<Value>),
}

/// A `computer` call with every argument checked, before anything runs.
struct Request<'a> {
    a: &'a Args<'a>,
    control: &'a Control,
    display: i64,
    action: String,
    real_input: bool,
    want_shot: bool,
    coordinate: Option<(f64, f64)>,
    text_arg: Option<String>,
    via_input_method: bool,
    input_source: Option<String>,
    purpose: Option<String>,
    expect_seconds: Option<u64>,
    modifiers: Vec<String>,
}

impl<'a> Request<'a> {
    fn parse(a: &'a Args<'a>, control: &'a Control) -> Result<Self, ControlError> {
        let display = a.require_int("display_id")?;
        let action = a
            .one_of("action", ACTIONS)?
            .ok_or_else(|| ControlError::invalid("action is required"))?;
        let real_input = a.bool("real_input")?.unwrap_or(false);
        if real_input && matches!(action.as_str(), "right_click" | "middle_click") {
            return Err(ControlError::invalid(
                agent_screen_model::real_click::NO_MENU_CLICK,
            ));
        }
        if real_input && !agent_screen_model::real_click::takes_real_input(&action) {
            return Err(ControlError::invalid(
                "real_input applies to left_click, double_click, triple_click, left_click_drag and left_mouse_down only",
            ));
        }
        // Parsed before the action runs: a bad argument must fail first.
        let want_shot = action == "screenshot" || a.bool("screenshot")?.unwrap_or(true);
        let coordinate = a.coordinate("coordinate")?;
        let text_arg = a.string("text")?;
        let via_input_method = a.flag("via_input_method");
        let input_source = a.string("input_source")?;
        let purpose = parse_purpose(a)?;
        let expect_seconds = parse_expect_seconds(a)?;
        let modifiers = text_arg
            .as_deref()
            .unwrap_or_default()
            .split('+')
            .filter(|p| !p.is_empty())
            .map(String::from)
            .collect();
        Ok(Self {
            a,
            control,
            display,
            action,
            real_input,
            want_shot,
            coordinate,
            text_arg,
            via_input_method,
            input_source,
            purpose,
            expect_seconds,
            modifiers,
        })
    }

    /// Whether the app waits for the display to settle after the action.
    fn settles(&self) -> bool {
        self.action != "screenshot"
    }

    /// The call's parameters with the intent the session declared.
    fn with_intent(&self, mut params: Value) -> Value {
        if let Some(p) = &self.purpose {
            params["purpose"] = json!(p);
        }
        if let Some(s) = self.expect_seconds {
            params["expectSeconds"] = json!(s);
        }
        params
    }

    async fn run(&self) -> Result<Step, ControlError> {
        match self.action.as_str() {
            "screenshot" => Ok(Step::Done(Done::default())),
            "left_click" | "right_click" | "middle_click" | "double_click" | "triple_click" => {
                self.click().await
            }
            "mouse_move" => self.mouse_move().await,
            "left_click_drag" => self.drag().await,
            "left_mouse_down" | "left_mouse_up" => self.mouse_button().await,
            "hold_key" => self.hold_key().await,
            "zoom" => self.zoom().await,
            "cursor_position" => self.cursor_position().await,
            "scroll" => self.scroll().await,
            "type" => self.keyboard("type").await,
            "key" => self.keyboard("key").await,
            _ => self.wait().await,
        }
    }

    async fn click(&self) -> Result<Step, ControlError> {
        let (x, y) = require_coordinate(self.coordinate, &self.action)?;
        let button = match self.action.as_str() {
            "right_click" => "right",
            "middle_click" => "middle",
            _ => "left",
        };
        let count = match self.action.as_str() {
            "double_click" => 2,
            "triple_click" => 3,
            _ => 1,
        };
        let result = self
            .control
            .call(
                "click",
                self.with_intent(json!({ "displayId": self.display, "x": x, "y": y, "button": button, "count": count, "modifiers": self.modifiers, "realInput": self.real_input })),
            )
            .await?;
        Ok(Step::Done(Done {
            note: result.get("note").cloned(),
            route: route_of(&result),
            waited: result.get("waitedSeconds").and_then(Value::as_f64),
        }))
    }

    async fn mouse_move(&self) -> Result<Step, ControlError> {
        let (x, y) = require_coordinate(self.coordinate, &self.action)?;
        self.control
            .call(
                "move",
                self.with_intent(json!({ "displayId": self.display, "x": x, "y": y })),
            )
            .await?;
        Ok(Step::Done(Done::default()))
    }

    async fn drag(&self) -> Result<Step, ControlError> {
        let (from_x, from_y) = require_coordinate(
            self.a.coordinate("start_coordinate")?,
            "left_click_drag start",
        )?;
        let (to_x, to_y) = require_coordinate(self.coordinate, &self.action)?;
        let result = self
            .control
            .call(
                "drag",
                self.with_intent(json!({ "displayId": self.display, "fromX": from_x, "fromY": from_y, "toX": to_x, "toY": to_y, "modifiers": self.modifiers, "realInput": self.real_input })),
            )
            .await?;
        Ok(Step::Done(Done {
            route: route_of(&result),
            ..Done::default()
        }))
    }

    async fn mouse_button(&self) -> Result<Step, ControlError> {
        let method = if self.action == "left_mouse_down" {
            "mouseDown"
        } else {
            "mouseUp"
        };
        let mut params = self.with_intent(
            json!({ "displayId": self.display, "modifiers": self.modifiers, "realInput": self.real_input }),
        );
        if let Some((x, y)) = self.coordinate {
            params["x"] = json!(x);
            params["y"] = json!(y);
        }
        self.control.call(method, params).await?;
        Ok(Step::Done(Done::default()))
    }

    async fn hold_key(&self) -> Result<Step, ControlError> {
        self.control
            .call(
                "holdKey",
                self.with_intent(json!({
                    "displayId": self.display,
                    "keys": require_text(self.text_arg.clone(), "hold_key")?,
                    "seconds": duration(self.a, "hold_key", 10.0)?
                })),
            )
            .await?;
        Ok(Step::Done(Done::default()))
    }

    async fn zoom(&self) -> Result<Step, ControlError> {
        let display = self.display;
        let region = self
            .a
            .0
            .get("region")
            .cloned()
            .ok_or_else(|| ControlError::invalid("region is required for zoom"))?;
        let shot = self
            .control
            .call(
                "screenshot",
                json!({ "displayId": display, "region": region }),
            )
            .await?;
        let get = |key: &str| shot.get(key).cloned().unwrap_or(Value::Null);
        Ok(Step::Reply(vec![
            text(format!(
                "{}×{} zoom of region {region} on display {display}. Its pixels are not screen coordinates.{}",
                get("width"),
                get("height"),
                strayed_note(&shot)
            )),
            image(&get("data"), &get("mimeType")),
        ]))
    }

    async fn cursor_position(&self) -> Result<Step, ControlError> {
        let at = self
            .control
            .call("cursorPosition", json!({ "displayId": self.display }))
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
        let (x, y) = require_coordinate(self.coordinate, &self.action)?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a scroll amount counts wheel lines, far below 2^53"
        )]
        let amount = self.a.int("scroll_amount")?.unwrap_or(3) as f64;
        let direction = self
            .a
            .one_of("scroll_direction", &["up", "down", "left", "right"])?;
        // Line-based wheel deltas: positive scrolls content up/left into view.
        let (dx, dy) = match direction.as_deref().unwrap_or("down") {
            "down" => (0.0, -amount),
            "up" => (0.0, amount),
            "right" => (-amount, 0.0),
            _ => (amount, 0.0),
        };
        self.control
            .call(
                "scroll",
                self.with_intent(json!({ "displayId": self.display, "x": x, "y": y, "deltaX": dx, "deltaY": dy, "modifiers": self.modifiers })),
            )
            .await?;
        Ok(Step::Done(Done::default()))
    }

    /// Type text or press keys, through the app's `type` or `key` method.
    async fn keyboard(&self, method: &str) -> Result<Step, ControlError> {
        let mut params = json!({
            "displayId": self.display,
            "viaInputMethod": self.via_input_method,
            "inputSource": self.input_source,
        });
        // `key` reads the chord from `keys`, `type` the text from `text`.
        let field = if method == "key" { "keys" } else { "text" };
        params[field] = json!(require_text(self.text_arg.clone(), method)?);
        let reply = self.control.call(method, self.with_intent(params)).await?;
        Ok(Step::Done(Done {
            note: reply.get("note").cloned(),
            ..Done::default()
        }))
    }

    async fn wait(&self) -> Result<Step, ControlError> {
        let seconds = duration(self.a, "wait", 30.0)?;
        tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
        Ok(Step::Reply(vec![text(format!("Waited {seconds} s."))]))
    }

    /// After an action the app waits until the display stops changing, so
    /// the screenshot shows the result: no fixed delay, up to 1.5 s. Without
    /// a screenshot it still waits, so the next call sees the result too.
    async fn follow_up(&self, done: Done) -> Result<Vec<Value>, ControlError> {
        let display = self.display;
        let settle = self.settles();
        let followed = self
            .control
            .call(
                if self.want_shot {
                    "screenshot"
                } else {
                    "settle"
                },
                json!({ "displayId": display, "settle": settle, "news": true }),
            )
            .await;
        let shot = match followed {
            Ok(shot) => shot,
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
        let get = |key: &str| shot.get(key).cloned().unwrap_or(Value::Null);
        let mut header = if self.want_shot {
            format!(
                "{}×{} screenshot of display {display}.",
                get("width"),
                get("height")
            )
        } else {
            format!("Done on display {display}, without a screenshot.")
        };
        add_route_and_wait(&mut header, &done);
        header.push_str(&strayed_note(&shot));
        add_note(&mut header, done.note.as_ref().and_then(Value::as_str));
        // What the click showed about its app's pop-ups: one that closed at
        // once because the app works in the background (ADR 0028).
        add_note(&mut header, shot.get("popupNote").and_then(Value::as_str));
        if !self.want_shot {
            return Ok(vec![text(header)]);
        }
        Ok(vec![text(header), image(&get("data"), &get("mimeType"))])
    }
}

/// The input route the app used, when it said.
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
