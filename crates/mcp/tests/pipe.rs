//! The pipe binary against a socket that plays the app: the hello carries
//! the client's environment, an MCP host serves it as the app does, and the
//! pipe ends with its parent. No app, display or input.

use agent_screen_mcp::host::{self, Client};
use agent_screen_mcp::pipe::{self, FirstLine};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

mod common;
use common::{Fixture, fake_app};

#[tokio::test]
async fn the_app_identifies_the_session_from_the_pipes_environment() {
    let fixture = Fixture::new("pipe-session");
    let project = fixture.home.join("where-the-client-works");
    fs_err::create_dir(&project).unwrap();
    let mut listener = fixture.listener("pipe-session");
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let app_requests = requests.clone();
    let test_pid = std::process::id();
    let app = tokio::spawn(async move {
        let (reader, mut writer) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(reader);
        let mut first = String::new();
        reader.read_line(&mut first).await.unwrap();
        let FirstLine::Pipe(hello) = pipe::first_line(&first) else {
            panic!("not a hello: {first}");
        };
        writer.write_all(&pipe::accept_line()).await.unwrap();
        let seen = hello.clone();
        host::serve(
            reader,
            writer,
            Client::piped(hello),
            fake_app(app_requests),
            Arc::default(),
        )
        .await
        .expect("the host served until the client closed");
        seen
    });

    let program = env!("CARGO_BIN_EXE_agent-screen-mcp");
    let mut command = fixture.command(program, "pipe-session");
    command
        .current_dir(&project)
        .env("CLAUDE_CODE_SESSION_ID", "from-the-client")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let (pid, listed, created) = tokio::task::spawn_blocking(move || {
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let mut input = child.stdin.take().unwrap();
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        let call = |input: &mut std::process::ChildStdin, request: Value| -> Value {
            writeln!(input, "{request}").unwrap();
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            serde_json::from_str(&line).unwrap()
        };
        let mut call = call;
        let init = call(&mut input, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"claude-code","version":"2"}}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "agent-screen");
        writeln!(input, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .unwrap();
        let listed = call(&mut input, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
        let created = call(&mut input, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"create_display","arguments":{}}}));
        drop(input);
        assert!(child.wait().unwrap().success());
        (pid, listed, created)
    })
    .await
    .unwrap();

    let hello = app.await.unwrap();
    assert_eq!(hello.version, pipe::PIPE_PROTOCOL_VERSION);
    assert_eq!(hello.client.pid, pid);
    assert_eq!(hello.parent_pid, test_pid);
    assert_eq!(
        hello.client.env["CLAUDE_CODE_SESSION_ID"],
        "from-the-client"
    );
    assert!(hello.client.cwd.ends_with("where-the-client-works"));
    assert!(hello.build.is_some());

    // The tool list and the tools come from the host, through the pipe.
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"create_display"), "{names:?}");
    assert_eq!(created["result"]["structuredContent"]["display_id"], 7);

    // The session is the client's, not the process the host runs in.
    let requests = requests.lock();
    let create = requests
        .iter()
        .find(|r| r["method"] == "createDisplay")
        .expect("createDisplay reached the app");
    assert_eq!(
        create["params"]["sessionKey"],
        "claude-code:from-the-client"
    );
    assert_eq!(create["params"]["client"], "Claude Code");
    assert_eq!(create["params"]["title"], "where-the-client-works");
    assert!(requests.iter().any(|r| r["method"] == "agentReady"));
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
#[test]
fn killing_the_parent_ends_the_pipe_while_stdin_stays_open() {
    let fixture = Fixture::new("pipe-parent");
    // The shell starts the pipe on its own stdin, which this test holds
    // open, prints its pid and waits: the pipe's parent is the shell.
    let mut shell = fixture
        .command("/bin/sh", "pipe-parent")
        .args([
            "-c",
            r#"exec 3<&0; "$0" <&3 & echo $!; wait"#,
            env!("CARGO_BIN_EXE_agent-screen-mcp"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start agent-screen-mcp");
    let mut stdin = shell.stdin.take().unwrap();
    let mut first = String::new();
    std::io::BufReader::new(shell.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let pipe: i32 = first.trim().parse().unwrap();

    // The pipe starts watching its parent on the first line of its main.
    // Killed before that, the shell leaves a pipe launchd adopted before it
    // saw a parent, which then waits on stdin alone. A fixed 500 ms wait
    // lost that race right after a rebuild. A pipe that has connected to
    // the app is past that line.
    let listener = std::os::unix::net::UnixListener::bind(fixture.socket("pipe-parent"))
        .expect("bind the fake app socket");
    let (accepted, connection) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // The test stopped waiting: nobody needs the connection.
        accepted
            .send(listener.accept().map(|(stream, _)| stream))
            .ok();
    });
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
    let _app = connection
        .recv_timeout(Duration::from_secs(30))
        .expect("the pipe never connected to the app")
        .unwrap();
    assert!(alive(pipe), "the pipe ended while its parent ran");

    shell.kill().unwrap();
    shell.wait().unwrap();
    let start = Instant::now();
    while alive(pipe) && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let ended = !alive(pipe);
    if !ended {
        // SAFETY: the pipe this test started.
        unsafe { libc::kill(pipe, libc::SIGKILL) };
    }
    assert!(ended, "the pipe outlived its parent by 5 s");
    writeln!(
        std::io::stderr(),
        "the pipe ended {:?} after its parent",
        start.elapsed()
    )
    .ok();
}

#[cfg(windows)]
#[tokio::test]
async fn killing_the_parent_ends_the_pipe_while_stdin_stays_open() {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    let fixture = Fixture::new("pipe-parent");
    let mut listener = fixture.listener("pipe-parent");
    let script = "$psi = [System.Diagnostics.ProcessStartInfo]::new($env:MCP_BIN); \
        $psi.UseShellExecute = $false; \
        $p = [System.Diagnostics.Process]::Start($psi); \
        [Console]::Out.WriteLine($p.Id); \
        [Console]::Out.Flush(); \
        $p.WaitForExit()";
    let mut shell = fixture
        .command("powershell.exe", "pipe-parent")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("MCP_BIN", env!("CARGO_BIN_EXE_agent-screen-mcp"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start parent powershell for agent-screen-mcp");
    let mut stdin = shell.stdin.take().unwrap();
    let stdout = shell.stdout.take().unwrap();
    let pipe_pid = tokio::task::spawn_blocking(move || {
        let mut first = String::new();
        std::io::BufReader::new(stdout)
            .read_line(&mut first)
            .unwrap();
        first.trim().parse::<u32>().unwrap()
    })
    .await
    .unwrap();

    let accept = tokio::spawn(async move { listener.accept().await });
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}})).unwrap();
    let _app = tokio::time::timeout(Duration::from_secs(30), accept)
        .await
        .expect("the pipe never connected to the app")
        .unwrap()
        .unwrap();

    // SAFETY: `OpenProcess` returns null or an owned process handle closed below.
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pipe_pid) };
    assert!(!handle.is_null(), "open pipe process {pipe_pid}");
    // SAFETY: `handle` is valid and opened with `PROCESS_SYNCHRONIZE`.
    let initial = unsafe { WaitForSingleObject(handle, 0) };
    assert_eq!(initial, WAIT_TIMEOUT, "the pipe ended while its parent ran");

    shell.kill().unwrap();
    shell.wait().unwrap();
    let start = Instant::now();
    // SAFETY: `handle` is valid and owned by this test until `CloseHandle`.
    let state = unsafe { WaitForSingleObject(handle, 5_000) };
    if state != WAIT_OBJECT_0 {
        // SAFETY: terminate the leaked test child before failing the assertion.
        unsafe {
            TerminateProcess(handle, 1);
        }
    }
    // SAFETY: `handle` was opened by `OpenProcess` above and is closed once.
    unsafe {
        CloseHandle(handle);
    }
    assert_eq!(state, WAIT_OBJECT_0, "the pipe outlived its parent by 5 s");
    drop(stdin);
    writeln!(
        std::io::stderr(),
        "the pipe ended {:?} after its parent",
        start.elapsed()
    )
    .ok();
}

