//! Headless Sway compositor lifecycle, Sway IPC client, Xwayland AT-SPI bridge,
//! and surviving display recovery across daemon restarts.

use super::DisplayEnv;
use super::dbus::PrivateBus;
use super::sway_ipc::{
    MSG_GET_OUTPUTS, MSG_GET_TREE, MSG_RUN_COMMAND, SwayWindow, check_command_reply, exchange,
    parse_primary_output, parse_windows,
};
use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static SCOPE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Live handle to one isolated headless Sway compositor and its private buses.
pub(crate) struct HeadlessCompositor {
    pub output_name: String,
    pub width: u32,
    pub height: u32,
    pub env: DisplayEnv,
    bus: PrivateBus,
    sway_child: Option<Child>,
    sway_pid: Option<(u32, u64)>,
    scope_unit: Option<String>,
}

/// RAII cleanup guard ensuring any failure or cancellation during startup tears
/// down partially started Sway / systemd scope / private D-Bus / runtime dir.
struct StartGuard {
    dir: PathBuf,
    sway_sock: PathBuf,
    bus: Option<PrivateBus>,
    sway_child: Option<Child>,
    sway_pid: Option<(u32, u64)>,
    scope_unit: Option<String>,
}

impl Drop for StartGuard {
    fn drop(&mut self) {
        if self.bus.is_none()
            && self.sway_child.is_none()
            && self.sway_pid.is_none()
            && self.scope_unit.is_none()
        {
            return;
        }
        run_sway_command(&self.sway_sock, "exit").ok();
        if let Some(unit) = self.scope_unit.take() {
            stop_scope_unit(&unit, &self.dir);
        }
        if let Some(mut child) = self.sway_child.take() {
            child.kill().ok();
            child.wait().ok();
        }
        if let Some((pid, start)) = self.sway_pid.take() {
            terminate_verified_pid(pid, start);
        }
        if let Some(mut bus) = self.bus.take() {
            bus.shutdown();
        }
        fs_err::remove_dir_all(&self.dir).ok();
    }
}

impl HeadlessCompositor {
    /// Start a brand new headless Sway compositor + private D-Bus + AT-SPI2 stack.
    pub(crate) async fn start(
        base_runtime: &Path,
        display_id: u32,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let dir = base_runtime.join("displays").join(display_id.to_string());
        fs_err::create_dir_all(&dir)?;
        fs_err::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok();

        let sway_sock = dir.join("sway-ipc.sock");
        fs_err::remove_file(&sway_sock).ok();

        let mut guard = StartGuard {
            dir: dir.clone(),
            sway_sock: sway_sock.clone(),
            bus: None,
            sway_child: None,
            sway_pid: None,
            scope_unit: None,
        };

        let bus = PrivateBus::start(&dir).await?;
        let session_addr = bus.session_address.clone();
        let atspi_addr = bus.atspi_address.clone();
        guard.bus = Some(bus);

        let config_path = dir.join("sway.conf");
        write_sway_config(&config_path, width, height)?;

        let (sway_child, scope_unit) = spawn_sway(
            &dir,
            &config_path,
            &sway_sock,
            guard.bus.as_ref().expect("bus initialized"),
            display_id,
        )?;
        if let Some(ref unit) = scope_unit {
            fs_err::write(dir.join("scope.unit"), unit).ok();
        }
        guard.sway_child = sway_child;
        guard.scope_unit = scope_unit;

        wait_for_sway_ipc(&sway_sock, Duration::from_secs(6)).await?;
        let output = query_primary_output(&sway_sock)?;
        let sway_pid_raw = output
            .peer_pid
            .map(|(pid, _)| pid)
            .or_else(|| discover_sway_pid(&dir, guard.sway_child.as_ref()));
        if let Some(pid) = sway_pid_raw {
            let tracked = save_tracked_pid(&dir.join("sway.pid"), pid);
            guard.sway_pid = output.peer_pid.or(tracked);
        }

        let wayland_display = discover_wayland_socket(&dir, Duration::from_secs(3)).await?;
        let wayland_socket = dir.join(&wayland_display);

        let output_name = output.name;
        if output.width != width || output.height != height {
            let cmd = format!("output {output_name} mode {width}x{height}@60Hz");
            run_sway_command(&sway_sock, &cmd).ok();
        }

        let x11_display = discover_xwayland_display(sway_pid_raw, &dir);
        if let Some(ref xdisp) = x11_display {
            fs_err::write(dir.join("xwayland.display"), xdisp).ok();
            inject_x11_atspi_atom(xdisp, &atspi_addr);
        }

        let env = DisplayEnv {
            runtime_dir: dir,
            wayland_display,
            wayland_socket,
            sway_socket: sway_sock,
            dbus_address: session_addr,
            atspi_address: atspi_addr,
            x11_display,
        };

        Ok(Self {
            output_name,
            width,
            height,
            env,
            bus: guard.bus.take().expect("bus still owned by guard"),
            sway_child: guard.sway_child.take(),
            sway_pid: guard.sway_pid.take(),
            scope_unit: guard.scope_unit.take(),
        })
    }

