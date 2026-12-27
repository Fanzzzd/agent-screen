use super::*;
use agent_screen_mcp::ClientEnv;
use agent_screen_mcp::pipe::{Hello, PIPE_PROTOCOL_VERSION};
use agent_screen_mcp::process::Identity;
use futures::StreamExt;
use std::time::{Duration, Instant};
use tokio::io::AsyncBufReadExt;
use tokio::io::{AsyncWriteExt, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

/// macOS as a test describes it: every pid has `parent`, runs
/// `AgentScreen` with `arguments`, and has pid version `version`.
#[derive(Default)]
struct Fake {
    parent: Mutex<Option<i32>>,
    arguments: Mutex<Vec<String>>,
    version: Mutex<Option<u32>>,
    ended: Mutex<Vec<i32>>,
}

struct FakeProcesses(Arc<Fake>);

impl Processes for FakeProcesses {
    fn parent(&self, _: i32) -> Option<i32> {
        *self.0.parent.lock()
    }
    fn executable(&self, _: i32) -> Option<PathBuf> {
        Some("/Applications/Agent Screen.app/Contents/MacOS/AgentScreen".into())
    }
    fn arguments(&self, _: i32) -> Option<Vec<String>> {
        Some(self.0.arguments.lock().clone())
    }
    fn version(&self, _: i32) -> Option<u32> {
        *self.0.version.lock()
    }
    fn terminate(&self, pid: i32) -> bool {
        self.0.ended.lock().push(pid);
        true
    }
}

fn orphan(arguments: &[&str]) -> Arc<Fake> {
    let fake = Arc::new(Fake::default());
    *fake.parent.lock() = Some(1);
    *fake.arguments.lock() = arguments.iter().map(ToString::to_string).collect();
    fake
}

/// The app's control side, with `fake` as macOS; the test process is
/// not the app, so the sweep may pick it.
fn shared(fake: &Arc<Fake>, ledger: Ledger) -> (Arc<Shared>, mpsc::UnboundedReceiver<Event>) {
    let (events, rx) = mpsc::unbounded();
    let shared = Shared {
        app: 1,
        ..Shared::new(
            events,
            Arc::new(ledger),
            Box::new(FakeProcesses(fake.clone())),
        )
    };
    (Arc::new(shared), rx)
}

/// A client of the socket, served by `accept` as the app serves one.
fn connect(shared: &Arc<Shared>) -> (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf) {
    let (client, app_end) = UnixStream::pair().unwrap();
    tokio::spawn(accept(app_end, shared.connection(), shared.clone()));
    let (reader, writer) = client.into_split();
    (BufReader::new(reader).lines(), writer)
}

fn hello(connection: &str) -> Vec<u8> {
    Hello {
        version: PIPE_PROTOCOL_VERSION,
        client: ClientEnv {
            pid: 4321,
            connection: Some(connection.into()),
            cwd: "/w/proj".into(),
            env: std::collections::BTreeMap::default(),
        },
        parent_pid: 4320,
        build: None,
        resumed: false,
    }
    .line()
}

async fn send(writer: &mut OwnedWriteHalf, value: Value) {
    writer
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
}

async fn next(lines: &mut Lines<BufReader<OwnedReadHalf>>) -> Option<Value> {
    let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
        .await
        .expect("a line from the app")
        .unwrap()?;
    Some(serde_json::from_str(&line).unwrap())
}

/// The next request the app hears, skipping connections closing.
async fn request(
    events: &mut mpsc::UnboundedReceiver<Event>,
) -> (String, Map<String, Value>, oneshot::Sender<Reply>) {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(5), events.next())
            .await
            .expect("an event")
            .expect("open");
        if let Event::Request {
            method,
            params,
            reply,
            ..
        } = event
        {
            return (method, params, reply);
        }
    }
}

