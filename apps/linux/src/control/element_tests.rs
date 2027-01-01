//! Requests go through the control dispatcher, the input thread and a real
//! AT-SPI2 bus. Only the app, Sway and the virtual pointer are stand-ins.

mod app;
mod delivery;
mod identity;
mod keys;
mod session;
mod silence;
mod takeover;

use self::app::{APP, BUTTON, ENTRY, FRAME, LINK, LIST, Node, PANEL, World};
use crate::control::{Reply, dispatch::handle_request};
use crate::core::Core;
use crate::core::display::{LaunchRegistry, LinuxDisplay, TakeoverState, click_lands};
use crate::linux::DisplayEnv;
use crate::linux::capture::CaptureHandle;
use crate::linux::compositor::HeadlessCompositor;
use crate::linux::dbus::PrivateBus;
use crate::linux::elements::Elements;
use crate::linux::input::{Device, Held, InputCommand, InputHandle, MouseButton, TaskCancel};
use crate::linux::sway_ipc::{MSG_RUN_COMMAND, encode_frame, parse_windows, read_frame};
use agent_screen_mcp::ledger::Ledger;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::JoinHandle;

const FIRST: i64 = 1;
const SECOND: i64 = 2;
/// In the text field of each window: the second window covers the first.
const FIELDS: (f64, f64) = (250.0, 170.0);

/// A virtual pointer and keyboard that keep what they are asked to send.
struct Recorder {
    clicks: Arc<Mutex<Vec<(f64, f64)>>>,
    /// Each text, with the window that had the focus.
    typed: Arc<Mutex<Vec<(i64, String)>>>,
    tree: Arc<Mutex<Value>>,
    began: UnboundedSender<()>,
    /// Ends the next command, when a test holds one up.
    hold: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    /// Fails the next command, before its first event or part way.
    fail: Arc<Mutex<Option<Failure>>>,
    releases: Arc<Semaphore>,
    sent_any: bool,
    held: Arc<Mutex<Held>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    BeforeFirstEvent,
    PartWay,
}

impl Device for Recorder {
    fn execute(&mut self, cmd: InputCommand, cancel: &TaskCancel<'_>) -> anyhow::Result<()> {
        self.sent_any = false;
        self.held.lock().begin();
        let hold = self.hold.lock().take();
        if let Some(until) = hold {
            self.began.send(())?;
            until.recv_timeout(Duration::from_secs(20))?;
        }
        cancel.check()?;
        let fail = self.fail.lock().take();
        self.sent_any = fail != Some(Failure::BeforeFirstEvent);
        if let Some(when) = fail {
            anyhow::bail!("the device failed: {when:?}");
        }
        match cmd {
            InputCommand::Click { x, y, .. } => self.clicks.lock().push((x, y)),
            InputCommand::TypeText { text } => {
                let windows = parse_windows(&self.tree.lock());
                let focused = windows.iter().find(|w| w.focused).map_or(0, |w| w.id);
                self.typed.lock().push((focused, text));
            }
            InputCommand::MouseDown { .. } => self.held.lock().button(MouseButton::Left, true),
            InputCommand::MouseUp { .. } => self.held.lock().button(MouseButton::Left, false),
            _ => {}
        }
        Ok(())
    }

    fn sent_any(&self) -> bool {
        self.sent_any
    }

    fn roll_back(&mut self) {
        let mut held = self.held.lock();
        for button in held.own() {
            held.button(button, false);
            self.sent_any = true;
        }
    }

    fn release_held_state(&mut self) {
        self.held.lock().keep_nothing();
        self.roll_back();
        self.releases.add_permits(1);
    }
}

/// Holds Sway up once it has answered `answers` more requests.
struct Stall {
    answers: usize,
    asked: UnboundedSender<()>,
    until: mpsc::Receiver<()>,
}

/// A Sway that stops answering, until this is dropped.
struct Stalled {
    /// Hears of the first request that gets no answer.
    asked: UnboundedReceiver<()>,
    _answer: mpsc::Sender<()>,
}

/// Focus the window that `command` names.
fn run_command(tree: &mut Value, command: &[u8]) -> Value {
    let command = std::str::from_utf8(command).unwrap();
    let id = command.strip_prefix("[con_id=").unwrap();
    let id: i64 = id.strip_suffix("] focus").unwrap().parse().unwrap();
    let workspace = &mut tree["nodes"][0];
    for kind in ["nodes", "floating_nodes"] {
        for window in workspace[kind].as_array_mut().unwrap() {
            window["focused"] = json!(window["id"] == id);
        }
    }
    json!([{ "success": true }])
}

