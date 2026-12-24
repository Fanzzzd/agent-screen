//! What input to a display does to the element numbers read there.

use super::semantic_mock::{Failure, SemanticMockBackend};
use super::tests::{create_default_display, to_params};
use super::{CoreError, WindowsCore};
use crate::win::ccd::ScreenRect;
use agent_screen_model::autonomy::{Mode, Setting};
use agent_screen_model::user_activity::Hands;
use serde_json::{Map, Value, json};
use std::sync::{Arc, mpsc};
use std::time::Duration;

type Reply = Result<Map<String, Value>, CoreError>;

const FRONT: u64 = 9001;
const BEHIND: u64 = 9002;
/// The mock's "Submit" link, a button after [`Desk::button`], and "Notes" field.
const SUBMIT: usize = 1;
const FIELD: usize = 3;
const WAIT: Duration = Duration::from_secs(10);

struct Desk {
    backend: Arc<SemanticMockBackend>,
    core: Arc<WindowsCore>,
    display: i64,
}

impl Desk {
    /// Two windows in the same place, with a text field at the same point.
    fn open() -> Arc<Self> {
        let backend = SemanticMockBackend::with_primary_and_window();
        {
            let mut state = backend.state.lock();
            let mut tree = state.uia_trees[&FRONT].clone();
            tree.children[0].control_type = 50005;
            state.uia_trees.insert(FRONT, tree.clone());
            state.uia_trees.insert(BEHIND, tree);
            let mut behind = state.windows[0].clone();
            behind.hwnd = BEHIND;
            state.windows.push(behind);
        }
        let core = WindowsCore::with_backend_and_watchdog(backend.clone(), WAIT);
        let display = create_default_display(&core, 1, "stale")["displayId"]
            .as_i64()
            .unwrap();
        Arc::new(Self {
            backend,
            core: Arc::new(core),
            display,
        })
    }

    fn call(&self, method: &str, mut params: Value) -> Reply {
        params["displayId"] = json!(self.display);
        self.core.dispatch(1, method, &to_params(&params))
    }

    fn read(&self, window: u64) {
        let params = json!({ "windowId": window, "image": false });
        self.call("windowState", params).unwrap();
    }

    fn act(&self, window: u64, element: usize, action: &str) -> Reply {
        let params =
            json!({ "windowId": window, "element": element, "action": action, "value": "hi" });
        self.call("elementAction", params)
    }

    fn type_in(&self, window: u64) -> Reply {
        self.act(window, FIELD, "insert_text")
    }

    /// The middle of the text fields, on the display.
    fn field(&self) -> Value {
        let field = ScreenRect::new(2660, -860, 300, 40);
        let id = u64::try_from(self.display).unwrap();
        let bounds = self.core.registry.lock().displays[&id].bounds;
        json!({
            "x": field.x - bounds.x + 150, "y": field.y - bounds.y + 20,
            "button": "left", "count": 1, "modifiers": [], "realInput": false,
        })
    }

    /// Hold the app up at its next element action: when it got there, and
    /// what lets it go on.
    fn hold_action(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (hook, began, go) = hold_up_once();
        self.backend.state.lock().uia_act_hook = Some(hook);
        (began, go)
    }

    /// Hold the app up at its next read, as [`Self::hold_action`] does.
    fn hold_read(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (hook, began, go) = hold_up_once();
        self.backend.state.lock().read_tree_hook = Some(hook);
        (began, go)
    }

    /// Hold the app up before it says how the element of its next element
    /// action can be pressed, as [`Self::hold_action`] does.
    fn hold_find(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (hook, began, go) = hold_up_once();
        self.backend.state.lock().uia_find_hook = Some(hook);
        (began, go)
    }

    /// Make "Submit" a button, which the app can press itself if `invoke`.
    fn button(&self, invoke: bool) {
        for tree in self.backend.state.lock().uia_trees.values_mut() {
            tree.children[SUBMIT - 1].control_type = 50000;
            tree.children[SUBMIT - 1].patterns.invoke = invoke;
        }
    }

