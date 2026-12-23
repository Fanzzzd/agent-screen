//! Per-display private D-Bus session bus, private AT-SPI2 bus, and companion services.
//!
//! Each Agent Display gets:
//! 1. Private session `dbus-daemon` (`dbus.sock`)
//! 2. Private AT-SPI2 `dbus-daemon` (`atspi.sock`) + `at-spi2-registryd`
//! 3. In-process `zbus` companion services on the private session bus:
//!    - `org.a11y.Bus` (`/org/a11y/bus`: `GetAddress` + `org.a11y.Status.IsEnabled=true`)
//!    - `org.freedesktop.Notifications` (silent no-op so apps never stall waiting on notifications)

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use zbus::interface;

const A11Y_CONFIG_PATHS: &[&str] = &[
    "/usr/share/defaults/at-spi2/accessibility.conf",
    "/etc/xdg/at-spi2/accessibility.conf",
];

const REGISTRYD_PATHS: &[&str] = &[
    "/usr/libexec/at-spi2-registryd",
    "/usr/lib/at-spi2-core/at-spi2-registryd",
    "/usr/lib/at-spi2/at-spi2-registryd",
];

/// Owns the private D-Bus daemons, AT-SPI registry daemon, and companion zbus tasks
/// for a single Agent Display.
pub(crate) struct PrivateBus {
    pub session_address: String,
    pub atspi_address: String,
    dir: PathBuf,
    session_daemon: Option<Child>,
    atspi_daemon: Option<Child>,
    registryd: Option<Child>,
    companion_task: Option<JoinHandle<()>>,
    /// When `true`, dropping this handle leaves surviving daemons alive (used only on detach).
    keep_alive: bool,
}

impl PrivateBus {
    /// Start a fresh private session D-Bus + AT-SPI2 bus inside `dir`.
    pub(crate) async fn start(dir: &Path) -> Result<Self> {
        let session_sock = dir.join("dbus.sock");
        let atspi_sock = dir.join("atspi.sock");
        fs_err::remove_file(&session_sock).ok();
        fs_err::remove_file(&atspi_sock).ok();

        let session_address = format!("unix:path={}", session_sock.display());
        let atspi_address = format!("unix:path={}", atspi_sock.display());

        // Construct `bus` incrementally so `Drop` reaps any already-spawned
        // child if a subsequent startup step fails or is cancelled.
        let mut bus = Self {
            session_address: session_address.clone(),
            atspi_address: atspi_address.clone(),
            dir: dir.to_path_buf(),
            session_daemon: None,
            atspi_daemon: None,
            registryd: None,
            companion_task: None,
            keep_alive: false,
        };

        let session_daemon = spawn_session_daemon(&session_address, dir)?;
        super::compositor::save_tracked_pid(&dir.join("session-dbus.pid"), session_daemon.id());
        bus.session_daemon = Some(session_daemon);

        let atspi_daemon = spawn_atspi_daemon(&atspi_address, dir)?;
        super::compositor::save_tracked_pid(&dir.join("atspi-dbus.pid"), atspi_daemon.id());
        bus.atspi_daemon = Some(atspi_daemon);

        wait_for_socket(&session_sock, Duration::from_secs(4)).await?;
        wait_for_socket(&atspi_sock, Duration::from_secs(4)).await?;

        // Register org.a11y.Bus on the private session bus BEFORE launching
        // at-spi2-registryd so registryd discovers our private atspi.sock
        // instead of activating a system bus launcher.
        let (companion_task, ready_rx) =
            spawn_companion_services(session_address.clone(), atspi_address.clone());
        bus.companion_task = Some(companion_task);
        match tokio::time::timeout(Duration::from_secs(4), ready_rx).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                tracing::warn!("private D-Bus companion service failed to register: {error}");
            }
            Ok(Err(_)) | Err(_) => {
                tracing::warn!("timed out waiting for org.a11y.Bus companion registration");
            }
        }

        let registryd = spawn_registryd(&session_address, &atspi_address, dir);
        if let Some(ref child) = registryd {
            super::compositor::save_tracked_pid(&dir.join("registryd.pid"), child.id());
        }
        bus.registryd = registryd;
        if bus.registryd.is_some() {
            wait_for_registry(&atspi_address, Duration::from_secs(3)).await;
        }

        Ok(bus)
    }

    /// Re-attach to an already-running private bus after a daemon restart.
    pub(crate) fn attach(dir: &Path) -> Result<Self> {
        let session_sock = dir.join("dbus.sock");
        let atspi_sock = dir.join("atspi.sock");
        if !session_sock.exists() || !atspi_sock.exists() {
            anyhow::bail!("private D-Bus sockets missing in {}", dir.display());
        }
        let session_address = format!("unix:path={}", session_sock.display());
        let atspi_address = format!("unix:path={}", atspi_sock.display());
        let (companion_task, _ready_rx) =
            spawn_companion_services(session_address.clone(), atspi_address.clone());
        Ok(Self {
            session_address,
            atspi_address,
            dir: dir.to_path_buf(),
            session_daemon: None,
            atspi_daemon: None,
            registryd: None,
            companion_task: Some(companion_task),
            keep_alive: false,
        })
    }

    pub(crate) fn shutdown(&mut self) {
        self.keep_alive = false;
        if let Some(task) = self.companion_task.take() {
            task.abort();
        }
        kill_child(&mut self.registryd);
        kill_child(&mut self.atspi_daemon);
        kill_child(&mut self.session_daemon);
        for pid_file in ["registryd.pid", "atspi-dbus.pid", "session-dbus.pid"] {
            kill_saved_pid(&self.dir.join(pid_file));
        }
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        if !self.keep_alive {
            self.shutdown();
        } else if let Some(task) = self.companion_task.take() {
            task.abort();
        }
    }
}

