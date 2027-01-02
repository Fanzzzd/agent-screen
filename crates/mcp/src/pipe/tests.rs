use super::*;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

fn hello() -> Hello {
    Hello {
        version: PIPE_PROTOCOL_VERSION,
        client: ClientEnv {
            pid: 77,
            connection: Some("77-test".into()),
            cwd: "/w/proj".into(),
            env: [("CLAUDE_CODE_SESSION_ID".to_string(), "s1".to_string())]
                .into_iter()
                .collect(),
        },
        parent_pid: 76,
        build: None,
        resumed: false,
    }
}

/// The app's end of each connection the pipe opens.
type Accepted = UnboundedReceiver<DuplexStream>;

type Connecting = std::pin::Pin<Box<dyn Future<Output = Result<(Reader, Writer), String>> + Send>>;

/// A connector whose connections the test answers as the app, failing
/// while `down` holds a message.
fn connector(down: Arc<Mutex<Option<String>>>) -> (impl Fn() -> Connecting, Accepted) {
    let (tx, rx): (UnboundedSender<DuplexStream>, _) = unbounded_channel();
    let connect = move || {
        let tx = tx.clone();
        let down = down.lock().clone();
        Box::pin(async move {
            if let Some(message) = down {
                return Err(message);
            }
            let (pipe_end, app_end) = duplex(1 << 16);
            tx.send(app_end).unwrap();
            let (r, w) = tokio::io::split(pipe_end);
            Ok((Box::new(r) as Reader, Box::new(w) as Writer))
        }) as Connecting
    };
    (connect, rx)
}

struct Client {
    to_pipe: tokio::io::WriteHalf<DuplexStream>,
    from_pipe: tokio::io::Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
}

impl Client {
    async fn send(&mut self, value: Value) {
        let mut line = serde_json::to_vec(&value).unwrap();
        line.push(b'\n');
        self.to_pipe.write_all(&line).await.unwrap();
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.from_pipe.next_line())
            .await
            .expect("a line from the pipe")
            .unwrap()
            .expect("the pipe is open");
        serde_json::from_str(&line).unwrap()
    }
}

struct FakeApp {
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
    out: tokio::io::WriteHalf<DuplexStream>,
}

impl FakeApp {
    async fn accept(accepted: &mut Accepted) -> Self {
        let stream = tokio::time::timeout(Duration::from_secs(5), accepted.recv())
            .await
            .expect("a connection")
            .unwrap();
        let (r, w) = tokio::io::split(stream);
        Self {
            lines: BufReader::new(r).lines(),
            out: w,
        }
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("a line from the pipe")
            .unwrap()
            .expect("open");
        serde_json::from_str(&line).unwrap()
    }
    async fn send(&mut self, value: Value) {
        let mut line = serde_json::to_vec(&value).unwrap();
        line.push(b'\n');
        self.out.write_all(&line).await.unwrap();
    }
    /// Read the hello and accept it, as a version 2 app does.
    async fn hello(&mut self) -> Hello {
        let line = self.next().await;
        let FirstLine::Pipe(hello) = first_line(&line.to_string()) else {
            panic!("not a hello: {line}");
        };
        self.out.write_all(&accept_line()).await.unwrap();
        hello
    }
}

fn start(down: Arc<Mutex<Option<String>>>) -> (Client, Accepted, JoinHandle<std::io::Result<()>>) {
    start_within(HELLO_TIMEOUT, down)
}

fn start_within(
    answer_within: Duration,
    down: Arc<Mutex<Option<String>>>,
) -> (Client, Accepted, JoinHandle<std::io::Result<()>>) {
    let (client_end, pipe_end) = duplex(1 << 16);
    let (pipe_in, pipe_out) = tokio::io::split(pipe_end);
    let (connect, accepted) = connector(down);
    let task = tokio::spawn(async move {
        run_within(answer_within, pipe_in, pipe_out, hello(), connect).await
    });
    let (r, w) = tokio::io::split(client_end);
    (
        Client {
            to_pipe: w,
            from_pipe: BufReader::new(r).lines(),
        },
        accepted,
        task,
    )
}