/// A pipe's hello and an MCP handshake, as a client on 2025-06-18.
async fn handshake(
    connection: &str,
    shared: &Arc<Shared>,
) -> (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf) {
    let (mut lines, mut writer) = connect(shared);
    writer.write_all(&hello(connection)).await.unwrap();
    assert_eq!(
        next(&mut lines).await.unwrap()["result"]["version"],
        PIPE_PROTOCOL_VERSION
    );
    send(&mut writer, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } } })).await;
    assert_eq!(
        next(&mut lines).await.unwrap()["result"]["protocolVersion"],
        "2025-06-18"
    );
    send(
        &mut writer,
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await;
    (lines, writer)
}

fn create_display() -> Value {
    json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "create_display", "arguments": {} } })
}

fn made() -> Map<String, Value> {
    json!({ "displayId": 7, "width": 1280, "height": 800, "scale": 1 })
        .as_object()
        .unwrap()
        .clone()
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn a_pipe_gets_a_host_whose_connections_close_with_it() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events) = shared(&fake, Ledger::default());
        let (mut lines, mut writer) = handshake("conn-a", &shared).await;

        send(&mut writer, create_display()).await;
        let (method, params, reply) = request(&mut events).await;
        assert_eq!(method, "createDisplay");
        assert_eq!(params["sessionKey"], "pipe:conn-a");
        reply.send(Ok(made())).unwrap();
        let created = next(&mut lines).await.unwrap();
        assert_eq!(created["result"]["structuredContent"]["display_id"], 7, "{created}");

        // A call the app holds, as wait_for_control does, then the
        // client goes.
        send(&mut writer, json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wait_for_control", "arguments": { "display_id": 7 } } })).await;
        let (method, _, _held) = request(&mut events).await;
        assert_eq!(method, "waitForControl");
        drop(writer);
        let gone = Instant::now();
        let closed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(Event::Closed { .. }) = events.next().await {
                    return;
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "the app never heard the session's connection close");
        assert!(gone.elapsed() < Duration::from_secs(1), "closed after {:?}", gone.elapsed());
    });
}

#[test]
fn a_connection_the_host_opens_after_its_pipe_ended_serves_nothing() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events) = shared(&fake, Ledger::default());
        let closed = CancellationToken::new();
        let AppLink::Session(open) = in_process(shared.clone(), closed.clone(), None) else {
            panic!("not in process");
        };
        closed.cancel();
        // A call still running opens a connection and sends at once:
        // the line and the close are both there when it is read. The
        // host may also end the connection before the line goes, and
        // then the write finds the pipe broken; either way nothing may
        // be served.
        for _ in 0..20 {
            let (reader, mut writer) = open(None);
            match writer
                .write_all(b"{\"id\":1,\"method\":\"listDisplays\"}\n")
                .await
            {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
                Err(error) => panic!("the write failed: {error}"),
            }
            let mut lines = BufReader::new(reader).lines();
            let end = tokio::time::timeout(Duration::from_secs(5), lines.next_line()).await;
            assert_eq!(end.expect("the connection ends").unwrap(), None);
            let event = tokio::time::timeout(Duration::from_secs(5), events.next())
                .await
                .expect("an event")
                .expect("open");
            if let Event::Request { method, .. } = event {
                panic!("served {method} after the pipe ended");
            }
        }
    });
}

#[test]
fn a_session_adopts_only_apps_whose_pid_still_has_the_same_process() {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the ledger takes an identity lookup that may find nothing"
    )]
    fn identify(pid: i64) -> Option<Identity> {
        Some(Identity {
            start_us: if pid == 100 { 1 } else { 2 },
            executable: "/Applications/App.app/Contents/MacOS/App".into(),
        })
    }
    let dir = tempfile::tempdir().unwrap();
    // An earlier version's ledger file, which the store imports.
    let file = dir.path().join("ledger-test.json");
    let then = json!({ "start_us": 1, "executable": "/Applications/App.app/Contents/MacOS/App" });
    // The previous run: pid 100 still runs that app; macOS gave 666 to
    // another process since.
    fs_err::write(
        &file,
        json!([{ "display": 3, "session": "pipe:conn-r", "apps": [
            { "pid": 100, "process": then },
            { "pid": 666, "process": then },
        ] }])
        .to_string(),
    )
    .unwrap();
    let store = agent_screen_store::Store::open(dir.path(), Some("test"));
    let ledger = Ledger::persistent_with(Box::leak(Box::new(store)), identify, None);
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events) = shared(&fake, ledger);
        let (_lines, mut writer) = handshake("conn-r", &shared).await;
        send(&mut writer, create_display()).await;
        let (method, params, _reply) = request(&mut events).await;
        assert_eq!(method, "createDisplay");
        assert_eq!(
            params["adoptGroups"],
            json!([{ "display": 3, "pids": [100] }])
        );
        assert!(!params.contains_key("adopt"));
    });
}