/// Answer Sway IPC on `socket` with `tree` as it is at each request.
fn serve_sway(socket: &Path, tree: Arc<Mutex<Value>>, stall: Arc<Mutex<Option<Stall>>>) {
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            while let Ok((kind, payload)) = read_frame(&mut stream) {
                let stalls = stall.lock().take_if(|stall| {
                    let now = stall.answers == 0;
                    stall.answers = stall.answers.saturating_sub(1);
                    now
                });
                if let Some(Stall { asked, until, .. }) = stalls {
                    asked.send(()).ok();
                    until.recv().ok();
                }
                let body = match kind {
                    MSG_RUN_COMMAND => run_command(&mut tree.lock(), &payload),
                    _ => tree.lock().clone(),
                }
                .to_string();
                let frame = encode_frame(kind, body.as_bytes()).unwrap();
                if stream.write_all(&frame).is_err() {
                    break;
                }
            }
        }
    });
}

fn two_windows() -> Value {
    let window = |id: i64, title: &str, kind: &str, (x, y, width, height)| {
        json!({
            "type": kind, "id": id, "name": title, "app_id": "chat", "pid": std::process::id(),
            "visible": true, "focused": id == SECOND,
            "rect": { "x": x, "y": y, "width": width, "height": height },
        })
    };
    json!({ "type": "root", "nodes": [{
        "type": "workspace",
        "nodes": [window(FIRST, "First chat", "con", (0, 0, 600, 600))],
        "floating_nodes": [window(SECOND, "Second chat", "floating_con", (100, 100, 400, 300))],
    }]})
}

fn chat_app() -> Arc<World> {
    let node = |role, name: &str, parent, extents, actions| Node {
        role,
        name: name.into(),
        parent,
        extents,
        text: String::new(),
        actions,
    };
    let none = (0, 0, 0, 0);
    World::new([
        (APP, node(75, "chat", None, none, 0)),
        ("/first", node(FRAME, "First chat", Some(APP), none, 0)),
        ("/first/box", node(PANEL, "", Some("/first"), none, 0)),
        (
            "/first/field",
            node(ENTRY, "Message", Some("/first/box"), (150, 150, 200, 40), 0),
        ),
        (
            "/first/link",
            node(LINK, "More", Some("/first/box"), (10, 500, 80, 20), 1),
        ),
        ("/second", node(FRAME, "Second chat", Some(APP), none, 0)),
        (
            "/second/field",
            node(ENTRY, "Message", Some("/second"), (50, 50, 200, 40), 0),
        ),
        (
            "/second/tile",
            node(PANEL, "Tile", Some("/second"), (20, 200, 60, 60), 0),
        ),
        (
            "/second/send",
            node(BUTTON, "Send", Some("/second"), (100, 210, 60, 40), 0),
        ),
    ])
}

struct Desk {
    core: Arc<Core>,
    ledger: Arc<Ledger>,
    world: Arc<World>,
    /// What Sway answers.
    tree: Arc<Mutex<Value>>,
    stall: Arc<Mutex<Option<Stall>>>,
    clicks: Arc<Mutex<Vec<(f64, f64)>>>,
    typed: Arc<Mutex<Vec<(i64, String)>>>,
    began: tokio::sync::Mutex<UnboundedReceiver<()>>,
    hold: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
    fail: Arc<Mutex<Option<Failure>>>,
    /// Each time the device was told to let go of all it holds.
    releases: Arc<Semaphore>,
    held: Arc<Mutex<Held>>,
    app: zbus::Connection,
}

