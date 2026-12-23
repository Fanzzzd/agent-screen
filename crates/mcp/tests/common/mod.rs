//! What the pipe tests share: a home directory with a socket that plays the
//! app, and the app's v1 handler, in process.
#![allow(
    dead_code,
    reason = "shared integration-test fixture helpers are only partially used by each test binary"
)]

use agent_screen_mcp::AppLink;
use agent_screen_mcp::endpoint::{Reader, Writer};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub(crate) struct Fixture {
    pub home: PathBuf,
    #[cfg(windows)]
    test_user: String,
}

impl std::ops::Deref for Fixture {
    type Target = PathBuf;

    fn deref(&self) -> &Self::Target {
        &self.home
    }
}

pub(crate) struct TestListener {
    #[cfg(unix)]
    inner: tokio::net::UnixListener,
    #[cfg(windows)]
    pipe_name: String,
    #[cfg(windows)]
    server: tokio::net::windows::named_pipe::NamedPipeServer,
}

impl TestListener {
    pub(crate) async fn accept(&mut self) -> std::io::Result<(Reader, Writer)> {
        #[cfg(unix)]
        {
            let (stream, _) = self.inner.accept().await?;
            let (reader, writer) = stream.into_split();
            Ok((Box::new(reader), Box::new(writer)))
        }
        #[cfg(windows)]
        {
            self.server.connect().await?;
            let next =
                tokio::net::windows::named_pipe::ServerOptions::new().create(&self.pipe_name)?;
            let connected = std::mem::replace(&mut self.server, next);
            let (reader, writer) = tokio::io::split(connected);
            Ok((Box::new(reader), Box::new(writer)))
        }
    }
}

impl Fixture {
    pub(crate) fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(unix)]
        let root = PathBuf::from("/tmp");
        #[cfg(windows)]
        let root = std::env::temp_dir();
        let path = root.join(format!("as-{name}-{}-{seq}", std::process::id()));
        fs_err::remove_dir_all(&path).ok();
        fs_err::create_dir_all(&path).expect("create the fixture home directory");
        Self {
            home: path,
            #[cfg(windows)]
            test_user: format!("as{}-{seq}", std::process::id()),
        }
    }

    pub(crate) fn listener(&self, instance: &str) -> TestListener {
        #[cfg(unix)]
        {
            TestListener {
                inner: tokio::net::UnixListener::bind(self.socket(instance))
                    .expect("bind the fake app socket"),
            }
        }
        #[cfg(windows)]
        {
            let pipe_name = format!(
                r"\\.\pipe\agent-screen-control-{}-{instance}",
                self.test_user
            );
            let server = tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe_name)
                .expect("create the fake app named pipe");
            TestListener { pipe_name, server }
        }
    }

    /// Where a pipe started by `command` looks for the app's socket.
    #[cfg(unix)]
    pub(crate) fn socket(&self, instance: &str) -> PathBuf {
        #[cfg(target_os = "macos")]
        let base = self.home.join("Library/Application Support/Agent Screen");
        #[cfg(not(target_os = "macos"))]
        let base = self.home.join("agent-screen");
        fs_err::create_dir_all(&base).expect("create the app socket directory");
        base.join(format!("control-{instance}.sock"))
    }

    pub(crate) fn command(&self, program: &str, instance: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("HOME", &self.home)
            .env("XDG_RUNTIME_DIR", &self.home)
            .env("AGENTSCREEN_INSTANCE", instance)
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CLAUDE_PROJECT_DIR");
        #[cfg(windows)]
        command
            .env("USERPROFILE", &self.home)
            .env("LOCALAPPDATA", self.home.join("AppData/Local"))
            .env("USERNAME", &self.test_user);
        command
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs_err::remove_dir_all(&self.home).ok();
    }
}

/// The app's v1 handler, in process: answers createDisplay and keeps every
/// request it gets.
pub(crate) fn fake_app(requests: Arc<Mutex<Vec<Value>>>) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let requests = requests.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value =
                    serde_json::from_str(&line).expect("the pipe writes JSON lines");
                let result = match request["method"].as_str().expect("a request has a method") {
                    "createDisplay" => {
                        json!({ "displayId": 7, "width": 1280, "height": 800, "scale": 1 })
                    }
                    "windowState" => json!({
                        "window":"Test", "tree":"[1] button Open", "elements":1,
                        "data":"AAAA", "mimeType":"image/png"
                    }),
                    _ => json!({}),
                };
                requests.lock().push(request.clone());
                let reply = json!({ "id": request["id"], "result": result });
                app_writes
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write the reply");
            }
        });
        (
            Box::new(host_reads) as Reader,
            Box::new(host_writes) as Writer,
        )
    }))
}