fn kill_child(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        child.kill().ok();
        child.wait().ok();
    }
}

fn kill_saved_pid(path: &Path) {
    if let Some((pid, start)) = super::compositor::load_tracked_pid(path) {
        super::compositor::terminate_verified_pid(pid, start);
    }
    fs_err::remove_file(path).ok();
}

async fn wait_for_registry(atspi_address: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let Ok(builder) = zbus::connection::Builder::address(atspi_address) else {
        return;
    };
    let Ok(conn) = builder.build().await else {
        return;
    };
    while Instant::now() < deadline {
        let builder: zbus::proxy::Builder<'_, zbus::Proxy<'_>> = zbus::proxy::Builder::new(&conn);
        if let Ok(builder) = builder
            .destination("org.freedesktop.DBus")
            .and_then(|b| b.path("/org/freedesktop/DBus"))
            .and_then(|b| b.interface("org.freedesktop.DBus"))
            && let Ok(proxy) = builder
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
            && proxy
                .call::<_, _, bool>("NameHasOwner", &("org.a11y.atspi.Registry",))
                .await
                .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tracing::warn!("at-spi2-registryd did not claim org.a11y.atspi.Registry within {timeout:?}");
}

fn spawn_session_daemon(address: &str, dir: &Path) -> Result<Child> {
    let mut cmd = Command::new("dbus-daemon");
    cmd.args([
        "--session",
        &format!("--address={address}"),
        "--nofork",
        "--nopidfile",
    ])
    .env("XDG_RUNTIME_DIR", dir)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
    detach_process_group(&mut cmd);
    cmd.spawn()
        .context("failed to spawn private session dbus-daemon (install dbus-daemon)")
}

fn spawn_atspi_daemon(address: &str, dir: &Path) -> Result<Child> {
    let mut cmd = Command::new("dbus-daemon");
    if let Some(cfg) = A11Y_CONFIG_PATHS.iter().find(|p| Path::new(p).exists()) {
        cmd.arg(format!("--config-file={cfg}"));
    } else {
        cmd.arg("--session");
    }
    cmd.args([&format!("--address={address}"), "--nofork", "--nopidfile"])
        .env("XDG_RUNTIME_DIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach_process_group(&mut cmd);
    cmd.spawn()
        .context("failed to spawn private AT-SPI2 dbus-daemon")
}

fn spawn_registryd(session_addr: &str, atspi_addr: &str, dir: &Path) -> Option<Child> {
    let bin = REGISTRYD_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|p| p.exists())?;
    let mut cmd = Command::new(bin);
    cmd.env("DBUS_SESSION_BUS_ADDRESS", session_addr)
        .env("AT_SPI_BUS_ADDRESS", atspi_addr)
        .env("XDG_RUNTIME_DIR", dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach_process_group(&mut cmd);
    match cmd.spawn() {
        Ok(child) => Some(child),
        Err(error) => {
            tracing::warn!("at-spi2-registryd failed to start: {error}");
            None
        }
    }
}

fn detach_process_group(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    cmd.process_group(0);
}

async fn wait_for_socket(path: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if path.exists() && std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!("timed out waiting for D-Bus socket {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

struct A11yBusService {
    atspi_address: String,
}

#[interface(name = "org.a11y.Bus")]
impl A11yBusService {
    fn get_address(&self) -> String {
        self.atspi_address.clone()
    }
}

struct A11yStatusService;

#[expect(
    clippy::unused_self,
    reason = "zbus #[interface] methods require &self receiver"
)]
#[interface(name = "org.a11y.Status")]
impl A11yStatusService {
    #[zbus(property)]
    fn is_enabled(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn set_is_enabled(&self, _val: bool) {}

    #[zbus(property)]
    fn screen_reader_enabled(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn set_screen_reader_enabled(&self, _val: bool) {}
}

struct NotificationsService {
    next_id: AtomicU32,
}

#[expect(
    clippy::unused_self,
    reason = "zbus #[interface] methods require &self receiver"
)]
#[interface(name = "org.freedesktop.Notifications")]
impl NotificationsService {
    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".to_string()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "agent-screen".to_string(),
            "Agent Screen".to_string(),
            agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
            "1.2".to_string(),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "org.freedesktop.Notifications.Notify D-Bus signature is fixed by spec"
    )]
    fn notify(
        &self,
        _app_name: String,
        replaces_id: u32,
        _app_icon: String,
        _summary: String,
        _body: String,
        _actions: Vec<String>,
        _hints: std::collections::HashMap<String, zbus::zvariant::OwnedValue>,
        _expire_timeout: i32,
    ) -> u32 {
        if replaces_id > 0 {
            replaces_id
        } else {
            self.next_id.fetch_add(1, Ordering::Relaxed)
        }
    }

    fn close_notification(&self, _id: u32) {}
}