    /// The user takes over and hands back before anyone looks.
    fn brief_takeover(&self) {
        let id = u64::try_from(self.display).unwrap();
        self.core.set_takeover(id, true).unwrap();
        self.core.set_takeover(id, false).unwrap();
    }

    fn clicks(&self) -> usize {
        let state = self.backend.state.lock();
        state.post_clicks.len() + state.send_clicks.len()
    }

    fn fail(&self, when: Option<Failure>) {
        self.backend.state.lock().fail_delivery = when;
    }

    /// Let foreground input run without anyone to approve it.
    fn yolo(&self) {
        let setting = Setting {
            mode: Mode::Yolo,
            ..Setting::default()
        };
        self.core.set_autonomy_for_test(setting, Hands::default());
    }

    fn actions(&self) -> usize {
        self.backend.state.lock().uia_actions.len()
    }
}

type Hook = Arc<dyn Fn() + Send + Sync>;

/// A hook that waits the first time it runs: when it got there, and what
/// lets it go on.
fn hold_up_once() -> (Hook, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (began_tx, began) = mpsc::channel();
    let (go, until) = mpsc::channel();
    let held = parking_lot::Mutex::new(Some(until));
    let hook = Arc::new(move || {
        let until = held.lock().take();
        if let Some(until) = until {
            began_tx.send(()).unwrap();
            until.recv_timeout(WAIT).unwrap();
        }
    });
    (hook, began, go)
}

mod held;
mod unsent;

#[track_caller]
fn refused(reply: Reply) {
    assert_eq!(reply.unwrap_err().code, "stale_element");
}

#[test]
fn a_click_keeps_only_the_field_it_landed_in() {
    let desk = Desk::open();
    let clicks: [&dyn Fn() -> Reply; 3] = [
        &|| desk.call("click", desk.field()),
        &|| {
            desk.call("mouseDown", desk.field())?;
            desk.call("mouseUp", desk.field())
        },
        &|| desk.act(FRONT, FIELD, "click"),
    ];
    for click in clicks {
        desk.read(FRONT);
        desk.read(BEHIND);
        assert_eq!(click().unwrap()["ok"], true);
        desk.type_in(FRONT).unwrap();
        desk.type_in(FRONT).unwrap();
        refused(desk.type_in(BEHIND));
    }
    assert_eq!(desk.actions(), 6);
    let state = desk.backend.state.lock();
    assert!(state.post_clicks.iter().all(|click| click.0 == FRONT));
}

#[test]
fn a_takeover_during_the_last_look_stops_the_click() {
    let desk = Desk::open();
    desk.yolo();
    let id = u64::try_from(desk.display).unwrap();
    for real in [false, true] {
        desk.read(FRONT);
        let (began, go) = desk.hold_read();
        let click = {
            let desk = desk.clone();
            let params = json!({
                "windowId": FRONT, "element": FIELD, "action": "click", "realInput": real,
            });
            std::thread::spawn(move || desk.call("elementAction", params))
        };
        began.recv_timeout(WAIT).unwrap();
        // The user does not wait for the app that hangs.
        desk.core.set_takeover(id, true).unwrap();
        go.send(()).unwrap();
        click.join().unwrap().unwrap_err();
        assert_eq!(desk.clicks(), 0, "real input: {real}");

        desk.core.set_takeover(id, false).unwrap();
        refused(desk.act(FRONT, FIELD, "click"));
    }
    desk.read(FRONT);
    desk.act(FRONT, FIELD, "click").unwrap();
    assert_eq!(desk.clicks(), 1);
}

/// The number of a button with a name outlives a Takeover, so only the
/// Takeover itself can end the press.
#[test]
fn a_press_never_reaches_a_named_button_though_the_user_already_handed_back() {
    // Pressed by the app itself, or clicked where it can't.
    for invoke in [true, false] {
        let desk = Desk::open();
        desk.button(invoke);
        desk.read(FRONT);
        let (began, go) = desk.hold_find();
        let press = {
            let desk = desk.clone();
            std::thread::spawn(move || desk.act(FRONT, SUBMIT, "press"))
        };
        began.recv_timeout(WAIT).unwrap();
        desk.brief_takeover();
        go.send(()).unwrap();
        let late = press.join().unwrap();
        assert_eq!((desk.actions(), desk.clicks()), (0, 0), "invoke: {invoke}");
        refused(late);

        desk.act(FRONT, SUBMIT, "press").unwrap();
        let sent = (desk.actions(), desk.clicks());
        assert_eq!(sent, if invoke { (1, 0) } else { (0, 1) });
    }
}

