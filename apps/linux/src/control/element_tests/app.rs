//! A stand-in app on a real private AT-SPI2 bus: two windows of one process
//! whose elements a test can move, rename, take away or hold up.

use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use zbus::zvariant::{ObjectPath, OwnedObjectPath};

pub(super) const APP: &str = "/app";
pub(super) const NOWHERE: &str = "/org/a11y/atspi/null";
const REGISTRY: (&str, &str) = ("org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root");

pub(super) const FRAME: u32 = 23;
pub(super) const PANEL: u32 = 39;
pub(super) const LIST: u32 = 31;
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
    /// What the app says once a press ran.
    pub press_answer: Mutex<Result<bool, &'static str>>,
    /// The calls that no longer get an answer, by D-Bus name, and the
    /// elements that answer none.
    pub stuck: Mutex<&'static [&'static str]>,
    /// What `stuck` becomes once the app said how long a text is.
    pub stuck_next: Mutex<Option<&'static [&'static str]>>,
    /// The calls that fail, and the interface the app says it has not.
    pub broken: Mutex<&'static [&'static str]>,
    pub lacks: Mutex<&'static str>,
    pub selection: Mutex<Option<(i32, i32)>>,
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
            press_answer: Mutex::new(Ok(true)),
            stuck: Mutex::default(),
            stuck_next: Mutex::default(),
            broken: Mutex::default(),
            lacks: Mutex::default(),
            selection: Mutex::default(),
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

    /// Never returns while the app leaves `call` without an answer.
    async fn answers(&self, call: &str) {
        let stuck = *self.world.stuck.lock();
        if stuck.contains(&call) || stuck.contains(&self.path) {
            std::future::pending::<()>().await;
        }
    }

    /// As [`Self::answers`], or fails if `call` is broken.
    async fn works(&self, call: &str) -> zbus::fdo::Result<()> {
        self.answers(call).await;
        if self.world.broken.lock().contains(&call) {
            return Err(zbus::fdo::Error::Failed(format!("{call} is broken")));
        }
        Ok(())
    }

    fn reference(&self, path: &str) -> Ref {
        let app = if path == NOWHERE { "" } else { &self.app };
        (app.into(), ObjectPath::try_from(path).unwrap().into())
    }
}

struct Accessible(Element);