fn spawn_companion_services(
    session_address: String,
    atspi_address: String,
) -> (JoinHandle<()>, tokio::sync::oneshot::Receiver<Result<()>>) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::spawn(async move {
        if let Err(error) = run_companion_services(&session_address, &atspi_address, tx).await {
            tracing::warn!("private D-Bus companion service exited: {error}");
        }
    });
    (handle, rx)
}

async fn run_companion_services(
    session_address: &str,
    atspi_address: &str,
    ready: tokio::sync::oneshot::Sender<Result<()>>,
) -> Result<()> {
    let setup = async {
        let conn = zbus::connection::Builder::address(session_address)?
            .serve_at(
                "/org/a11y/bus",
                A11yBusService {
                    atspi_address: atspi_address.to_string(),
                },
            )?
            .serve_at("/org/a11y/bus", A11yStatusService)?
            .serve_at(
                "/org/freedesktop/Notifications",
                NotificationsService {
                    next_id: AtomicU32::new(1),
                },
            )?
            .build()
            .await?;

        conn.request_name("org.a11y.Bus").await?;
        conn.request_name("org.freedesktop.Notifications")
            .await
            .ok();
        Ok::<_, anyhow::Error>(conn)
    }
    .await;

    match setup {
        Ok(_conn) => {
            ready.send(Ok(())).ok();
            std::future::pending::<()>().await;
            Ok(())
        }
        Err(error) => {
            let msg = error.to_string();
            ready.send(Err(anyhow::anyhow!("{msg}"))).ok();
            Err(error)
        }
    }
}