#[test]
fn a_click_never_reaches_a_named_button_though_the_user_already_handed_back() {
    for (action, real) in [
        ("press", false),
        ("press", true),
        ("click", false),
        ("click", true),
    ] {
        let desk = Desk::open();
        desk.yolo();
        desk.button(false);
        desk.read(FRONT);
        let params = json!({
            "windowId": FRONT, "element": SUBMIT, "action": action, "realInput": real,
        });
        let (began, go) = desk.hold_read();
        let click = {
            let (desk, params) = (desk.clone(), params.clone());
            std::thread::spawn(move || desk.call("elementAction", params))
        };
        began.recv_timeout(WAIT).unwrap();
        desk.brief_takeover();
        go.send(()).unwrap();
        let late = click.join().unwrap();
        assert_eq!(desk.clicks(), 0, "{action}, real input: {real}");
        late.unwrap_err();

        desk.call("elementAction", params).unwrap();
    }
}

#[test]
fn no_edit_passes_while_a_line_break_goes_out() {
    let desk = Desk::open();
    desk.read(FRONT);
    let (replies, during) = mpsc::channel();
    let weak = Arc::downgrade(&desk);
    desk.backend.state.lock().post_hook = Some(Arc::new(move || {
        let desk = weak.upgrade().unwrap();
        replies.send(desk.type_in(FRONT)).unwrap();
        // Nor does a read from before the text is out vouch for the view.
        desk.read(FRONT);
        replies.send(desk.type_in(FRONT)).unwrap();
    }));
    desk.call("type", json!({ "text": "draft", "viaInputMethod": false }))
        .unwrap();
    during.recv().unwrap().unwrap();
    during.recv().unwrap().unwrap();
    desk.type_in(FRONT).unwrap();

    desk.call("type", json!({ "text": "sent\n", "viaInputMethod": false }))
        .unwrap();
    refused(during.recv().unwrap());
    refused(during.recv().unwrap());
    refused(desk.type_in(FRONT));
    desk.read(FRONT);
    desk.type_in(FRONT).unwrap();
    assert_eq!(desk.actions(), 4);
}