    /// Re-attach to a surviving headless Sway compositor in `dir` after daemon restart.
    pub(crate) async fn attach_existing(dir: &Path) -> Result<Self> {
        let sway_sock = dir.join("sway-ipc.sock");
        if !sway_sock.exists() {
            anyhow::bail!("no sway-ipc.sock in {}", dir.display());
        }
        let output = query_primary_output(&sway_sock)?;
        let (output_name, width, height) = (output.name, output.width, output.height);
        let wayland_display = discover_wayland_socket(dir, Duration::from_secs(1)).await?;
        let wayland_socket = dir.join(&wayland_display);
        let bus = PrivateBus::attach(dir)?;
        // Bind recovery identity strictly to the kernel-verified live Sway peer on `sway-ipc.sock`,
        // never to an unverified `sway.pid` file on disk.
        let sway_pid = output.peer_pid;
        let scope_unit = fs_err::read_to_string(dir.join("scope.unit"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let x11_display = discover_xwayland_display(sway_pid.map(|(p, _)| p), dir);
        if let Some(ref xdisp) = x11_display {
            fs_err::write(dir.join("xwayland.display"), xdisp).ok();
            inject_x11_atspi_atom(xdisp, &bus.atspi_address);
        }

        let env = DisplayEnv {
            runtime_dir: dir.to_path_buf(),
            wayland_display,
            wayland_socket,
            sway_socket: sway_sock,
            dbus_address: bus.session_address.clone(),
            atspi_address: bus.atspi_address.clone(),
            x11_display,
        };

        Ok(Self {
            output_name,
            width,
            height,
            env,
            bus,
            sway_child: None,
            sway_pid,
            scope_unit,
        })
    }

    /// Verified `(pid, starttime_ticks)` of this headless Sway compositor process.
    pub(crate) fn sway_pid(&self) -> Option<(u32, u64)> {
        self.sway_pid
    }

    /// List every live window on this headless Sway output.
    pub(crate) fn windows(&self) -> Result<Vec<SwayWindow>> {
        let mut stream = UnixStream::connect(&self.env.sway_socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
        let tree = exchange(&mut stream, MSG_GET_TREE, &[])?;
        Ok(parse_windows(&tree))
    }

    /// Move and/or resize a window by Sway container id.
    pub(crate) fn place_window(
        &self,
        con_id: i64,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<i32>,
        height: Option<i32>,
    ) -> Result<()> {
        let mut parts = vec![format!("[con_id={con_id}] floating enable")];
        if let (Some(w), Some(h)) = (width, height) {
            parts.push(format!("[con_id={con_id}] resize set {w} px {h} px"));
        } else if let Some(w) = width {
            parts.push(format!("[con_id={con_id}] resize set width {w} px"));
        } else if let Some(h) = height {
            parts.push(format!("[con_id={con_id}] resize set height {h} px"));
        }
        if x.is_some() || y.is_some() {
            let (cur_x, cur_y) = if x.is_none() || y.is_none() {
                self.windows()?
                    .into_iter()
                    .find(|w| w.id == con_id)
                    .map(|w| (w.rect.0, w.rect.1))
                    .ok_or_else(|| anyhow::anyhow!("window {con_id} closed before move"))?
            } else {
                (0, 0)
            };
            let px = x.unwrap_or(cur_x);
            let py = y.unwrap_or(cur_y);
            parts.push(format!("[con_id={con_id}] move position {px} px {py} px"));
        }
        parts.push(format!("[con_id={con_id}] focus"));
        run_sway_command(&self.env.sway_socket, &parts.join("; "))
    }

    /// Close a window cleanly via Sway IPC.
    pub(crate) fn close_window(&self, con_id: i64) -> Result<()> {
        run_sway_command(&self.env.sway_socket, &format!("[con_id={con_id}] kill"))
    }

    /// Resize the headless output dynamically.
    #[expect(dead_code, reason = "used by future display resize commands")]
    pub(crate) fn resize_output(&mut self, width: u32, height: u32) -> Result<()> {
        let cmd = format!("output {} mode {width}x{height}@60Hz", self.output_name);
        run_sway_command(&self.env.sway_socket, &cmd)?;
        self.width = width;
        self.height = height;
        Ok(())
    }

    /// Shut down the headless compositor, its apps, and its private buses cleanly.
    pub(crate) fn shutdown(&mut self) {
        run_sway_command(&self.env.sway_socket, "exit").ok();
        if let Some(unit) = self.scope_unit.take() {
            stop_scope_unit(&unit, &self.env.runtime_dir);
        }
        if let Some(mut child) = self.sway_child.take() {
            child.kill().ok();
            child.wait().ok();
        }
        if let Some((pid, start)) = self.sway_pid.take() {
            terminate_verified_pid(pid, start);
        }
        self.bus.shutdown();
        fs_err::remove_dir_all(&self.env.runtime_dir).ok();
    }
}

impl Drop for HeadlessCompositor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Scan `$XDG_RUNTIME_DIR/agent-screen/displays/*` for live Sway displays that
/// survived a daemon restart.
pub(crate) fn discover_surviving_display_dirs(base_runtime: &Path) -> Vec<(u32, PathBuf)> {
    let root = base_runtime.join("displays");
    let Ok(entries) = fs_err::read_dir(&root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(id) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let sock = path.join("sway-ipc.sock");
        if sock.exists() && query_primary_output(&sock).is_ok() {
            found.push((id, path));
        }
    }
    found.sort_by_key(|(id, _)| *id);
    found
}

fn write_sway_config(path: &Path, width: u32, height: u32) -> Result<()> {
    let config = format!(
        "# Agent Screen private headless compositor\n\
         xwayland enable\n\
         default_border pixel 1\n\
         default_floating_border pixel 1\n\
         focus_follows_mouse yes\n\
         for_window [app_id=\".*\"] floating enable\n\
         for_window [class=\".*\"] floating enable\n\
         output HEADLESS-1 mode {width}x{height}@60Hz bg #1a1b26 solid_color\n"
    );
    fs_err::write(path, config)?;
    Ok(())
}

fn has_drm_render_node() -> bool {
    let Ok(entries) = fs_err::read_dir("/dev/dri") else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("renderD"))
    })
}