#[zbus::interface(name = "org.a11y.atspi.Accessible")]
impl Accessible {
    #[zbus(property)]
    async fn name(&self) -> String {
        self.0.answers("Name").await;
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

    async fn get_children(&self) -> Vec<Ref> {
        self.0.answers("GetChildren").await;
        let children = self.0.world.children(self.0.path);
        children.into_iter().map(|c| self.0.reference(c)).collect()
    }

    async fn get_role(&self) -> u32 {
        self.0.answers("GetRole").await;
        self.0.node().role
    }

    async fn get_state(&self) -> Vec<u32> {
        self.0.answers("GetState").await;
        vec![1 << 8 | 1 << 24, 0]
    }

    fn get_interfaces(&self) -> Vec<String> {
        let mut all = vec!["org.a11y.atspi.Component", "org.a11y.atspi.Text"];
        all.retain(|name| *name != *self.0.world.lacks.lock());
        all.into_iter().map(Into::into).collect()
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
        self.0.answers("GetExtents").await;
        self.0.node().extents
    }

    async fn grab_focus(&self) -> bool {
        self.0.answers("GrabFocus").await;
        true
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

    async fn do_action(&self, _index: i32) -> zbus::fdo::Result<bool> {
        self.0.world.press_began.add_permits(1);
        self.0.world.press_may_end.acquire().await.unwrap().forget();
        self.0.world.pressed.lock().push(self.0.path);
        self.0.answers("DoAction").await;
        let answer = *self.0.world.press_answer.lock();
        answer.map_err(|why| zbus::fdo::Error::Failed(why.into()))
    }
}

struct Text(Element);

#[zbus::interface(name = "org.a11y.atspi.Text")]
impl Text {
    #[zbus(property)]
    async fn character_count(&self) -> zbus::fdo::Result<i32> {
        self.0.works("CharacterCount").await?;
        if let Some(next) = self.0.world.stuck_next.lock().take() {
            *self.0.world.stuck.lock() = next;
        }
        Ok(self.caret_offset())
    }

    #[zbus(property)]
    fn caret_offset(&self) -> i32 {
        i32::try_from(self.0.node().text.chars().count()).unwrap()
    }

    async fn get_text(&self, start: i32, end: i32) -> zbus::fdo::Result<String> {
        self.0.works("GetText").await?;
        let (start, end) = (
            usize::try_from(start).unwrap(),
            usize::try_from(end).unwrap(),
        );
        let text = self.0.node().text;
        Ok(text.chars().take(end).skip(start).collect())
    }

    async fn get_n_selections(&self) -> zbus::fdo::Result<i32> {
        self.0.works("GetNSelections").await?;
        Ok(self.0.world.selection.lock().map_or(0, |_| 1))
    }

    async fn get_selection(&self, _index: i32) -> zbus::fdo::Result<(i32, i32)> {
        self.0.works("GetSelection").await?;
        Ok(self.0.world.selection.lock().unwrap_or_default())
    }
}

struct EditableText(Element);

#[zbus::interface(name = "org.a11y.atspi.EditableText")]
impl EditableText {
    async fn insert_text(&self, _at: i32, text: &str, _length: i32) -> bool {
        self.0.answers("InsertText").await;
        self.0
            .world
            .change(self.0.path, |node| node.text.push_str(text));
        true
    }

    async fn set_text_contents(&self, text: &str) -> bool {
        self.0.answers("SetTextContents").await;
        self.0
            .world
            .change(self.0.path, |node| node.text = text.into());
        true
    }
}

/// Serve `world` and register it as an app. It answers while this lives.
pub(super) async fn serve(atspi_address: &str, world: &Arc<World>) -> zbus::Connection {
    let connection = zbus::connection::Builder::address(atspi_address)
        .unwrap()
        // As the reader's own, for a test that asks over this one.
        .method_timeout(Duration::from_millis(1500))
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
    register(&connection).await;
    connection
}

async fn register(connection: &zbus::Connection) {
    let app = connection.unique_name().unwrap().as_str();
    let plug = (app, ObjectPath::try_from(APP).unwrap());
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
}

/// The bus address of the app that [`hung_app`] is to play.
const HUNG_ON: &str = "AGENT_SCREEN_TEST_HUNG_ON";

/// Register an app of another process that never answers anything. It ends
/// once the process it gives is dropped.
pub(super) async fn hang_beside(
    atspi_address: &str,
    connection: &zbus::Connection,
) -> tokio::process::Child {
    let hung = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "control::element_tests::app::hung_app"])
        .env(HUNG_ON, atspi_address)
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while registered(connection).await < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the hung app registers");
    hung
}

/// How many apps the registry knows.
async fn registered(connection: &zbus::Connection) -> usize {
    let accessible = Some("org.a11y.atspi.Accessible");
    let reply = connection
        .call_method(Some(REGISTRY.0), REGISTRY.1, accessible, "GetChildren", &())
        .await
        .unwrap();
    reply.body().deserialize::<Vec<Ref>>().unwrap().len()
}

/// The process [`hang_beside`] starts. Its connection serves no object, so
/// zbus leaves every call without an answer. A run of the tests skips it.
#[tokio::test]
async fn hung_app() {
    let Ok(address) = std::env::var(HUNG_ON) else {
        return;
    };
    let connection = zbus::connection::Builder::address(address.as_str())
        .unwrap()
        .build()
        .await
        .unwrap();
    register(&connection).await;
    // Longer than any test, in case its parent could not end it.
    tokio::time::sleep(Duration::from_mins(1)).await;
}