async fn until(what: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if what() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    what()
}

#[test]
fn the_sweep_ends_only_an_mcp_peer_launchd_adopted_and_still_the_same_process() {
    runtime().block_on(async {
        let me = crate::num::own_pid();
        let fake = orphan(&["AgentScreen", "mcp", "--v1"]);
        // The test process's own pid version, as its socket reports it.
        *fake.version.lock() = crate::mac::app::pid_version(me);
        assert!(fake.version.lock().is_some());
        let (shared, _events) = shared(&fake, Ledger::default());

        // Another launch of the app looks for a running one and says
        // nothing: never a peer, never swept.
        let (_probe_lines, _probe) = connect(&shared);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(shared.peers.lock().is_empty());
        sweep_orphans(&shared);
        assert!(fake.ended.lock().is_empty());

        // A v1 MCP process says what it wants: a peer, and an orphan.
        let (_lines, mut writer) = connect(&shared);
        send(&mut writer, json!({ "id": 1, "method": "listDisplays" })).await;
        assert!(until(|| fake.ended.lock().contains(&me)).await);
        // The sweep ends the process before it drops the peer.
        assert!(until(|| shared.peers.lock().is_empty()).await);

        // The same peer, read again with another command line or with
        // its pid given to another process, stays.
        let peer = Peer {
            pid: 500,
            version: Some(9),
        };
        shared.peers.lock().insert(90, peer);
        *fake.version.lock() = Some(9);
        *fake.arguments.lock() = vec!["AgentScreen".into()];
        sweep_orphans(&shared);
        *fake.arguments.lock() = vec!["AgentScreen".into(), "mcp".into()];
        *fake.version.lock() = Some(10);
        sweep_orphans(&shared);
        assert!(!fake.ended.lock().contains(&500));
        *fake.version.lock() = Some(9);
        sweep_orphans(&shared);
        assert!(fake.ended.lock().contains(&500));
    });
}

#[test]
fn a_v1_peer_leaves_at_its_end_with_a_reply_pending() {
    runtime().block_on(async {
        let fake = orphan(&["AgentScreen", "mcp", "--v1"]);
        // Its client runs.
        *fake.parent.lock() = Some(4242);
        let (shared, mut events) = shared(&fake, Ledger::default());
        let (_lines, mut writer) = connect(&shared);
        send(
            &mut writer,
            json!({ "id": 1, "method": "waitForControl", "params": {} }),
        )
        .await;
        let (_, _, _held) = request(&mut events).await;
        assert_eq!(shared.peers.lock().len(), 1);
        drop(writer);
        assert!(until(|| shared.peers.lock().is_empty()).await);
        assert!(fake.ended.lock().is_empty());
    });
}

#[test]
fn another_users_connection_is_refused() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (events, _rx) = mpsc::unbounded();
        // SAFETY: `getuid` takes no arguments, reads no memory and cannot fail.
        let other_uid = unsafe { libc::getuid() } + 1;
        let shared = Arc::new(Shared {
            uid: other_uid,
            ..Shared::new(events, Arc::default(), Box::new(FakeProcesses(fake)))
        });
        let (mut lines, mut writer) = connect(&shared);
        writer.write_all(&hello("conn-u")).await.ok();
        assert_eq!(next(&mut lines).await, None);
        assert!(shared.peers.lock().is_empty());
    });
}

