//! `operate`: opens an app, runs steps in it and shows the window in front,
//! in one call. Where the work happens and when the display ends are the
//! server's to keep, so the model spends its turns on the task alone.

use super::args::decode;
use super::elements::{ReadResult, format_menu_reply, put_first, send, window_state};
use super::feedback::Feedback;
use super::schema::computer::{ComputerActionParam, ComputerParams, NextAction};
use super::schema::elements::{ActOnElementParams, ElementActionParam};
use super::schema::operate::{Do, OperateParams, Place, Step};
use super::schema::parameters::{Coordinate, DisplayIdParam, WindowIdParam, tree_scope};
use super::{Output, computer, displays, text, windows};
use crate::control::{Control, ControlError, Object, Operating};
use crate::protocol::{
    ControlMethod, DisplayOnlyRequest, ElementActionRequest, FindElementRequest, OwnWindowRequest,
};
use crate::session::Session;
use serde::Deserialize as _;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub(super) async fn operate(
    p: OperateParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let mut display = None;
    let mut done = run(p, &mut display, session, control, cancel).await;
    if let Err(error) = &mut done {
        if error.code == "ended" {
            control.operates_nowhere(&session.key);
            error.message += ". operate makes one itself when you give app";
        } else if error.queue.is_none()
            && !over(error)
            && let Some(display) = display
        {
            end_later(display, &mut Output::Content(Vec::new()), control, cancel).await;
        }
    }
    done
}

/// `on` is the display to end if the call fails: one `operate` made or worked
/// on, never one that only another tool uses.
async fn run(
    p: OperateParams,
    on: &mut Option<i64>,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    if p.open.is_some() && p.app.is_none() {
        return Err(ControlError::invalid(
            "give app with open: the app that opens it",
        ));
    }
    let steps = p.steps.unwrap_or_default();
    let window = p.window.filter(|_| p.open.is_none());
    let mut at = match (p.app, window, control.operating(&session.key)) {
        (_, Some(window), at) => find(window, at, on, session, control, cancel).await?,
        (Some(app), _, at) => {
            let (display, made) = windows::own_display(session, control, cancel).await?;
            let worked_on = at.is_some_and(|at| at.display == display);
            *on = (is_new(&made) || worked_on).then_some(display);
            let what = (app, p.open);
            open_on(display, what, p.user_instruction, session, control, cancel).await?
        }
        (None, None, Some(at)) => at,
        (None, None, None) => {
            return Err(ControlError::invalid(
                "give app: this session has no window open yet",
            ));
        }
    };
    *on = Some(at.display);
    control.operates(&session.key, at);
    let run = Run {
        display: at.display,
        control,
        cancel,
    };
    let mut told = Vec::new();
    let mut stopped = None;
    let mut menu = None;
    let total = steps.len();
    let mut done = 0;
    for (i, step) in steps.into_iter().enumerate() {
        let n = i + 1;
        let what = step.r#do;
        let name = what.as_ref();
        let edits = what == Do::Set && (step.element.is_some() || step.name.is_some());
        let reply = match run.step(at.window, step).await {
            Ok(reply) => reply,
            Err(error) if error.queue.is_some() || over(&error) => {
                return Err(ran_before(error, i));
            }
            Err(error) => {
                let failed = format!("Step {n} ({name}) failed: {}", error.message);
                stopped = Some(ran(i) + &failed);
                break;
            }
        };
        if let Some(note) = reply.get("note").and_then(Value::as_str) {
            told.push(format!("Step {n} ({name}): {note}"));
        }
        done = n;
        if opened_menu(&reply) {
            menu = Some(reply);
            if n < total {
                stopped = Some(ran(n) + "Stopped there: a menu opened.");
            }
            break;
        }
        if !edits || n == total {
            run.settle().await.map_err(|error| ran_before(error, n))?;
        }
        if n < total {
            let front = run.front().await.map_err(|error| ran_before(error, n))?;
            if front == Some(at.window) {
                at.front = front;
            }
            if front != at.front {
                let why = front.map_or("the window closed", |_| "another window came up");
                stopped = Some(format!("{}Stopped there: {why}.", ran(n)));
                break;
            }
        }
    }
    let seen = run.look(at, menu, session).await;
    if !matches!(seen, Ok((_, Some(_)))) && done > 0 {
        stopped.get_or_insert_with(|| ran(done).trim_end().to_string());
    }
    told.extend(stopped);
    let (mut output, now) = seen.map_err(|mut error| {
        told.push(std::mem::take(&mut error.message));
        error.message = told.join("\n");
        error
    })?;
    match now {
        Some(now) => control.operates(&session.key, now),
        None => control.operates_nowhere(&session.key),
    }
    if let Output::Content(content) = &mut output
        && !told.is_empty()
    {
        put_first(content, &mut None, told.join("\n"));
    }
    end_later(at.display, &mut output, control, cancel).await;
    Ok(output)
}