fn systemd_user_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-system-running"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| {
            let s = String::from_utf8_lossy(&o.stdout);
            matches!(s.trim(), "running" | "degraded" | "starting")
        })
}

fn scope_description(dir: &Path) -> String {
    format!("agent-screen-dir:{}", dir.display())
}

fn scope_unit_name(display_id: u32) -> String {
    let raw_inst = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".to_string());
    let mut slug: String = raw_inst
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    if slug.is_empty() {
        slug = "default".to_string();
    }
    let pid = std::process::id();
    let seq = SCOPE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut nonce = [0u8; 4];
    getrandom::fill(&mut nonce).ok();
    let nonce_hex = u32::from_le_bytes(nonce);
    format!("agent-screen-{slug}-d{display_id}-p{pid}-{seq}-{nonce_hex:08x}.scope")
}

fn spawn_sway(
    dir: &Path,
    config: &Path,
    sway_sock: &Path,
    bus: &PrivateBus,
    display_id: u32,
) -> Result<(Option<Child>, Option<String>)> {
    let use_systemd = systemd_user_available();
    let unit = scope_unit_name(display_id);
    let desc = scope_description(dir);

    let mut cmd = if use_systemd {
        let mut c = Command::new("systemd-run");
        c.args([
            "--user",
            "--scope",
            "--quiet",
            &format!("--unit={unit}"),
            &format!("--description={desc}"),
            "--",
            "sway",
            "-c",
        ]);
        c.arg(config);
        c
    } else {
        let mut c = Command::new("sway");
        c.arg("-c").arg(config);
        c
    };

    cmd.env("XDG_RUNTIME_DIR", dir)
        .env("SWAYSOCK", sway_sock)
        .env("WLR_BACKENDS", "headless")
        .env("WLR_LIBINPUT_NO_DEVICES", "1")
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.session_address)
        .env("AT_SPI_BUS_ADDRESS", &bus.atspi_address)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env_remove("I3SOCK")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    if !has_drm_render_node() {
        cmd.env("WLR_RENDERER", "pixman");
    }

    if !use_systemd {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let child = cmd
        .spawn()
        .context("failed to start headless sway (install sway and xwayland)")?;
    Ok((Some(child), use_systemd.then_some(unit)))
}