#[test]
fn non_object_and_malformed_requests_are_ignored_before_valid_requests() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events) = shared(&fake, Ledger::default());
        let (mut lines, mut writer) = connect(&shared);
        for line in [
            r#"[1,"createDisplay",{}]"#,
            r#""hello""#,
            r#"{"id":2}"#,
            r#"{"id":3,"method":"createDisplay","params":{"title":"valid"}}"#,
        ] {
            writer
                .write_all(format!("{line}\n").as_bytes())
                .await
                .unwrap();
        }
        let (method, params, respond) = request(&mut events).await;
        assert_eq!(method, "createDisplay");
        assert_eq!(params["title"], "valid");
        respond.send(Ok(made())).unwrap();
        let reply = next(&mut lines).await.expect("valid request gets a reply");
        assert_eq!(reply["id"], 3);
        assert_eq!(reply["result"]["displayId"], 7);
    });
}

#[test]
fn cancelling_closed_token_aborts_pending_responders_immediately() {
    runtime().block_on(async {
        let (client_writes, server_reads) = tokio::io::duplex(4096);
        let (server_writes, client_reads) = tokio::io::duplex(4096);
        let fake = orphan(&[]);
        let (shared, mut events_rx) = shared(&fake, Ledger::default());
        let closed = CancellationToken::new();
        let requests = Requests {
            shared,
            connection: 99,
            session: true,
        };
        let task = tokio::spawn(serve::serve_v1(
            BufReader::new(server_reads),
            server_writes,
            None,
            requests,
            closed.clone(),
            None,
        ));
        let mut client_writes = client_writes;
        client_writes
            .write_all(b"{\"id\":1,\"method\":\"waitForControl\",\"params\":{}}\n")
            .await
            .unwrap();
        let (method, _, reply_tx) = request(&mut events_rx).await;
        assert_eq!(method, "waitForControl");
        assert!(!reply_tx.is_canceled());
        // Cancelling the pipe token stops `serve`, notifies `Event::Closed`,
        // aborts its responder task, and closes the writer without waiting for
        // `reply_tx` to resolve.
        closed.cancel();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("serve exits immediately on cancel")
            .unwrap();
        assert!(
            reply_tx.is_canceled(),
            "responder task must be aborted when pipe closes"
        );
        let event = tokio::time::timeout(Duration::from_secs(2), events_rx.next())
            .await
            .expect("Event::Closed arrives promptly");
        assert!(matches!(event, Some(Event::Closed { connection: 99 })));
        let mut client_lines = BufReader::new(client_reads).lines();
        let eof = tokio::time::timeout(Duration::from_secs(2), client_lines.next_line())
            .await
            .expect("writer closes client read half on cancel")
            .unwrap();
        assert_eq!(eof, None);
    });
}

#[test]
fn input_eof_cancels_only_its_wait_and_keeps_the_session() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events) = shared(&fake, Ledger::default());
        let closed = CancellationToken::new();
        let AppLink::Session(open) = in_process(shared, closed.clone(), None) else {
            panic!("not in process");
        };
        let (_session, mut main) = open(None);
        let (_reader, mut input) = open(Some(CancellationToken::new()));
        input
            .write_all(b"{\"id\":1,\"method\":\"key\"}\n")
            .await
            .unwrap();
        let Some(Event::Request {
            connection,
            input_wait,
            reply,
            ..
        }) = events.next().await
        else {
            panic!("missing input")
        };
        assert!(!input_wait.is_cancelled());
        drop(input);
        tokio::time::timeout(Duration::from_secs(1), input_wait.cancelled())
            .await
            .expect("wait detached");
        assert!(until(|| reply.is_canceled()).await);
        main.write_all(b"{\"id\":2,\"method\":\"listWindows\"}\n")
            .await
            .unwrap();
        let Some(Event::Request {
            connection: next,
            input_wait,
            ..
        }) = events.next().await
        else {
            panic!("input closed the session")
        };
        assert_eq!(next, connection);
        assert!(!input_wait.is_cancelled());
        closed.cancel();
    });
}