/// Has the display end by itself once nothing uses it.
async fn end_later(
    display: i64,
    output: &mut Output,
    control: &Control,
    cancel: &CancellationToken,
) {
    let keep = super::schema::apps::DispositionParam::Keep;
    displays::finish(display, keep, output, control, cancel).await;
}

fn ran(steps: usize) -> String {
    match steps {
        0 => String::new(),
        1 => "Step 1 ran; don't repeat it. ".to_string(),
        n => format!("Steps 1 to {n} ran; don't repeat them. "),
    }
}

fn ran_before(mut error: ControlError, steps: usize) -> ControlError {
    error.message = ran(steps) + &error.message;
    error
}

/// Whether the display or the user's control of it leaves nothing to show.
fn over(error: &ControlError) -> bool {
    matches!(
        error.code.as_str(),
        "ended" | "takeover" | "unavailable" | "cancelled"
    )
}

fn opened_menu(reply: &Object) -> bool {
    reply.get("menu").is_some_and(Value::is_string)
        || reply.get("menuOpened") == Some(&Value::Bool(true))
        || reply.get("popup").is_some_and(|v| v["windowId"].is_u64())
}

/// Whether `create_display` made the display for this call.
fn is_new(made: &Value) -> bool {
    made["reused"] != true
}

/// The display of this session that has `window`: the one it worked on last,
/// `at`, or another.
async fn find(
    window: i64,
    at: Option<Operating>,
    on: &mut Option<i64>,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Operating, ControlError> {
    *on = at.map(|at| at.display);
    let mut displays: Vec<i64> = on.iter().copied().collect();
    let mut asked = false;
    loop {
        for &display in &displays {
            let windows = match listed(control, display, cancel).await {
                Err(error) if error.code == "ended" && !asked => continue,
                windows => windows?,
            };
            if windows.contains(&window) {
                let front = windows.first().copied();
                return Ok(Operating {
                    display,
                    window,
                    front,
                });
            }
        }
        if asked {
            return Err(ControlError::new(
                "not_found",
                format!(
                    "window {window} is not on a display of this session, so no step ran. Give app instead"
                ),
            ));
        }
        asked = true;
        let (latest, made) = windows::own_display(session, control, cancel).await?;
        if is_new(&made) {
            *on = Some(latest);
        }
        let others = made["displays"].as_array().into_iter().flatten();
        displays = std::iter::once(latest)
            .chain(
                others
                    .filter_map(|d| d["display_id"].as_i64())
                    .filter(|&id| id != latest),
            )
            .collect();
    }
}

/// The window of `app` that this session already has, in front on `display`
/// or else on another of its displays.
async fn own_window(
    display_id: i64,
    app: &str,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Option<Operating>, ControlError> {
    let request = OwnWindowRequest {
        display_id,
        own_window_of: app.into(),
    };
    let reply = control
        .call_cancellable(ControlMethod::LaunchApp, &request, cancel)
        .await?;
    let found = reply.get("window").and_then(|w| w["windowId"].as_i64());
    let Some(window) = found else {
        return Ok(None);
    };
    let display = reply
        .get("displayId")
        .and_then(Value::as_i64)
        .unwrap_or(display_id);
    let front = front_of(control, display, cancel).await?;
    Ok(Some(Operating {
        display,
        window,
        front,
    }))
}

/// What to do when the running app's windows are all on the user's screen
/// and it opens no other.
const ON_USERS_SCREEN: &str = "The app is running, its window is on the user's screen and it opens no second one; nothing was moved. If the user told you in this chat to take that window, call operate again with the app and user_instruction, their words quoted exactly. Otherwise call place_window with the app's name, which asks the user as their Autonomy Mode requires, and then operate again.";

/// Puts `app` on this session's display: the user's open window when they
/// asked for work in it, else the one the session already has there, else a
/// window of its own.
async fn open_on(
    display: i64,
    (app, open): (String, Option<String>),
    user_instruction: Option<String>,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Operating, ControlError> {
    let args = |value: Value| -> Object { value.as_object().cloned().unwrap_or_default() };
    if user_instruction.is_none()
        && open.is_none()
        && let Some(at) = own_window(display, &app, control, cancel).await?
    {
        return Ok(at);
    }
    let opened = if user_instruction.is_some() && open.is_none() {
        let args = args(
            json!({ "display_id": display, "app": app, "user_instruction": user_instruction }),
        );
        let placed = windows::place_window(decode(&args)?, None, session, control, cancel);
        match placed.await?.0 {
            Output::Object(out) | Output::ObjectWithImage(out, _) => out,
            Output::Content(_) => Value::Null,
        }
    } else {
        let args = args(json!({ "display_id": display, "app": app, "open": open }));
        match windows::launch_app(decode(&args)?, session, control, cancel).await? {
            Output::Object(out) | Output::ObjectWithImage(out, _) => out,
            Output::Content(_) => Value::Null,
        }
    };
    let window = opened["windowId"]
        .as_i64()
        .or_else(|| opened["window"]["windowId"].as_i64())
        .ok_or_else(|| {
            let on_users_screen = matches!(
                opened["reason"].as_str(),
                Some("no_new_window" | "menus_unreadable")
            ) && opened["windowsOn"].is_null()
                && opened["turns"].is_null();
            let why = match opened["note"].as_str() {
                Some(_) if on_users_screen => ON_USERS_SCREEN,
                note => note.unwrap_or_default(),
            };
            let said = format!("{app} shows no window yet, so no step ran. {why}");
            ControlError::new("not_found", said.trim_end())
        })?;
    let front = front_of(control, display, cancel).await?;
    Ok(Operating {
        display,
        window,
        front,
    })
}

async fn listed(
    control: &Control,
    display_id: i64,
    cancel: &CancellationToken,
) -> Result<Vec<i64>, ControlError> {
    let request = DisplayOnlyRequest { display_id };
    let reply = control
        .call_cancellable(ControlMethod::ListWindows, &request, cancel)
        .await?;
    let windows = reply.get("windows").and_then(Value::as_array);
    Ok(windows
        .into_iter()
        .flatten()
        .filter_map(|w| w["windowId"].as_i64())
        .collect())
}

async fn front_of(
    control: &Control,
    display: i64,
    cancel: &CancellationToken,
) -> Result<Option<i64>, ControlError> {
    Ok(listed(control, display, cancel).await?.first().copied())
}

/// How often to read a window seen for the first time while a page in it is
/// still filling in, and how long apart.
const FILLING_LOOKS: u32 = 5;
const FILLING_WAIT: Duration = Duration::from_millis(100);

async fn show(
    at: Operating,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let key = (at.display, at.window, tree_scope(None, None));
    let first = control.last_tree(at.display, at.window, key.2).is_none();
    let mut looks = if first { FILLING_LOOKS } else { 1 };
    let (content, pending) = loop {
        looks -= 1;
        let read = ReadResult::Operate(session);
        let (content, pending) = window_state(control, key, true, read, cancel).await?;
        let filling = pending
            .as_ref()
            .is_some_and(|p| is_filling_in(&p.seen.snapshot.tree));
        if looks == 0 || !filling {
            break (content, pending);
        }
        tokio::time::sleep(FILLING_WAIT).await;
    };
    let mut output = Output::Content(content);
    if let Some(pending) = pending {
        pending.finish(control, &mut output);
    }
    Ok(output)
}

fn on_element(
    at: Operating,
    element: i64,
    action: ElementActionParam,
    value: Option<String>,
) -> ActOnElementParams {
    ActOnElementParams {
        display_id: DisplayIdParam(at.display),
        window_id: WindowIdParam(at.window),
        element,
        action,
        value,
        real_input: None,
        result: None,
        image: None,
        root: None,
        max_depth: None,
        expect_seconds: None,
        turn: None,
        purpose: None,
        in_seconds: None,
        at_step_end: None,
    }
}

struct Run<'a> {
    display: i64,
    control: &'a Control,
    cancel: &'a CancellationToken,
}

impl Run<'_> {
    /// What the model sees after its steps, and where the next ones go:
    /// nowhere once no window is left.
    async fn look(
        &self,
        mut at: Operating,
        menu: Option<Object>,
        session: &Session,
    ) -> Result<(Output, Option<Operating>), ControlError> {
        let (control, cancel) = (self.control, self.cancel);
        if let Some(listed) = menu.as_ref().and_then(format_menu_reply) {
            return Ok((listed, Some(at)));
        }
        if let Some(reply) = menu {
            let request = on_element(at, 0, ElementActionParam::Press, None);
            let shown = Feedback::Element {
                request: &request,
                reply,
            };
            let (mut output, pending) = shown.read(control, at.display, cancel).await?;
            if let Some(pending) = pending {
                pending.finish(control, &mut output);
            }
            return Ok((output, Some(at)));
        }
        let here = self.windows().await?;
        let Some(front) = here.first().copied() else {
            let none = "No window is open on the display now. Give app to open one.";
            return Ok((Output::Content(vec![text(none)]), None));
        };
        if Some(front) != at.front || !here.contains(&at.window) {
            at.window = front;
            at.front = Some(front);
        }
        Ok((show(at, session, control, cancel).await?, Some(at)))
    }

    async fn windows(&self) -> Result<Vec<i64>, ControlError> {
        listed(self.control, self.display, self.cancel).await
    }

    async fn front(&self) -> Result<Option<i64>, ControlError> {
        front_of(self.control, self.display, self.cancel).await
    }

    async fn settle(&self) -> Result<(), ControlError> {
        let request = DisplayOnlyRequest {
            display_id: self.display,
        };
        self.control
            .call_cancellable(ControlMethod::Settle, &request, self.cancel)
            .await
            .map(|_| ())
    }

    async fn step(&self, window: i64, mut step: Step) -> Result<Object, ControlError> {
        use ComputerActionParam as A;
        use ElementActionParam as E;
        let drag = step.r#do == Do::Drag;
        if !drag && step.to_name.is_some() {
            return Err(ControlError::invalid("only drag takes to_name"));
        }
        let unnamed = match step.r#do {
            Do::Key => Some(
                "key goes to the field that has focus, so it takes no name. Click the field in a step before it",
            ),
            Do::Wait => Some("wait only lets seconds pass, so it takes no name"),
            _ => None,
        };
        if let Some(why) = unnamed.filter(|_| step.name.is_some()) {
            return Err(ControlError::invalid(why));
        }
        if let Some(name) = step.name.take() {
            if step.element.is_some() || step.at.is_some() {
                return Err(ControlError::invalid("give one of element, name and at"));
            }
            step.element = Some(self.named(window, &name, drag).await?);
        }
        if let Some(name) = step.to_name.take() {
            if step.to_element.is_some() || step.to.is_some() {
                return Err(ControlError::invalid(
                    "give one of to_element, to_name and to",
                ));
            }
            step.to_element = Some(self.named(window, &name, drag).await?);
        }
        let action = match (step.r#do, step.element) {
            (Do::Click, Some(_)) => Some(E::Press),
            (Do::DoubleClick, Some(_)) => Some(E::DoubleClick),
            (Do::RightClick, Some(_)) => Some(E::RightClick),
            (Do::Set, Some(_)) => Some(E::SetValue),
            (Do::Type, Some(_)) => Some(E::InsertText),
            (Do::Set, None) => return Err(ControlError::invalid("set needs element")),
            (Do::Hover, None) if step.at.is_none() => {
                return Err(ControlError::invalid("hover needs element or at"));
            }
            _ => None,
        };
        if let (Some(action), Some(element)) = (action, step.element) {
            let at = Operating {
                display: self.display,
                window,
                front: None,
            };
            let mut request = on_element(at, element, action, step.text);
            return send(&mut request, None, self.control, self.cancel).await;
        }
        let from = self.point(window, step.element, Place::On, step.at).await?;
        let mut input = NextAction {
            action: match step.r#do {
                Do::Click => A::LeftClick,
                Do::DoubleClick => A::DoubleClick,
                Do::RightClick => A::RightClick,
                Do::Hover => A::MouseMove,
                Do::Type | Do::Set => A::Type,
                Do::Key => A::Key,
                Do::Scroll => A::Scroll,
                Do::Drag => A::LeftClickDrag,
                Do::Wait => A::Wait,
            },
            coordinate: from,
            start_coordinate: None,
            text: step.text,
            scroll_direction: step.direction,
            scroll_amount: None,
            duration: None,
        };
        match step.r#do {
            Do::Drag => {
                input.start_coordinate = from;
                let place = step.place.unwrap_or_default();
                input.coordinate = self.point(window, step.to_element, place, step.to).await?;
            }
            Do::Scroll => input.scroll_amount = step.amount,
            Do::Wait => input.duration = step.seconds.or(Some(1.0)),
            _ => {}
        }
        let input: ComputerParams = input.on(DisplayIdParam(self.display));
        computer::perform(input, window, self.control, self.cancel).await
    }

    /// The one element `name` names in the window as it is now, or the row
    /// it is in for a drag.
    async fn named(&self, window: i64, name: &str, drag: bool) -> Result<i64, ControlError> {
        let request = FindElementRequest {
            display_id: self.display,
            window_id: window,
            find: name.into(),
            row: drag,
        };
        self.control
            .call_cancellable(ControlMethod::WindowState, &request, self.cancel)
            .await?
            .get("element")
            .and_then(Value::as_i64)
            .ok_or_else(|| ControlError::invalid(FindElementRequest::UNSUPPORTED))
    }

    /// Where in an element, as its app says now, or the point given: steps
    /// before may have scrolled or sorted the rows the model saw.
    async fn point(
        &self,
        window: i64,
        element: Option<i64>,
        place: Place,
        at: Option<Coordinate>,
    ) -> Result<Option<Coordinate>, ControlError> {
        let Some(element) = element else {
            return Ok(at);
        };
        let request = ElementActionRequest {
            display_id: self.display,
            window_id: window,
            element,
            action: "locate".into(),
            value: None,
            real_input: None,
            root: None,
            max_depth: None,
            purpose: None,
            expect_seconds: None,
        };
        let found = self
            .control
            .call_cancellable(ControlMethod::ElementAction, &request, self.cancel)
            .await?;
        let frame = |key: &str| Frame::deserialize(found.get(key)?).ok();
        let whole = frame("at").ok_or_else(|| {
            ControlError::invalid(format!("element {element} has no place; use at"))
        })?;
        spot(whole, frame("shown").unwrap_or(whole), place)
            .map(|point| Some(Coordinate(point)))
            .ok_or_else(|| {
                ControlError::invalid(format!(
                    "that edge of element {element} is scrolled out of view. Scroll to it first"
                ))
            })
    }
}

