//! A stand-in app on a real private AT-SPI2 bus: two windows of one process
//! whose elements a test can move, rename, take away or hold up.

use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::Semaphore;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};

pub(super) const APP: &str = "/app";
const NOWHERE: &str = "/org/a11y/atspi/null";
const REGISTRY: (&str, &str) = ("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");

pub(super) const FRAME: u32 = 23;
pub(super) const PANEL: u32 = 39;
pub(super) const BUTTON: u32 = 43;
pub(super) const ENTRY: u32 = 79;
pub(super) const LINK: u32 = 88;

type Ref = (String, OwnedObjectPath);

#[derive(Clone, Debug)]
pub(super) struct Node {
    pub role: u32,
    pub name: String,
    /// None once the app dropped it.
    pub parent: Option<&'static str>,
    /// In its window's coordinates.
    pub extents: (i32, i32, i32, i32),
    pub text: String,
    pub actions: i32,
}

pub(super) struct World {
    pub nodes: Mutex<BTreeMap<&'static str, Node>>,
    /// Paths whose own action ran.
    pub pressed: Mutex<Vec<&'static str>>,
    /// A press arrived, and may go on.
    pub press_began: Semaphore,
    pub press_may_end: Semaphore,
    /// The element whose next press waits before it hears of any action.
    pub undecided: Mutex<Option<&'static str>>,
    /// The element that no longer says where it is, and each time it was
    /// asked since.
    pub silent: Mutex<Option<&'static str>>,
    pub asked: Semaphore,
}

impl World {
    pub(super) fn new(nodes: impl IntoIterator<Item = (&'static str, Node)>) -> Arc<Self> {
        Arc::new(Self {
            nodes: Mutex::new(nodes.into_iter().collect()),
            pressed: Mutex::default(),
            press_began: Semaphore::new(0),
            press_may_end: Semaphore::new(0),
            undecided: Mutex::default(),
            silent: Mutex::default(),
            asked: Semaphore::new(0),
        })
    }

    pub(super) fn change(&self, path: &str, with: impl FnOnce(&mut Node)) {
        with(self.nodes.lock().get_mut(path).unwrap());
    }

    pub(super) fn text(&self, path: &str) -> String {
        self.nodes.lock()[path].text.clone()
    }

    fn children(&self, of: &str) -> Vec<&'static str> {
        let nodes = self.nodes.lock();
        let ours = nodes.iter().filter(|(_, n)| n.parent == Some(of));
        ours.map(|(path, _)| *path).collect()
    }
}

/// One element's object, for each of its interfaces.
#[derive(Clone)]
struct Element {
    world: Arc<World>,
    path: &'static str,
    /// The app's unique bus name.
    app: String,
}

impl Element {
    fn node(&self) -> Node {
        self.world.nodes.lock()[self.path].clone()
    }

    fn reference(&self, path: &str) -> Ref {
        (self.app.clone(), ObjectPath::try_from(path).unwrap().into())
    }
}

struct Accessible(Element);

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    #[zbus(property)]
    fn name(&self) -> String {
        self.0.node().name
    }

    #[zbus(property)]
    fn parent(&self) -> Ref {
        self.0.reference(self.0.node().parent.unwrap_or(NOWHERE))
    }

    #[zbus(property)]
    fn child_count(&self) -> i32 {
        i32::try_from(self.0.world.children(self.0.path).len()).unwrap()
    }

    fn get_children(&self) -> Vec<Ref> {
        let children = self.0.world.children(self.0.path);
        children.into_iter().map(|c| self.0.reference(c)).collect()
    }

    fn get_role(&self) -> u32 {
        self.0.node().role
    }

    #[expect(clippy::unused_self, reason = "zbus methods take self")]
    fn get_state(&self) -> Vec<u32> {
        vec![1 << 8 | 1 << 24, 0]
    }
}

struct Component(Element);

#[zbus::interface(name = "org.a11y.atspi.Component")]
impl Component {
    async fn get_extents(&self, _coord_type: u32) -> (i32, i32, i32, i32) {
        let silent = *self.0.world.silent.lock();
        if silent == Some(self.0.path) {
            self.0.world.asked.add_permits(1);
            std::future::pending::<()>().await;
        }
        self.0.node().extents
    }
}

struct Action(Element);

#[zbus::interface(name = "org.a11y.atspi.Action")]
impl Action {
    #[zbus(property, name = "NActions")]
    async fn n_actions(&self) -> i32 {
        let world = &self.0.world;
        let path = self.0.path;
        let waits = world.undecided.lock().take_if(|p| *p == path);
        if waits.is_some() {
            world.press_began.add_permits(1);
            world.press_may_end.acquire().await.unwrap().forget();
        }
        self.0.node().actions
    }

    async fn do_action(&self, _index: i32) -> bool {
        self.0.world.press_began.add_permits(1);
        self.0.world.press_may_end.acquire().await.unwrap().forget();
        self.0.world.pressed.lock().push(self.0.path);
        true
    }
}

struct Text(Element);

#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Text {
    #[zbus(property)]
    fn character_count(&self) -> i32 {
        i32::try_from(self.0.node().text.chars().count()).unwrap()
    }

    #[zbus(property)]
    fn caret_offset(&self) -> i32 {
        self.character_count()
    }

    fn get_text(&self, start: i32, end: i32) -> String {
        let (start, end) = (
            usize::try_from(start).unwrap(),
            usize::try_from(end).unwrap(),
        );
        let text = self.0.node().text;
        text.chars().take(end).skip(start).collect()
    }

    #[expect(clippy::unused_self, reason = "zbus methods take self")]
    fn get_n_selections(&self) -> i32 {
        0
    }
}

struct EditableText(Element);

#[zbus::interface(name = "org.a11y.atspi.EditableText")]
impl EditableText {
    fn insert_text(&self, _at: i32, text: &str, _length: i32) -> bool {
        self.0
            .world
            .change(self.0.path, |node| node.text.push_str(text));
        true
    }
}

/// Serve `world` and register it as an app. It answers while this lives.
pub(super) async fn serve(atspi_address: &str, world: &Arc<World>) -> zbus::Connection {
    let connection = zbus::connection::Builder::address(atspi_address)
        .unwrap()
        .build()
        .await
        .unwrap();
    let app = connection.unique_name().unwrap().to_string();
    let paths: Vec<&str> = world.nodes.lock().keys().copied().collect();
    let server = connection.object_server();
    for path in paths {
        let element = Element {
            world: world.clone(),
            path,
            app: app.clone(),
        };
        server.at(path, Accessible(element.clone())).await.unwrap();
        server.at(path, Component(element.clone())).await.unwrap();
        server.at(path, Action(element.clone())).await.unwrap();
        server.at(path, Text(element.clone())).await.unwrap();
        server.at(path, EditableText(element)).await.unwrap();
    }
    let plug = (app.as_str(), ObjectPath::try_from(APP).unwrap());
    connection
        .call_method(
            Some(REGISTRY.0),
            REGISTRY.1,
            Some("org.a11y.atspi.Socket"),
            "Embed",
            &(plug,),
        )
        .await
        .unwrap();
    connection
}