#[test]
fn in_process_cancel_mid_request_exits_serve_and_writer_cleanly() {
    runtime().block_on(async {
        let fake = Arc::new(Fake::default());
        let (shared, mut events_rx) = shared(&fake, Ledger::default());
        let closed = CancellationToken::new();
        let AppLink::Session(open) = in_process(shared, closed.clone(), None) else {
            panic!("not in process");
        };
        let (reader, mut writer) = open(None);
        writer
            .write_all(b"{\"id\":1,\"method\":\"waitForControl\",\"params\":{}}\n")
            .await
            .unwrap();
        let (method, _, reply_tx) = request(&mut events_rx).await;
        assert_eq!(method, "waitForControl");
        assert!(!reply_tx.is_canceled());

        closed.cancel();

        let event = tokio::time::timeout(Duration::from_secs(2), events_rx.next())
            .await
            .expect("Event::Closed arrives after in_process cancel");
        assert!(matches!(event, Some(Event::Closed { .. })));

        let mut lines = BufReader::new(reader).lines();
        let eof = tokio::time::timeout(Duration::from_secs(2), lines.next_line())
            .await
            .expect("in_process writer reaches EOF on cancel")
            .unwrap();
        assert_eq!(eof, None);
        assert!(
            until(|| reply_tx.is_canceled()).await,
            "in_process responder task must abort on cancel"
        );
    });
}

/// One display of session "s", which the ledger saves.
fn one_display() -> crate::model::Displays<()> {
    let mut displays = crate::model::Displays::default();
    let owner = crate::model::Owner {
        session_key: "s".into(),
        client: "Claude Code".into(),
        title: String::new(),
        connection: 1,
    };
    displays.add(3, "Agent".into(), (1280.0, 800.0), Some(owner), ());
    displays
}

/// The main thread keeps the ledger on every change of the model, and a
/// request's reply waits for what an earlier call left to write.
#[tokio::test]
async fn a_reply_waits_for_the_ledger_and_the_main_thread_does_not() {
    let store: &'static agent_screen_store::Store =
        Box::leak(Box::new(agent_screen_store::Store::open_in_memory()));
    let ledger = Ledger::persistent(store);
    let seen = Mutex::default();
    let displays = one_display();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    store.later(move || {
        wait.recv().ok();
    });

    drop(keep(&ledger, &seen, &displays));
    let reply = tokio::spawn(keep(&ledger, &seen, &displays).wait());
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!reply.is_finished());

    drop(go);
    reply.await.unwrap();
    let next_run = Ledger::persistent(store);
    assert_eq!(next_run.orphans("s"), Some(vec![(3, Vec::new())]));
}

/// The displays often stay as they are after a write that failed, so the
/// next look at them has to save them.
#[tokio::test]
async fn a_ledger_the_store_failed_to_write_is_saved_by_the_next_unchanged_keep() {
    let dir = tempfile::tempdir().unwrap();
    let store: &'static agent_screen_store::Store =
        Box::leak(Box::new(agent_screen_store::Store::open(dir.path(), None)));
    let ledger = Ledger::persistent(store);
    let seen = Mutex::default();
    let displays = one_display();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite3")).unwrap();
    let saved = || {
        let session = "SELECT count(*) FROM record WHERE value LIKE '%\"session\":\"s\"%'";
        db.query_row(session, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    db.execute_batch(
        "CREATE TRIGGER disk_full BEFORE INSERT ON record
         BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
    )
    .unwrap();

    // The replies go out all the same.
    keep(&ledger, &seen, &displays).wait().await;
    keep(&ledger, &seen, &displays).wait().await;
    assert_eq!(saved(), 0);

    db.execute_batch("DROP TRIGGER disk_full").unwrap();
    keep(&ledger, &seen, &displays).wait().await;
    assert_eq!(saved(), 1);
    assert!(!ledger.save_failed());
}

#[test]
fn a_restart_waits_for_running_requests_and_takes_no_more() {
    let intake = Intake::default();
    let running = intake.begin().unwrap();
    assert!(!intake.close(Duration::from_millis(1)), "one still runs");
    assert!(intake.begin().is_none());
    std::thread::scope(|scope| {
        scope.spawn(|| drop(running));
        assert!(intake.close(Duration::from_secs(20)));
    });
}