/// An element's center and size.
type Frame = [f64; 4];

/// The point to aim at, in the part of the element that shows: a list takes
/// a drop near a row's edge as one between two rows.
fn spot(whole: Frame, shown: Frame, place: Place) -> Option<[f64; 2]> {
    let [x, y, _, height] = whole;
    // A pixel in from the ends, as the app rounds the point.
    let inside = |at: f64, middle: f64, length: f64| {
        (at - middle).abs() <= (length / 2.0 - 1.0).max(0.0) + 1e-6
    };
    let edge = (height / 2.0 - 1.0).max(0.0);
    let y = match place {
        Place::On if inside(x, shown[0], shown[2]) && inside(y, shown[1], shown[3]) => y,
        Place::On => return Some([shown[0], shown[1]]),
        Place::Before => y - edge,
        Place::After => y + edge,
    };
    inside(y, shown[1], shown[3]).then_some([
        if inside(x, shown[0], shown[2]) {
            x
        } else {
            shown[0]
        },
        y,
    ])
}

/// Where a tree says a row's element is: what follows "at" on it.
fn row_frame(row: &str) -> Option<Frame> {
    let (point, size) = row.rsplit_once(" at (")?.1.split_once(')')?;
    let (x, y) = point.split_once(',')?;
    let (width, height) = size.trim_start().split_once('×')?;
    let height = height.split_whitespace().next()?;
    let number = |text: &str| text.trim().parse::<f64>().ok();
    Some([number(x)?, number(y)?, number(width)?, number(height)?])
}