fn initialize() -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "claude-code", "version": "2" } } })
}

#[tokio::test]
async fn the_hello_comes_first_then_lines_pass_both_ways_unchanged() {
    let (mut client, mut accepted, _task) = start(Arc::default());
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    let hello = app.hello().await;
    assert_eq!(hello.client.env["CLAUDE_CODE_SESSION_ID"], "s1");
    assert_eq!((hello.client.pid, hello.parent_pid), (77, 76));
    assert!(!hello.resumed);
    assert_eq!(app.next().await, initialize());
    let reply = json!({ "jsonrpc": "2.0", "id": 1, "result": { "serverInfo": { "name": "agent-screen" } } });
    app.send(reply.clone()).await;
    assert_eq!(client.next().await, reply);
    // A notification from the app reaches the client too.
    let note = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
    app.send(note.clone()).await;
    assert_eq!(client.next().await, note);
}

#[tokio::test]
async fn a_restarted_app_gets_the_handshake_again_and_requests_in_flight_fail() {
    let (mut client, mut accepted, _task) = start(Arc::default());
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    app.next().await;
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    client.next().await;
    client
        .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    client.send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "computer" } })).await;
    client.send(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "list_windows" } })).await;
    app.next().await;
    app.next().await;
    app.next().await;
    // The app quits with both calls out.
    drop(app);
    let text = |reply: &Value| {
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let failed = client.next().await;
    assert_eq!(failed["id"], 2);
    assert_eq!(failed["result"]["isError"], true);
    // computer may have typed or clicked: repeating it blindly could
    // do it twice.
    let said = text(&failed);
    assert!(said.contains("closed the connection"), "{said}");
    assert!(said.contains("may or may not have taken effect"), "{said}");
    assert!(!said.contains("Call the tool again"), "{said}");
    // list_windows only reads: calling it again is safe.
    let read = client.next().await;
    assert_eq!(read["id"], 4);
    assert!(text(&read).contains("Call the tool again"), "{read}");

    // The next call reaches the new app after the replayed handshake.
    client
        .send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
        .await;
    let mut app = FakeApp::accept(&mut accepted).await;
    assert!(app.hello().await.resumed);
    let replayed = app.next().await;
    assert_eq!(replayed["method"], "initialize");
    assert_eq!(replayed["id"], REPLAY_ID);
    assert_eq!(replayed["params"], initialize()["params"]);
    assert_eq!(app.next().await["method"], "notifications/initialized");
    assert_eq!(app.next().await["id"], 3);
    // The reply to the replay stays in the pipe.
    app.send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": {} }))
        .await;
    app.send(json!({ "jsonrpc": "2.0", "id": 3, "result": { "tools": [] } }))
        .await;
    assert_eq!(client.next().await["id"], 3);
}

/// Reader wrapper that fires a oneshot when dropped. `forward()` drops its
/// reader only after taking `inflight` to `None`, so awaiting the signal
/// deterministically proves the connection is marked closed.
struct DropSignalReader<R> {
    inner: R,
    on_drop: Option<oneshot::Sender<()>>,
}