impl Desk {
    async fn open() -> Arc<Self> {
        // The display removes the directory as it ends.
        let runtime_dir = tempfile::Builder::new()
            .prefix("as-")
            .tempdir_in("/tmp")
            .unwrap()
            .keep();
        let bus = PrivateBus::start(&runtime_dir).await.unwrap();
        let env = DisplayEnv {
            wayland_display: "wayland-1".into(),
            wayland_socket: runtime_dir.join("wayland-1"),
            sway_socket: runtime_dir.join("sway-ipc.sock"),
            dbus_address: bus.session_address.clone(),
            atspi_address: bus.atspi_address.clone(),
            x11_display: None,
            runtime_dir: runtime_dir.clone(),
        };
        let tree = Arc::new(Mutex::new(two_windows()));
        let stall = Arc::<Mutex<_>>::default();
        serve_sway(&env.sway_socket, tree.clone(), stall.clone());
        let world = chat_app();
        let app = app::serve(&env.atspi_address, &world).await;

        let clicks = Arc::<Mutex<_>>::default();
        let typed = Arc::<Mutex<_>>::default();
        let hold = Arc::<Mutex<_>>::default();
        let fail = Arc::<Mutex<_>>::default();
        let releases = Arc::new(Semaphore::new(0));
        let held = Arc::<Mutex<_>>::default();
        let (began_tx, began) = unbounded_channel();
        let recorder = Recorder {
            clicks: clicks.clone(),
            typed: typed.clone(),
            tree: tree.clone(),
            began: began_tx,
            hold: hold.clone(),
            fail: fail.clone(),
            releases: releases.clone(),
            sent_any: false,
            held: held.clone(),
        };
        let elements = Elements::default();
        let in_takeover = Arc::new(AtomicBool::new(false));
        let input = InputHandle::start_on(
            move |_| Ok(recorder),
            in_takeover.clone(),
            elements.clone(),
            click_lands(env.sway_socket.clone()),
        )
        .unwrap();
        let display = LinuxDisplay {
            id: 1,
            label: "Agent 1".into(),
            width: 1280,
            height: 800,
            session_key: Mutex::new(Some("s".into())),
            pending_owner: Mutex::default(),
            client: Mutex::default(),
            preview_url: Mutex::default(),
            elements,
            dispositions: Mutex::default(),
            launch_registry: Mutex::new(LaunchRegistry {
                closing: false,
                pids: Vec::new(),
                saved_pids: HashMap::new(),
            }),
            in_takeover,
            takeover: Mutex::new(TakeoverState {
                help_reason: None,
                user_takeover: false,
                last_resolution: None,
                generation: 0,
            }),
            takeover_notify: Arc::default(),
            profile_token: "test".into(),
            profile_dir: runtime_dir.join("profile"),
            sway_pid: None,
            capture: CaptureHandle::new(env.wayland_socket.clone()),
            env: env.clone(),
            compositor: Mutex::new(HeadlessCompositor::stand_in(env, bus)),
            runtime_dir,
            input: Arc::new(input),
        };
        let core = Core::new();
        core.show(display);
        Arc::new(Self {
            core,
            ledger: Arc::default(),
            world,
            tree,
            stall,
            clicks,
            typed,
            began: tokio::sync::Mutex::new(began),
            hold,
            fail,
            releases,
            held,
            app,
        })
    }

    async fn call(&self, method: &str, params: Value) -> Reply {
        let mut params = params.as_object().unwrap().clone();
        params.insert("displayId".into(), json!(1));
        params.insert("sessionKey".into(), json!("s"));
        handle_request(self.core.clone(), self.ledger.clone(), 1, method, params).await
    }

    fn start(self: &Arc<Self>, method: &'static str, params: Value) -> JoinHandle<Reply> {
        let desk = self.clone();
        tokio::spawn(async move { desk.call(method, params).await })
    }

    async fn read(&self, window: i64, root: Option<usize>) -> Reply {
        let params = json!({ "windowId": window, "root": root, "image": false });
        self.call("windowState", params).await
    }

    /// Read `window` whole, and give the number of its `element`.
    async fn number(&self, window: i64, element: &str) -> usize {
        let state = self.read(window, None).await.unwrap();
        let tree = state["tree"].as_str().unwrap();
        let line = tree.lines().find(|line| line.contains(element));
        let line = line.unwrap_or_else(|| panic!("no {element} in\n{tree}"));
        let number = line.trim().strip_prefix('[').unwrap().split_once(']');
        number.unwrap().0.parse().unwrap()
    }

    async fn act(&self, window: i64, element: usize, action: &str) -> Reply {
        self.call("elementAction", act(window, element, action))
            .await
    }

    async fn type_in(&self, window: i64, element: usize) -> Reply {
        self.act(window, element, "insert_text").await
    }

    /// Give the first window a new title, there and in its own tree.
    fn retitle(&self, title: &str) {
        self.tree.lock()["nodes"][0]["nodes"][0]["name"] = json!(title);
        self.world.change("/first", |n| n.name = title.into());
    }