async fn wait_for_sway_ipc(sway_sock: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if sway_sock.exists() && query_primary_output(sway_sock).is_ok() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            anyhow::bail!(
                "headless sway did not become ready on {}",
                sway_sock.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn discover_wayland_socket(dir: &Path, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(entries) = fs_err::read_dir(dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.starts_with("wayland-")
                    && !Path::new(name)
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
                {
                    return Ok(name.to_string());
                }
            }
        }
        if Instant::now() >= deadline {
            anyhow::bail!("no wayland-* socket found in {}", dir.display());
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

struct PrimaryOutput {
    name: String,
    width: u32,
    height: u32,
    peer_pid: Option<(u32, u64)>,
}

/// Query kernel-verified `(pid, starttime_ticks)` of the live Sway process serving `stream`.
fn verify_sway_peer_identity(stream: &UnixStream) -> Option<(u32, u64)> {
    use std::os::fd::AsRawFd as _;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>()).ok()?;
    // SAFETY: `stream` is a live Unix socket and `cred`/`len` point to valid initialized storage.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 || cred.pid <= 0 {
        return None;
    }
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    if cred.uid != unsafe { libc::geteuid() } {
        return None;
    }
    let pid = u32::try_from(cred.pid).ok()?;
    let start_ticks = proc_start_ticks(pid)?;
    Some((pid, start_ticks))
}

fn query_primary_output(sway_sock: &Path) -> Result<PrimaryOutput> {
    let mut stream = UnixStream::connect(sway_sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    let outputs = exchange(&mut stream, MSG_GET_OUTPUTS, &[])?;
    let peer_pid = verify_sway_peer_identity(&stream);
    let (name, width, height) = parse_primary_output(&outputs)
        .ok_or_else(|| anyhow::anyhow!("sway reported no active outputs"))?;
    Ok(PrimaryOutput {
        name,
        width,
        height,
        peer_pid,
    })
}

fn run_sway_command(sway_sock: &Path, command: &str) -> Result<()> {
    let mut stream = UnixStream::connect(sway_sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(3))).ok();
    let reply = exchange(&mut stream, MSG_RUN_COMMAND, command.as_bytes())?;
    check_command_reply(&reply)
}

fn discover_sway_pid(dir: &Path, child: Option<&Child>) -> Option<u32> {
    if let Some(c) = child {
        let pid = c.id();
        if proc_comm(pid).as_deref() == Some("sway") {
            return Some(pid);
        }
    }
    let expected_cfg = dir.join("sway.conf");
    let expected_cfg_bytes = expected_cfg.as_os_str().as_encoded_bytes();
    let Ok(entries) = fs_err::read_dir("/proc") else {
        return child.map(Child::id);
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if proc_comm(pid).as_deref() != Some("sway") {
            continue;
        }
        if let Ok(cmdline) = fs_err::read(format!("/proc/{pid}/cmdline"))
            && cmdline
                .split(|&b| b == 0)
                .any(|arg| arg == expected_cfg_bytes)
        {
            return Some(pid);
        }
    }
    child.map(Child::id)
}

fn proc_comm(pid: u32) -> Option<String> {
    fs_err::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .map(|s| s.trim().to_string())
}

fn discover_xwayland_display(sway_pid: Option<u32>, dir: &Path) -> Option<String> {
    let sp = sway_pid?;
    let Ok(entries) = fs_err::read_dir("/proc") else {
        return None;
    };
    let expected_xdg = format!("XDG_RUNTIME_DIR={}", dir.to_string_lossy());
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if proc_comm(pid).as_deref() != Some("Xwayland") {
            continue;
        }
        if proc_ppid(pid) != Some(sp) {
            continue;
        }
        let matches_env = fs_err::read(format!("/proc/{pid}/environ")).is_ok_and(|raw| {
            raw.split(|&b| b == 0)
                .any(|kv| kv == expected_xdg.as_bytes())
        });
        if !matches_env {
            continue;
        }
        if let Ok(raw) = fs_err::read(format!("/proc/{pid}/cmdline")) {
            for arg in raw.split(|&b| b == 0) {
                let s = String::from_utf8_lossy(arg);
                if s.starts_with(':') && s[1..].chars().all(|c| c.is_ascii_digit()) {
                    return Some(s.into_owned());
                }
            }
        }
    }
    None
}

fn proc_ppid(pid: u32) -> Option<u32> {
    let stat = fs_err::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(") ")?.1;
    after.split_whitespace().nth(1)?.parse::<u32>().ok()
}