impl<R> Drop for DropSignalReader<R> {
    fn drop(&mut self) {
        if let Some(tx) = self.on_drop.take() {
            tx.send(()).ok();
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for DropSignalReader<R> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

/// Writer wrapper that lets the hello write proceed, then on the replay
/// write signals the test to close the app end and waits until `forward()`
/// has exited (marking `inflight = None`) before completing the write.
struct PauseOnReplayWrite<W> {
    inner: W,
    seen_hello: bool,
    on_replay: Option<oneshot::Sender<()>>,
    wait_closed: Option<oneshot::Receiver<()>>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for PauseOnReplayWrite<W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if !self.seen_hello {
            self.seen_hello = true;
            return std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
        }
        if let Some(tx) = self.on_replay.take() {
            tx.send(()).ok();
        }
        if let Some(rx) = self.wait_closed.as_mut() {
            match std::pin::Pin::new(rx).poll(cx) {
                std::task::Poll::Pending => return std::task::Poll::Pending,
                std::task::Poll::Ready(_) => self.wait_closed = None,
            }
        }
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// as-9uf: both the existing connection and the reopened retry connection
/// close and finish their `forward()` teardown before the request registers
/// in `inflight`. The request is never written, the client gets one CLOSED
/// reply (not `MAY_HAVE_RUN`), and the next request recovers cleanly.
#[tokio::test]
async fn a_request_whose_retry_connection_also_closes_is_still_answered() {
    let (first_done_tx, first_done_rx) = oneshot::channel();
    let (retry_done_tx, retry_done_rx) = oneshot::channel();
    let (retry_replay_tx, retry_replay_rx) = oneshot::channel();
    let (conn_tx, mut accepted): (UnboundedSender<DuplexStream>, _) = unbounded_channel();

    let state = Arc::new(Mutex::new((
        0usize,
        Some(first_done_tx),
        Some(retry_done_tx),
        Some(retry_replay_tx),
        Some(retry_done_rx),
    )));
    let connect = move || {
        let conn_tx = conn_tx.clone();
        let state = state.clone();
        Box::pin(async move {
            let (pipe_end, app_end) = duplex(1 << 16);
            conn_tx.send(app_end).unwrap();
            let (r, w) = tokio::io::split(pipe_end);
            let mut guard = state.lock();
            let index = guard.0;
            guard.0 += 1;
            match index {
                0 => {
                    let on_drop = guard.1.take();
                    Ok((
                        Box::new(DropSignalReader { inner: r, on_drop }) as Reader,
                        Box::new(w) as Writer,
                    ))
                }
                1 => {
                    let on_drop = guard.2.take();
                    let on_replay = guard.3.take();
                    let wait_closed = guard.4.take();
                    Ok((
                        Box::new(DropSignalReader { inner: r, on_drop }) as Reader,
                        Box::new(PauseOnReplayWrite {
                            inner: w,
                            seen_hello: false,
                            on_replay,
                            wait_closed,
                        }) as Writer,
                    ))
                }
                _ => Ok((Box::new(r) as Reader, Box::new(w) as Writer)),
            }
        }) as Connecting
    };

    let (client_end, pipe_end) = duplex(1 << 16);
    let (pipe_in, pipe_out) = tokio::io::split(pipe_end);
    let _task = tokio::spawn(async move { run(pipe_in, pipe_out, hello(), connect).await });
    let (cr, cw) = tokio::io::split(client_end);
    let mut client = Client {
        to_pipe: cw,
        from_pipe: BufReader::new(cr).lines(),
    };

    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    app.next().await;
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    client.next().await;

    // Close connection 1 and wait until its `forward()` has set `inflight = None`.
    drop(app);
    tokio::time::timeout(Duration::from_secs(5), first_done_rx)
        .await
        .expect("first forward exited")
        .unwrap();

    // Send a non-read-only tool call: if registration ever won and `forward()`
    // failed it, the reply would be MAY_HAVE_RUN instead of CLOSED.
    client
        .send(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "computer", "arguments": { "action": "left_click" } }
        }))
        .await;

    // Connection 2 accepts hello, then closes as soon as `replay()` starts —
    // before the pipe tries to register request id 2 in `inflight`.
    let mut again = FakeApp::accept(&mut accepted).await;
    assert!(again.hello().await.resumed);
    tokio::time::timeout(Duration::from_secs(5), retry_replay_rx)
        .await
        .expect("retry reached replay")
        .unwrap();
    drop(again);

    let reply = client.next().await;
    assert_eq!(reply["id"], 2);
    assert_eq!(reply["result"]["isError"], true);
    let said = reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(said.contains(CLOSED), "expected CLOSED, got: {said}");
    assert!(
        !said.contains("may or may not have taken effect"),
        "must not emit MAY_HAVE_RUN for unregistered request: {said}"
    );

    // Subsequent request recovers cleanly on connection 3, with no extra
    // reply for id 2 and no stale dispatch of id 2.
    client
        .send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
        .await;
    let mut recovered = FakeApp::accept(&mut accepted).await;
    assert!(recovered.hello().await.resumed);
    assert_eq!(recovered.next().await["id"], REPLAY_ID);
    assert_eq!(recovered.next().await["id"], 3);
    recovered
        .send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": {} }))
        .await;
    recovered
        .send(json!({ "jsonrpc": "2.0", "id": 3, "result": { "tools": [] } }))
        .await;
    let ok = client.next().await;
    assert_eq!(ok["id"], 3);
    assert_eq!(ok["result"]["tools"], json!([]));
}

#[tokio::test]
async fn a_reconnect_on_the_clients_initialized_sends_it_once() {
    let (mut client, mut accepted, _task) = start(Arc::default());
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    app.next().await;
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    client.next().await;
    // The app quits between the client's initialize and its
    // notifications/initialized.
    drop(app);
    tokio::time::sleep(Duration::from_millis(100)).await;
    client
        .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    client
        .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .await;
    let mut app = FakeApp::accept(&mut accepted).await;
    assert!(app.hello().await.resumed);
    assert_eq!(app.next().await["id"], REPLAY_ID);
    assert_eq!(app.next().await["method"], "notifications/initialized");
    assert_eq!(app.next().await["method"], "tools/list");
}

#[tokio::test]
async fn an_app_that_never_answers_the_hello_is_a_timeout() {
    let (mut client, mut accepted, _task) = start_within(Duration::from_millis(50), Arc::default());
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    assert_eq!(app.next().await["method"], HELLO_METHOD);
    let failed = client.next().await;
    let message = failed["error"]["message"].as_str().unwrap();
    assert!(message.contains("did not answer in time"), "{message}");
    assert!(!message.contains("older"), "{message}");
}

#[tokio::test]
async fn an_app_that_wont_start_or_predates_the_pipe_fails_the_request() {
    let down = Arc::new(Mutex::new(Some("could not start".to_string())));
    let (mut client, mut accepted, _task) = start(down.clone());
    client.send(initialize()).await;
    let failed = client.next().await;
    assert_eq!(failed["id"], 1);
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("could not start")
    );