    /// Let Sway answer `answers` more requests and then nobody.
    fn stall_sway(&self, answers: usize) -> Stalled {
        let (asked_tx, asked) = unbounded_channel();
        let (answer, until) = mpsc::channel();
        *self.stall.lock() = Some(Stall {
            answers,
            asked: asked_tx,
            until,
        });
        Stalled {
            asked,
            _answer: answer,
        }
    }

    /// Hold up the next input until the sender this gives is dropped or used.
    fn hold_input(&self) -> mpsc::Sender<()> {
        let (go, until) = mpsc::channel();
        *self.hold.lock() = Some(until);
        go
    }

    /// Whether the left button is down.
    fn button_down(&self) -> bool {
        self.held.lock().is_down(MouseButton::Left)
    }

    async fn input_began(&self) {
        self.began.lock().await.recv().await.unwrap();
    }
}

fn act(window: i64, element: usize, action: &str) -> Value {
    json!({ "windowId": window, "element": element, "action": action, "value": "hi " })
}

#[track_caller]
fn refused(reply: Reply) {
    let why = reply.unwrap_err();
    assert_eq!(why.code, "stale_element", "{why}");
    assert!(!why.message.contains("Message") && !why.message.contains("chat"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_keeps_only_the_field_it_landed_in() {
    let desk = Desk::open().await;
    let (x, y) = FIELDS;
    let at = json!({ "x": x, "y": y });
    for input in [&["click"][..], &["mouseDown", "mouseUp"]] {
        let behind = desk.number(FIRST, "Message").await;
        let front = desk.number(SECOND, "Message").await;
        for method in input {
            desk.call(method, at.clone()).await.unwrap();
        }
        desk.type_in(SECOND, front).await.unwrap();
        desk.type_in(SECOND, front).await.unwrap();
        refused(desk.type_in(FIRST, behind).await);
    }
    assert_eq!(*desk.clicks.lock(), [FIELDS]);
    assert_eq!(desk.world.text("/first/field"), "");
    assert_eq!(desk.world.text("/second/field"), "hi hi hi hi ");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_edit_passes_while_return_goes_out() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;

    let go = desk.hold_input();
    let typing = desk.start("type", json!({ "text": "draft" }));
    desk.input_began().await;
    desk.type_in(FIRST, field).await.unwrap();
    go.send(()).unwrap();
    typing.await.unwrap().unwrap();
    desk.type_in(FIRST, field).await.unwrap();

    let go = desk.hold_input();
    let key = desk.start("key", json!({ "keys": "Return" }));
    desk.input_began().await;
    refused(desk.type_in(FIRST, field).await);
    // Nor does a read from before the key is out vouch for the view.
    let field = desk.number(FIRST, "Message").await;
    refused(desk.type_in(FIRST, field).await);
    go.send(()).unwrap();
    key.await.unwrap().unwrap();
    refused(desk.type_in(FIRST, field).await);

    let field = desk.number(FIRST, "Message").await;
    desk.type_in(FIRST, field).await.unwrap();
    assert_eq!(desk.world.text("/first/field"), "hi hi hi ");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_edit_passes_while_the_app_handles_a_press() {
    let desk = Desk::open().await;
    let field = desk.number(SECOND, "Message").await;
    let link = desk.number(FIRST, "More").await;

    let press = desk.start("elementAction", act(FIRST, link, "press"));
    desk.world.press_began.acquire().await.unwrap().forget();
    refused(desk.type_in(SECOND, field).await);
    desk.world.press_may_end.add_permits(1);
    press.await.unwrap().unwrap();
    refused(desk.type_in(SECOND, field).await);

    // A call that ends early still counts: the app has the press.
    let field = desk.number(SECOND, "Message").await;
    let press = desk.start("elementAction", act(FIRST, link, "press"));
    desk.world.press_began.acquire().await.unwrap().forget();
    press.abort();
    assert!(press.await.unwrap_err().is_cancelled());
    refused(desk.type_in(SECOND, field).await);
    desk.world.press_may_end.add_permits(1);

    let field = desk.number(SECOND, "Message").await;
    desk.type_in(SECOND, field).await.unwrap();
    assert_eq!(desk.world.text("/second/field"), "hi ");
    assert!(desk.clicks.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_element_moved_to_another_window_is_refused() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;
    for parent in [Some("/second"), None] {
        desk.world.change("/first/field", |n| n.parent = parent);
        refused(desk.type_in(FIRST, field).await);
        refused(desk.act(FIRST, field, "read_text").await);
        refused(desk.act(FIRST, field, "press").await);
        let gone = desk.read(FIRST, Some(field)).await.unwrap_err();
        assert_eq!(gone.code, "tree_unavailable", "{gone}");
    }
    assert_eq!(desk.world.text("/first/field"), "");
    assert!(desk.clicks.lock().is_empty());

    desk.world
        .change("/first/field", |n| n.parent = Some("/first/box"));
    desk.read(FIRST, Some(field)).await.unwrap();
    desk.type_in(FIRST, field).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_goes_to_where_its_element_is_by_then() {
    let desk = Desk::open().await;
    let tile = desk.number(SECOND, "Tile").await;
    let go = desk.hold_input();
    let before = desk.start("type", json!({ "text": "draft" }));
    desk.input_began().await;
    let press = desk.start("elementAction", act(SECOND, tile, "press"));
    // Long enough for the press to wait behind the text.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!press.is_finished());
    desk.world
        .change("/second/tile", |n| n.extents = (220, 100, 40, 20));
    go.send(()).unwrap();
    before.await.unwrap().unwrap();
    press.await.unwrap().unwrap();
    assert_eq!(*desk.clicks.lock(), [(340.0, 210.0)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_learns_where_its_element_is_by_then() {
    let desk = Desk::open().await;
    let tile = desk.number(SECOND, "Tile").await;
    desk.world
        .change("/second/tile", |n| n.extents = (220, 100, 40, 20));
    let place = desk.act(SECOND, tile, "locate").await.unwrap();
    assert_eq!(place["at"], json!([340.0, 210.0, 40.0, 20.0]));
    assert_eq!(place["shown"], place["at"]);

    // Scrolled halfway out of its list, then all the way.
    desk.world.change("/first/box", |n| {
        n.role = LIST;
        n.extents = (0, 0, 400, 170);
    });
    let field = desk.number(FIRST, "Message").await;
    let place = desk.act(FIRST, field, "locate").await.unwrap();
    assert_eq!(place["at"], json!([250.0, 170.0, 200.0, 40.0]));
    assert_eq!(place["shown"], json!([250.0, 160.0, 200.0, 20.0]));
    // The list starts at the row's end, an odd height down.
    desk.world
        .change("/first/field", |n| n.extents = (150, 145, 200, 25));
    desk.world
        .change("/first/box", |n| n.extents = (0, 170, 400, 100));
    let hidden = desk.act(FIRST, field, "locate").await.unwrap_err();
    assert!(hidden.message.contains("out of view"), "{hidden}");
    assert!(desk.clicks.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_is_refused_once_its_element_cannot_take_it() {
    let desk = Desk::open().await;
    let field = desk.number(SECOND, "Message").await;
    let tile = desk.number(SECOND, "Tile").await;
    let old = desk.world.nodes.lock()["/second/tile"].clone();
    // Without a place, outside its window, and off the display.
    for extents in [(0, 0, 0, 0), (390, 200, 60, 60), (-300, 200, 60, 60)] {
        desk.world.change("/second/tile", |n| n.extents = extents);
        for action in ["press", "right_click"] {
            let why = desk.act(SECOND, tile, action).await.unwrap_err();
            assert_eq!(why.code, "failed", "{why}");
        }
    }
    desk.world.change("/second/tile", |n| *n = old.clone());
    desk.world
        .change("/second/tile", |n| n.name = "Other".into());
    refused(desk.act(SECOND, tile, "press").await);
    desk.world.change("/second/tile", |n| *n = old);

    // A refused click sent nothing, so the numbers still hold.
    assert!(desk.clicks.lock().is_empty());
    desk.type_in(SECOND, field).await.unwrap();
    desk.act(SECOND, tile, "press").await.unwrap();
    assert_eq!(*desk.clicks.lock(), [(150.0, 330.0)]);
    refused(desk.type_in(SECOND, field).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reused_field_is_refused_once_its_window_shows_another_view() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;
    desk.type_in(FIRST, field).await.unwrap();
    desk.type_in(FIRST, field).await.unwrap();
    desk.retitle("Another chat");
    refused(desk.type_in(FIRST, field).await);
    desk.retitle("First chat");
    refused(desk.type_in(FIRST, field).await);
    assert_eq!(desk.world.text("/first/field"), "hi hi ");
}