fn inject_x11_atspi_atom(x11_display: &str, atspi_address: &str) {
    let status = Command::new("xprop")
        .args([
            "-display",
            x11_display,
            "-root",
            "-f",
            "AT_SPI_BUS",
            "8s",
            "-set",
            "AT_SPI_BUS",
            atspi_address,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Err(error) = status {
        tracing::debug!("xprop unavailable for Xwayland AT_SPI_BUS atom: {error}");
    }
}

/// Stop a systemd user scope ONLY after verifying its `Description` matches
/// `expected_dir`, so a naming collision or stale unit can never stop another
/// instance's live display scope.
fn stop_scope_unit(unit: &str, expected_dir: &Path) {
    let expected = scope_description(expected_dir);
    let owned = Command::new("systemctl")
        .args(["--user", "show", "-p", "Description", "--value", unit])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == expected);
    if !owned {
        tracing::debug!("skipping stop for unowned or absent scope {unit}");
        return;
    }
    Command::new("systemctl")
        .args(["--user", "stop", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

/// Append a verified `<pid>:<starttime_ticks>` entry to `launched.pids` in `dir`.
pub(crate) fn append_launched_pid(dir: &Path, pid: u32, start_ticks: u64) {
    use std::io::Write as _;
    let path = dir.join("launched.pids");
    if let Ok(mut file) = fs_err::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        writeln!(file, "{pid}:{start_ticks}").ok();
    }
}

/// Load persisted `<pid>:<starttime_ticks>` records from `dir/launched.pids`,
/// keeping only entries whose current `/proc/<pid>/stat` start time still matches.
pub(crate) fn load_verified_launched_pids(dir: &Path) -> std::collections::HashMap<u32, u64> {
    let mut out = std::collections::HashMap::new();
    let Ok(raw) = fs_err::read_to_string(dir.join("launched.pids")) else {
        return out;
    };
    for line in raw.lines() {
        let Some((pid_s, start_s)) = line.trim().split_once(':') else {
            continue;
        };
        let (Ok(pid), Ok(start)) = (pid_s.parse::<u32>(), start_s.parse::<u64>()) else {
            continue;
        };
        if proc_start_ticks(pid) == Some(start) {
            out.insert(pid, start);
        }
    }
    out
}

/// Read Linux `/proc/<pid>/stat` field 22 (`starttime` in clock ticks since boot)
/// so PID reuse can never cause us to signal an unrelated process.
pub(crate) fn proc_start_ticks(pid: u32) -> Option<u64> {
    let stat = fs_err::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(") ")?.1;
    // Field 3 is index 0 after `) `, so field 22 (`starttime`) is index 19.
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

/// Persist `<pid>:<starttime_ticks>` for crash-recovery teardown verification.
pub(crate) fn save_tracked_pid(path: &Path, pid: u32) -> Option<(u32, u64)> {
    let start = proc_start_ticks(pid)?;
    fs_err::write(path, format!("{pid}:{start}")).ok();
    Some((pid, start))
}

/// Read back a `<pid>:<starttime_ticks>` record saved by `save_tracked_pid`.
pub(crate) fn load_tracked_pid(path: &Path) -> Option<(u32, u64)> {
    let raw = fs_err::read_to_string(path).ok()?;
    let (pid_s, start_s) = raw.trim().split_once(':')?;
    let pid = pid_s.parse::<u32>().ok()?;
    let start = start_s.parse::<u64>().ok()?;
    Some((pid, start))
}

/// Send `SIGTERM` to `pid` ONLY when `/proc/<pid>/stat` still has `expected_start`.
pub(crate) fn terminate_verified_pid(pid: u32, expected_start: u64) {
    if proc_start_ticks(pid) != Some(expected_start) {
        return;
    }
    if let Ok(raw) = i32::try_from(pid)
        && raw > 1
    {
        // SAFETY: `pid` was verified via `/proc/<pid>/stat` start ticks immediately prior
        // to belong to the exact process we spawned or attached.
        unsafe {
            libc::kill(raw, libc::SIGTERM);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_names_are_unique_and_include_instance_and_pid() {
        let a = scope_unit_name(1);
        let b = scope_unit_name(1);
        assert_ne!(a, b);
        assert!(a.starts_with("agent-screen-"));
        assert!(
            Path::new(&a)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("scope"))
        );
        assert!(a.contains(&format!("-d1-p{}-", std::process::id())));
    }

    #[test]
    fn launched_pids_roundtrip_filters_mismatched_start_ticks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let self_pid = std::process::id();
        let self_start = proc_start_ticks(self_pid).expect("self /proc stat");
        append_launched_pid(dir.path(), self_pid, self_start);
        // Write a bogus entry for PID 1 with an impossible start time.
        append_launched_pid(dir.path(), 1, u64::MAX);

        let loaded = load_verified_launched_pids(dir.path());
        assert_eq!(loaded.get(&self_pid), Some(&self_start));
        assert!(!loaded.contains_key(&1));
    }
}