    // The app is up now, but an old one: it answers the hello as an
    // unknown method.
    *down.lock() = None;
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    let hello = app.next().await;
    assert_eq!(hello["method"], HELLO_METHOD);
    app.send(json!({ "id": 0, "error": { "code": "invalid", "message": "unknown method pipe" } }))
        .await;
    let failed = client.next().await;
    assert!(
        failed["error"]["message"]
            .as_str()
            .unwrap()
            .contains("older than this MCP server")
    );

    // A non-legacy refusal surfaces the app's actual reason instead of TOO_OLD.
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    assert_eq!(app.next().await["method"], HELLO_METHOD);
    app.send(
        json!({ "id": 0, "error": { "code": "invalid", "message": "bad hello: no connection" } }),
    )
    .await;
    let refused = client.next().await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("bad hello: no connection")
    );
}

#[tokio::test]
async fn the_pipe_ends_when_the_client_closes_stdin() {
    let (client, mut accepted, task) = start(Arc::default());
    let Client {
        mut to_pipe,
        mut from_pipe,
    } = client;
    to_pipe
        .write_all(format!("{}\n", initialize()).as_bytes())
        .await
        .unwrap();
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    app.next().await;
    // The client closes stdin with its request out: the answer still
    // comes, then the pipe ends.
    to_pipe.shutdown().await.unwrap();
    drop(to_pipe);
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    let line = from_pipe.next_line().await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], 1);
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("the pipe ends")
        .unwrap()
        .unwrap();
    // And the app sees its connection close.
    assert!(app.lines.next_line().await.unwrap().is_none());
}