#[test]
fn no_edit_passes_until_the_app_is_done_with_a_press_nobody_waits_for() {
    let desk = Desk::open();
    desk.read(FRONT);
    desk.read(BEHIND);
    let (began, go) = desk.hold_action();
    let press = {
        let desk = desk.clone();
        std::thread::spawn(move || desk.act(FRONT, SUBMIT, "press"))
    };
    began.recv_timeout(WAIT).unwrap();
    refused(desk.type_in(FRONT));
    refused(desk.type_in(BEHIND));
    let late = press.join().unwrap().unwrap();
    assert!(late["note"].as_str().unwrap().contains("still handling"));

    // The wait is over, and the press is not.
    refused(desk.type_in(BEHIND));
    desk.read(BEHIND);
    refused(desk.type_in(BEHIND));
    go.send(()).unwrap();
    let deadline = std::time::Instant::now() + WAIT;
    while desk
        .core
        .elements
        .lock()
        .is_acting(desk.backend.as_ref(), FRONT)
    {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    refused(desk.type_in(BEHIND));
    desk.read(BEHIND);
    desk.type_in(BEHIND).unwrap();
    assert_eq!(desk.actions(), 2);
}

/// Every input that can leave a view, by each route it can take. A release is missing, since
/// one that fails still lets go of the button: see [`held`].
fn navigating(desk: &Desk) -> Vec<(&'static str, Value)> {
    let field = desk.field();
    let with = |changes: Value| {
        let mut params = field.clone();
        for (key, value) in changes.as_object().unwrap() {
            params[key] = value.clone();
        }
        params
    };
    let drag = |real: bool| {
        let (x, y) = (field["x"].as_f64().unwrap(), field["y"].as_f64().unwrap());
        json!({
            "fromX": x, "fromY": y, "toX": x + 40.0, "toY": y,
            "modifiers": [], "realInput": real,
        })
    };
    vec![
        ("click", field.clone()),
        ("click", with(json!({ "realInput": true }))),
        ("click", with(json!({ "modifiers": ["ctrl"] }))),
        ("mouseDown", field.clone()),
        ("drag", drag(false)),
        ("drag", drag(true)),
        ("type", json!({ "text": "sent\n", "viaInputMethod": false })),
        ("key", json!({ "keys": "Return", "viaInputMethod": false })),
        ("holdKey", json!({ "keys": "Down", "seconds": 0.1 })),
        (
            "elementAction",
            json!({ "windowId": FRONT, "element": FIELD, "action": "click" }),
        ),
    ]
}

#[test]
fn input_that_failed_before_its_first_event_keeps_the_numbers() {
    let desk = Desk::open();
    desk.yolo();
    for (method, params) in navigating(&desk) {
        desk.read(FRONT);
        desk.read(BEHIND);
        desk.fail(Some(Failure::BeforeFirstEvent));
        let why = desk.call(method, params.clone()).unwrap_err();
        assert_eq!(why.code, "failed", "{method} {params}: {why}");
        desk.fail(None);
        let edit = desk.type_in(BEHIND);
        assert!(edit.is_ok(), "{method} {params}: {edit:?}");
        desk.type_in(FRONT).unwrap();
    }
}

#[test]
fn input_that_failed_part_way_retires_the_numbers() {
    let desk = Desk::open();
    desk.yolo();
    for (method, params) in navigating(&desk) {
        desk.read(BEHIND);
        desk.read(FRONT);
        desk.fail(Some(Failure::PartWay));
        let why = desk.call(method, params.clone()).unwrap_err();
        assert_eq!(why.code, "failed", "{method} {params}: {why}");
        desk.fail(None);
        let edit = desk.type_in(BEHIND).map_err(|e| e.code);
        assert_eq!(edit, Err("stale_element"), "{method} {params}");
    }
}

#[test]
fn a_scroll_retires_rows_only_if_it_went_out() {
    let desk = Desk::open();
    for tree in desk.backend.state.lock().uia_trees.values_mut() {
        tree.children[FIELD - 1].control_type = 50007;
    }
    let mut scroll = desk.field();
    scroll["deltaX"] = json!(0.0);
    scroll["deltaY"] = json!(-3.0);
    for (failure, holds) in [(Failure::BeforeFirstEvent, true), (Failure::PartWay, false)] {
        desk.read(FRONT);
        desk.fail(Some(failure));
        desk.call("scroll", scroll.clone()).unwrap_err();
        desk.fail(None);
        assert_eq!(desk.type_in(FRONT).is_ok(), holds, "{failure:?}");
    }
}

#[test]
fn the_pc_clipboard_keeps_a_field_and_going_back_does_not() {
    let desk = Desk::open();
    for (keys, holds) in [
        ("ctrl+a", true),
        ("ctrl+c", true),
        ("ctrl+C", true),
        ("ctrl+x", true),
        ("ctrl+v", true),
        ("ctrl+shift+v", true),
        ("ctrl+ins", true),
        ("shift+ins", true),
        ("ctrl+del", true),
        ("ctrl+back", true),
        ("ctrl+arrowleft", true),
        ("ctrl+arrowright", true),
        ("rctrl+c", true),
        ("ctrl+shift+c", false),
        ("ctrl+alt+v", false),
        ("alt+Left", false),
        ("alt+Right", false),
        ("alt+arrowleft", false),
        ("alt+arrowright", false),
        ("altgr+v", false),
        ("arrowdown", false),
        ("F24", false),
        ("win", false),
        ("win+v", false),
    ] {
        desk.read(FRONT);
        desk.call("key", json!({ "keys": keys, "viaInputMethod": false }))
            .unwrap();
        assert_eq!(desk.type_in(FRONT).is_ok(), holds, "{keys}");
    }
}
