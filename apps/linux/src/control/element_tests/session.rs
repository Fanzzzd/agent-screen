//! A session's stream and those of its input calls, opened as the MCP host
//! opens them.

use super::*;
use crate::control::server::{Shared, in_process_link};
use agent_screen_mcp::AppLink;
use agent_screen_mcp::endpoint::{Reader, Writer};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio_util::sync::CancellationToken;

/// The first connection the app opens.
const SESSION: u64 = 1;
const SOON: Duration = Duration::from_secs(1);

struct Stream {
    lines: Lines<BufReader<Reader>>,
    writer: Writer,
}

impl Stream {
    fn on((reader, writer): (Reader, Writer)) -> Self {
        Self {
            lines: BufReader::new(reader).lines(),
            writer,
        }
    }

    async fn send(&mut self, method: &str, mut params: Value) {
        params["displayId"] = json!(1);
        params["sessionKey"] = json!("s");
        let line = json!({ "id": 1, "method": method, "params": params });
        let line = format!("{line}\n");
        self.writer.write_all(line.as_bytes()).await.unwrap();
    }

    /// The next reply, or None at the stream's end.
    async fn reply(&mut self) -> Option<Value> {
        let line = tokio::time::timeout(SOON, self.lines.next_line());
        let line = line.await.expect("no reply").unwrap()?;
        Some(serde_json::from_str(&line).unwrap())
    }

    /// Hang up, and wait until the app has ended the stream too.
    async fn hang_up(self) {
        let Self { mut lines, writer } = self;
        drop(writer);
        let end = tokio::time::timeout(SOON, lines.next_line());
        assert_eq!(end.await.expect("still open").unwrap(), None);
    }
}

/// The host's side of one MCP client's pipe.
struct Host {
    desk: Arc<Desk>,
    link: AppLink,
}

impl Host {
    async fn open() -> Self {
        let desk = Desk::open().await;
        let shared = Shared::new(desk.core.clone(), desk.ledger.clone());
        let link = in_process_link(shared, CancellationToken::new());
        Self { desk, link }
    }

    fn stream(&self, input_wait: Option<CancellationToken>) -> Stream {
        let AppLink::Session(open) = &self.link else {
            panic!("input calls share the session's stream");
        };
        Stream::on(open(input_wait))
    }

    /// Start a click on an element that no longer says where it is, on a
    /// stream of its own, and wait until it is under way.
    async fn stalled_click(&self, tile: usize, wait: &CancellationToken) -> Stream {
        let mut input = self.stream(Some(wait.clone()));
        *self.desk.world.silent.lock() = Some("/second/tile");
        input
            .send("elementAction", act(SECOND, tile, "press"))
            .await;
        soon(self.desk.world.asked.acquire())
            .await
            .unwrap()
            .forget();
        input
    }

    fn has_session(&self) -> bool {
        self.desk.core.session_of_connection(SESSION).is_some()
    }
}

async fn soon<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(SOON, what).await.expect("still busy")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_input_call_ends_alone() {
    for hangs_up in [false, true] {
        let host = Host::open().await;
        let desk = &host.desk;
        let mut session = host.stream(None);
        let wait = json!({
            "windowId": FIRST, "waitId": 1, "timeoutSeconds": 20,
            "conditions": { "appears": { "text": "Sent" } },
        });
        session.send("waitForChange", wait).await;
        soon(async {
            while !desk.core.is_waiting(SESSION, 1) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let (x, y) = FIELDS;
        let mut down = host.stream(Some(CancellationToken::new()));
        down.send("mouseDown", json!({ "x": x, "y": y })).await;
        assert_eq!(down.reply().await.unwrap()["result"]["ok"], true);
        down.hang_up().await;
        let tile = desk.number(SECOND, "Tile").await;

        let cancel = CancellationToken::new();
        let mut input = host.stalled_click(tile, &cancel).await;
        if hangs_up {
            input.hang_up().await;
        } else {
            cancel.cancel();
            let cancelled = input.reply().await.unwrap();
            assert_eq!(cancelled["error"]["code"], "failed", "{cancelled}");
        }
        assert!(desk.clicks.lock().is_empty());
        assert!(host.has_session());

        let mut next = host.stream(Some(CancellationToken::new()));
        next.send("click", json!({ "x": x, "y": y })).await;
        assert_eq!(next.reply().await.unwrap()["result"]["ok"], true);
        assert_eq!(*desk.clicks.lock(), [FIELDS]);
        next.hang_up().await;
        assert!(host.has_session());
        // The button of the first call stayed down all along.
        assert!(desk.button_down());
        assert_eq!(desk.releases.available_permits(), 0);

        // The session still waits for its change.
        desk.world.change("/first/link", |n| n.name = "Sent".into());
        let fired = tokio::time::timeout(Duration::from_secs(5), session.lines.next_line());
        let fired: Value = serde_json::from_str(&fired.await.unwrap().unwrap().unwrap()).unwrap();
        assert_eq!(fired["result"]["outcome"], "fired", "{fired}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_its_stream_ends_the_session_and_its_input() {
    let host = Host::open().await;
    let desk = &host.desk;
    let (x, y) = FIELDS;
    let session = host.stream(None);
    let mut down = host.stream(Some(CancellationToken::new()));
    down.send("mouseDown", json!({ "x": x, "y": y })).await;
    assert_eq!(down.reply().await.unwrap()["result"]["ok"], true);
    down.hang_up().await;
    // The button stays down for the calls after it.
    assert!(desk.button_down());

    let tile = desk.number(SECOND, "Tile").await;
    let mut input = host.stalled_click(tile, &CancellationToken::new()).await;
    let (wait, waits) = desk.core.register_wait(SESSION, 7);
    assert_ne!(wait, 0);
    session.hang_up().await;
    assert_eq!(input.reply().await, None);
    soon(desk.releases.acquire()).await.unwrap().forget();
    assert!(!desk.button_down());
    soon(waits.cancelled()).await;
    assert!(!host.has_session());
    assert!(desk.clicks.lock().is_empty());

    // An input call that comes too late is served by nobody.
    let mut late = host.stream(Some(CancellationToken::new()));
    assert_eq!(late.reply().await, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_input_stream_before_its_session_serves_nothing() {
    let host = Host::open().await;
    let mut early = host.stream(Some(CancellationToken::new()));
    assert_eq!(early.reply().await, None);
}