#[test]
fn the_app_tells_a_hello_from_a_v1_request_and_an_unknown_version() {
    let line = String::from_utf8(hello().line()).unwrap();
    assert_eq!(first_line(&line), FirstLine::Pipe(hello()));
    assert_eq!(
        first_line(r#"{"id":1,"method":"createDisplay","params":{}}"#),
        FirstLine::V1
    );
    assert_eq!(first_line("not json"), FirstLine::V1);
    let mut future = hello();
    future.version = 3;
    let FirstLine::Refused(reply) = first_line(&String::from_utf8(future.line()).unwrap()) else {
        panic!("version 3 served");
    };
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["error"]["code"], "unsupported");
    assert_eq!(reply["error"]["version"], PIPE_PROTOCOL_VERSION);

    // A version 2 hello must name its connection.
    let mut nameless = hello();
    nameless.client.connection = None;
    let FirstLine::Refused(reply) = first_line(&String::from_utf8(nameless.line()).unwrap()) else {
        panic!("a hello without a connection served");
    };
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["error"]["code"], "invalid");
}

#[tokio::test]
async fn stopping_the_pipe_aborts_its_forwarder_task() {
    let (client_end, pipe_end) = duplex(1 << 16);
    let (pipe_in, pipe_out) = tokio::io::split(pipe_end);
    let (accepted_tx, mut accepted_rx) = unbounded_channel();
    let (drop_tx, drop_rx) = oneshot::channel();
    let drop_tx = Arc::new(Mutex::new(Some(drop_tx)));
    let connect = move || {
        let accepted_tx = accepted_tx.clone();
        let drop_tx = drop_tx.clone();
        async move {
            let (pipe_side, app_side) = duplex(1 << 16);
            accepted_tx.send(app_side).unwrap();
            let (r, w) = tokio::io::split(pipe_side);
            let reader = DropSignalReader {
                inner: r,
                on_drop: drop_tx.lock().take(),
            };
            Ok((Box::new(reader) as Reader, Box::new(w) as Writer))
        }
    };
    let task = tokio::spawn(async move { run(pipe_in, pipe_out, hello(), connect).await });
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_lines = BufReader::new(client_r).lines();
    client_w
        .write_all(format!("{}\n", initialize()).as_bytes())
        .await
        .unwrap();
    let mut app = FakeApp::accept(&mut accepted_rx).await;
    app.hello().await;
    app.next().await;
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    let _ = client_lines.next_line().await.unwrap().unwrap();
    // Even while `app` stays open, closing stdin ends the pipe and drops the
    // forwarder's reader immediately rather than waiting on EOF.
    client_w.shutdown().await.unwrap();
    drop(client_w);
    tokio::time::timeout(Duration::from_millis(500), task)
        .await
        .expect("pipe exits promptly without 1s writer timeout")
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_millis(500), drop_rx)
        .await
        .expect("forwarder task aborted and dropped its reader")
        .unwrap();
    drop(app);
}