/// Whether a large part of the window is a group with nothing in it, as a
/// `WebKit` page is until its process answers the first read.
fn is_filling_in(tree: &str) -> bool {
    let depth = |row: &str| row.len() - row.trim_start().len();
    let rows: Vec<&str> = tree.lines().collect();
    let area = |row: &str| row_frame(row).map_or(0.0, |[_, _, width, height]| width * height);
    let whole = rows.first().map_or(0.0, |row| area(row));
    rows.iter().enumerate().any(|(i, row)| {
        let kind = row.split_once("] ").map_or("", |(_, rest)| rest);
        kind.starts_with("group")
            && area(row) * 4.0 >= whole
            && rows.get(i + 1).is_none_or(|next| depth(next) <= depth(row))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TREE: &str = "[0] window \"at (1,2)\" at (640,400) 760×560\n  [1] button \"Go\" at (935,192) 112×34\n  [12] row\n  [13] group \"Page\" at (640,392) 740×460";

    #[test]
    fn a_drop_before_or_after_a_row_lands_just_inside_its_edge() {
        let row = [100.0, 200.0, 80.0, 24.0];
        assert_eq!(spot(row, row, Place::On), Some([100.0, 200.0]));
        assert_eq!(spot(row, row, Place::Before), Some([100.0, 189.0]));
        assert_eq!(spot(row, row, Place::After), Some([100.0, 211.0]));
    }

    #[test]
    fn a_partly_hidden_element_is_aimed_at_where_it_shows() {
        // Only the top 6 points of the row show above the list's end.
        let row = [100.0, 200.0, 80.0, 24.0];
        let top = [100.0, 191.0, 80.0, 6.0];
        assert_eq!(spot(row, top, Place::On), Some([100.0, 191.0]));
        assert_eq!(spot(row, top, Place::Before), Some([100.0, 189.0]));
        assert_eq!(spot(row, top, Place::After), None);
        // A center that rounds to the first pixel past either end.
        let odd = [100.5, 111.5, 81.0, 23.0];
        let [top, left] = [[100.5, 106.0, 81.0, 12.0], [80.5, 111.5, 41.0, 23.0]];
        assert_eq!(spot(odd, top, Place::On), Some([100.5, 106.0]));
        assert_eq!(spot(odd, left, Place::On), Some([80.5, 111.5]));
        let thin = [100.0, 200.0, 80.0, 1.0];
        assert_eq!(spot(thin, thin, Place::After), Some([100.0, 200.0]));
        // Its center is the first point past the end.
        let half = [100.0, 194.0, 80.0, 12.0];
        assert_eq!(spot(row, half, Place::On), Some([100.0, 194.0]));
    }

    #[test]
    fn a_large_empty_group_is_still_filling_in() {
        assert!(is_filling_in(TREE));
        let filled = format!("{TREE}\n    [14] webarea \"Page\" at (640,392) 740×460");
        assert!(!is_filling_in(&filled));
        assert!(!is_filling_in(&TREE.replace("740×460", "74×46")));
    }
}