/// Drops writes after delivering two newline-terminated lines (hello +
/// synthetic `initialize`), simulating `BrokenPipe` mid-replay on
/// `notifications/initialized`.
struct CutAfterTwoLines {
    inner: tokio::io::DuplexStream,
    lines_written: usize,
}

impl tokio::io::AsyncWrite for CutAfterTwoLines {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if self.lines_written == 2 {
            return std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()));
        }
        let chunk_len = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        let polled = std::pin::Pin::new(&mut self.inner).poll_write(cx, &buf[..chunk_len]);
        if matches!(polled, std::task::Poll::Ready(Ok(n)) if n == chunk_len && buf[chunk_len - 1] == b'\n')
        {
            self.lines_written += 1;
        }
        polled
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

async fn read_json_line(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
    let mut line = String::new();
    assert!(
        reader.read_line(&mut line).await.expect("read NDJSON line") > 0,
        "expected an NDJSON line before EOF"
    );
    serde_json::from_str(&line).expect("parse NDJSON line as JSON")
}

#[tokio::test]
async fn partial_replay_write_never_leaks_synthetic_initialize_reply() {
    use agent_screen_mcp::endpoint::{Reader, Writer};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{duplex, split};

    let (client, pipe_end) = duplex(8192);
    let (pipe_in, pipe_out) = split(pipe_end);
    let mut client = BufReader::new(client);
    let (app_tx, mut app_rx) = tokio::sync::mpsc::unbounded_channel();
    let attempt = AtomicUsize::new(0);
    let task = tokio::spawn(pipe::run(
        pipe_in,
        pipe_out,
        pipe::Hello::current("test"),
        move || {
            let (from_app, app_write) = duplex(8192);
            let (app_read, to_app) = duplex(8192);
            app_tx.send((BufReader::new(app_read), app_write)).unwrap();
            let writer: Writer = if attempt.fetch_add(1, Ordering::Relaxed) == 1 {
                Box::new(CutAfterTwoLines {
                    inner: to_app,
                    lines_written: 0,
                })
            } else {
                Box::new(to_app)
            };
            async move { Ok((Box::new(from_app) as Reader, writer)) }
        },
    ));

    // Initial connection completes initialize + notifications/initialized, then drops.
    client
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialize\",\"id\":1,\"params\":{}}\n")
        .await
        .unwrap();
    let (mut app_in, mut app_out) = app_rx.recv().await.unwrap();
    let _ = read_json_line(&mut app_in).await;
    app_out.write_all(&pipe::accept_line()).await.unwrap();
    let _ = read_json_line(&mut app_in).await;
    app_out
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n")
        .await
        .unwrap();
    assert_eq!(read_json_line(&mut client).await["id"], 1);
    client
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\
              {\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":2}\n",
        )
        .await
        .unwrap();
    let _ = read_json_line(&mut app_in).await;
    let _ = read_json_line(&mut app_in).await;
    drop(app_out);
    drop(app_in);
    let dropped_err = read_json_line(&mut client).await;
    assert_eq!(dropped_err["id"], 2);
    assert_eq!(dropped_err["error"]["code"], -32000);

    // Resumed connection delivers synthetic initialize, then hits BrokenPipe
    // while writing notifications/initialized.
    client
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":\"agent-screen-pipe:replay\"}\n",
        )
        .await
        .unwrap();
    let (mut app_in, mut app_out) = app_rx.recv().await.unwrap();
    let mut hello_line = String::new();
    assert!(app_in.read_line(&mut hello_line).await.unwrap() > 0);
    let FirstLine::Pipe(hello) = pipe::first_line(&hello_line) else {
        panic!("expected resumed pipe hello, got {hello_line}");
    };
    assert!(hello.resumed);
    app_out.write_all(&pipe::accept_line()).await.unwrap();
    let replayed = read_json_line(&mut app_in).await;
    assert_eq!(replayed["method"], "initialize");
    assert_eq!(replayed["id"], "agent-screen-pipe:replay");

    // Client receives the clean -32000 error for its ping.
    let client_err = read_json_line(&mut client).await;
    assert_eq!(client_err["id"], "agent-screen-pipe:replay");
    assert_eq!(client_err["error"]["code"], -32000);

    // App still replies to the delivered synthetic initialize, followed by a
    // marker notification; the pipe must swallow the synthetic reply so the
    // very next line reaching the client is the marker.
    app_out
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":\"agent-screen-pipe:replay\",\"result\":{\"synthetic\":true}}\n\
              {\"jsonrpc\":\"2.0\",\"method\":\"notifications/marker\"}\n",
        )
        .await
        .unwrap();
    let next = read_json_line(&mut client).await;
    assert_eq!(next["method"], "notifications/marker");

    drop(app_out);
    drop(app_in);
    client.shutdown().await.unwrap();
    let mut trailing = String::new();
    assert_eq!(client.read_line(&mut trailing).await.unwrap(), 0);
    task.await.unwrap().unwrap();
}