#[tokio::test]
async fn write_error_with_delayed_eof_and_immediate_stdin_close_still_fails_request() {
    struct FailAfterHello<W> {
        inner: W,
        seen_hello: bool,
        on_fail: Option<oneshot::Sender<()>>,
    }
    impl<W: AsyncWrite + Unpin> AsyncWrite for FailAfterHello<W> {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if !self.seen_hello {
                self.seen_hello = true;
                return std::pin::Pin::new(&mut self.inner).poll_write(cx, buf);
            }
            if let Some(tx) = self.on_fail.take() {
                tx.send(()).ok();
            }
            std::task::Poll::Ready(Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe)))
        }
        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_flush(cx)
        }
        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
        }
    }

    let (client_end, pipe_end) = duplex(1 << 16);
    let (pipe_in, pipe_out) = tokio::io::split(pipe_end);
    let (accepted_tx, mut accepted_rx) = unbounded_channel();
    let (failed_tx, failed_rx) = oneshot::channel();
    let failed_tx = Arc::new(Mutex::new(Some(failed_tx)));
    let connect = move || {
        let accepted_tx = accepted_tx.clone();
        let failed_tx = failed_tx.clone();
        async move {
            let (pipe_side, app_side) = duplex(1 << 16);
            accepted_tx.send(app_side).unwrap();
            let (r, w) = tokio::io::split(pipe_side);
            let writer = FailAfterHello {
                inner: w,
                seen_hello: false,
                on_fail: failed_tx.lock().take(),
            };
            Ok((Box::new(r) as Reader, Box::new(writer) as Writer))
        }
    };
    let task = tokio::spawn(async move { run(pipe_in, pipe_out, hello(), connect).await });
    let (client_r, mut client_w) = tokio::io::split(client_end);
    let mut client_lines = BufReader::new(client_r).lines();

    // Send a single tool call and close stdin immediately after it, before the
    // app end finishes closing its write half.
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":\"list_windows\"}}\n",
        )
        .await
        .unwrap();
    client_w.shutdown().await.unwrap();
    drop(client_w);

    let mut app = FakeApp::accept(&mut accepted_rx).await;
    app.hello().await;
    tokio::time::timeout(Duration::from_secs(2), failed_rx)
        .await
        .expect("write failed")
        .unwrap();
    // Simulate delayed EOF from the app side after `write_all` already failed
    // and stdin already closed (`app` is now `None` inside `pipe::run`).
    tokio::time::sleep(Duration::from_millis(120)).await;
    drop(app);

    let line = tokio::time::timeout(Duration::from_secs(2), client_lines.next_line())
        .await
        .expect("client gets failure reply")
        .unwrap()
        .expect("reply line present");
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 9);
    assert_eq!(reply["result"]["isError"], true);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("pipe finishes cleanly")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn truncated_eof_fragment_is_discarded_while_complete_final_object_forwards() {
    let (mut client, mut accepted, _task) = start(Arc::default());
    client
        .send(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    assert_eq!(app.next().await["id"], 1);
    app.out
        .write_all(br#"{"jsonrpc":"2.0","id":1,"result":{"data":"abc"#)
        .await
        .unwrap();
    drop(app);
    // Only the clean JSON-RPC error arrives; the broken fragment is dropped.
    let err = client.next().await;
    assert_eq!(err["id"], 1);
    assert_eq!(err["error"]["code"], -32000);

    // A complete JSON object without a trailing newline at EOF still forwards.
    client
        .send(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    assert_eq!(app.next().await["id"], 2);
    app.out
        .write_all(br#"{"jsonrpc":"2.0","id":2,"result":{"ok":true}}"#)
        .await
        .unwrap();
    drop(app);
    let ok = client.next().await;
    assert_eq!(ok["id"], 2);
    assert_eq!(ok["result"]["ok"], true);
}

#[tokio::test]
async fn client_request_using_replay_id_succeeds_on_ordinary_and_resumed_connections() {
    let (mut client, mut accepted, _task) = start(Arc::default());
    client.send(initialize()).await;
    let mut app = FakeApp::accept(&mut accepted).await;
    app.hello().await;
    assert_eq!(app.next().await["method"], "initialize");
    app.send(json!({ "jsonrpc": "2.0", "id": 1, "result": {} }))
        .await;
    assert_eq!(client.next().await["id"], 1);

    // Ordinary connection (no replay pending): client id equal to REPLAY_ID forwards.
    client
        .send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "method": "ping" }))
        .await;
    assert_eq!(app.next().await["id"], REPLAY_ID);
    app.send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": { "seq": 1 } }))
        .await;
    let reply = client.next().await;
    assert_eq!(reply["id"], REPLAY_ID);
    assert_eq!(reply["result"]["seq"], 1);

    // Resumed connection: pipe waits for its replay reply before forwarding
    // the colliding client request, then forwards the client's own reply.
    drop(app);
    tokio::time::sleep(Duration::from_millis(50)).await;
    client
        .send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "method": "ping" }))
        .await;
    let mut resumed = FakeApp::accept(&mut accepted).await;
    assert!(resumed.hello().await.resumed);
    assert_eq!(resumed.next().await["method"], "initialize");
    resumed
        .send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": { "replay": true } }))
        .await;
    let forwarded = resumed.next().await;
    assert_eq!(forwarded["method"], "ping");
    assert_eq!(forwarded["id"], REPLAY_ID);
    resumed
        .send(json!({ "jsonrpc": "2.0", "id": REPLAY_ID, "result": { "seq": 2 } }))
        .await;
    let reply2 = client.next().await;
    assert_eq!(reply2["id"], REPLAY_ID);
    assert_eq!(reply2["result"]["seq"], 2);
}
