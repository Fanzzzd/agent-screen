//! What input to a display does to the element numbers read there.

use super::semantic_mock::SemanticMockBackend;
use super::tests::{create_default_display, to_params};
use super::{CoreError, WindowsCore};
use crate::win::ccd::ScreenRect;
use serde_json::{Map, Value, json};
use std::sync::{Arc, mpsc};
use std::time::Duration;

type Reply = Result<Map<String, Value>, CoreError>;

const FRONT: u64 = 9001;
const BEHIND: u64 = 9002;
/// The mock's "Submit" link and "Notes" field.
const LINK: usize = 1;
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
        let (began_tx, began) = mpsc::channel();
        let (go, until) = mpsc::channel();
        let held = parking_lot::Mutex::new(Some(until));
        self.backend.state.lock().uia_act_hook = Some(Arc::new(move || {
            let until = held.lock().take();
            if let Some(until) = until {
                began_tx.send(()).unwrap();
                until.recv_timeout(WAIT).unwrap();
            }
        }));
        (began, go)
    }

    fn actions(&self) -> usize {
        self.backend.state.lock().uia_actions.len()
    }
}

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
fn no_edit_passes_while_a_line_break_goes_out() {
    let desk = Desk::open();
    desk.read(FRONT);
    let (replies, during) = mpsc::channel();
    let weak = Arc::downgrade(&desk);
    desk.backend.state.lock().post_text_hook = Some(Arc::new(move || {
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
        std::thread::spawn(move || desk.act(FRONT, LINK, "press"))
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
    while desk.core.elements.lock().is_acting(FRONT) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    refused(desk.type_in(BEHIND));
    desk.read(BEHIND);
    desk.type_in(BEHIND).unwrap();
    assert_eq!(desk.actions(), 2);
}
