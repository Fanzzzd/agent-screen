//! The `aerospace` command line client.
//!
//! Every call blocks, so run them off the main thread: AeroSpace answers by
//! querying every app's windows over AX, ours included, and blocking the
//! main thread on it deadlocks until AX times out. A stuck CLI is killed
//! after 5 s.

#[cfg(test)]
mod tests;

pub(crate) mod claims;

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) struct AeroSpace {
    executable: &'static str,
}

impl AeroSpace {
    /// Some while AeroSpace is running and its CLI is installed.
    pub(crate) fn current() -> Option<Self> {
        if !super::app::is_running("bobko.aerospace") {
            return None;
        }
        ["/opt/homebrew/bin/aerospace", "/usr/local/bin/aerospace"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
            .map(|executable| Self { executable })
    }

    pub(crate) fn move_to_monitor_if(
        &self,
        window: u32,
        monitor: &str,
        still_valid: impl Fn() -> bool,
    ) -> Result<(), String> {
        if !still_valid() {
            return Err("the display ended".into());
        }
        let workspace = self
            .visible_workspace(monitor)?
            .ok_or_else(|| format!("no visible workspace on monitor {monitor}"))?;
        if !still_valid() {
            return Err("the display ended".into());
        }
        tracing::debug!("aerospace: window {window} to workspace {workspace} on monitor {monitor}");
        self.move_window(window, &workspace)
    }

    pub(crate) fn move_window(&self, window: u32, workspace: &str) -> Result<(), String> {
        self.run(&[
            "move-node-to-workspace",
            "--window-id",
            &window.to_string(),
            workspace,
        ])
        .map(|_| ())
    }

    /// Every window AeroSpace files in a workspace, in one call. With
    /// `ignored-monitors`, windows on an Agent Display aren't among them.
    pub(crate) fn managed_windows(&self) -> Result<std::collections::HashSet<u32>, String> {
        Ok(self
            .run(&["list-windows", "--all", "--format", "%{window-id}"])?
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect())
    }

    /// The workspace a window belongs to.
    pub(crate) fn workspace_of(&self, window: u32) -> Result<Option<String>, String> {
        let id = window.to_string();
        Ok(self
            .run(&[
                "list-windows",
                "--all",
                "--format",
                "%{window-id}|%{workspace}",
            ])?
            .lines()
            .filter_map(|line| line.split_once('|'))
            .find(|(w, _)| *w == id)
            .map(|(_, workspace)| workspace.to_string()))
    }

    /// Windows in the workspace shown on the monitor named `name`, in one
    /// call: right after a display change AeroSpace answers each call late.
    pub(crate) fn visible_windows_on(&self, name: &str) -> Result<Vec<u32>, String> {
        Ok(self
            .run(&[
                "list-windows",
                "--all",
                "--format",
                "%{window-id}|%{monitor-name}|%{workspace-is-visible}",
            ])?
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, '|');
                let (id, monitor, visible) = (parts.next()?, parts.next()?, parts.next()?);
                (monitor == name && visible == "true")
                    .then(|| id.parse().ok())
                    .flatten()
            })
            .collect())
    }

    /// The monitor AeroSpace files a window under, and whether its workspace
    /// shows there, from one snapshot. None for a window AeroSpace doesn't
    /// manage, such as a panel.
    pub(crate) fn whereabouts(&self, window: u32) -> Result<Option<(String, bool)>, String> {
        let id = window.to_string();
        Ok(self
            .run(&[
                "list-windows",
                "--all",
                "--format",
                "%{window-id}|%{monitor-name}|%{workspace-is-visible}",
            ])?
            .lines()
            .find_map(|line| {
                let mut parts = line.splitn(3, '|');
                (parts.next()? == id).then(|| {
                    (
                        parts.next().unwrap_or("").to_string(),
                        parts.next() == Some("true"),
                    )
                })
            }))
    }

    /// Whether AeroSpace manages any Agent Display right now.
    pub(crate) fn lists_agent_display(&self) -> Result<bool, String> {
        Ok(self
            .run(&["list-monitors", "--format", "%{monitor-name}"])?
            .lines()
            .any(is_agent_display))
    }

    pub(crate) fn monitor_id(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self
            .run(&["list-monitors", "--format", "%{monitor-id}|%{monitor-name}"])?
            .lines()
            .filter_map(|line| line.split_once('|'))
            .find(|(_, n)| *n == name)
            .map(|(id, _)| id.to_string()))
    }

    pub(crate) fn visible_workspace(&self, monitor: &str) -> Result<Option<String>, String> {
        let name = self.run(&["list-workspaces", "--monitor", monitor, "--visible"])?;
        let name = name.trim();
        Ok((!name.is_empty()).then(|| name.to_string()))
    }

    pub(crate) fn window_ids(&self, workspace: &str) -> Result<Vec<u32>, String> {
        Ok(self
            .run(&[
                "list-windows",
                "--workspace",
                workspace,
                "--format",
                "%{window-id}",
            ])?
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect())
    }

    pub(crate) fn move_workspace(&self, workspace: &str, monitor: &str) -> Result<(), String> {
        tracing::debug!("aerospace: workspace {workspace} to monitor {monitor}");
        self.run(&[
            "move-workspace-to-monitor",
            "--workspace",
            workspace,
            monitor,
        ])
        .map(|_| ())
    }

    pub(crate) fn focus_workspace(&self, workspace: &str) -> Result<(), String> {
        self.run(&["workspace", workspace]).map(|_| ())
    }

    /// Every workspace's monitor, what each monitor shows, and the focused
    /// workspace, in one call.
    pub(crate) fn layout(&self) -> Result<Layout, String> {
        let mut layout = Layout::default();
        let list = self.run(&[
            "list-workspaces",
            "--all",
            "--format",
            "%{workspace}|%{monitor-name}|%{workspace-is-visible}|%{workspace-is-focused}",
        ])?;
        for line in list.lines() {
            let parts: Vec<&str> = line.split('|').collect();
            let [workspace, monitor, visible, focused] = parts[..] else {
                continue;
            };
            layout
                .monitor_of
                .insert(workspace.to_string(), monitor.to_string());
            if visible == "true" {
                layout
                    .shown
                    .insert(monitor.to_string(), workspace.to_string());
            }
            if focused == "true" {
                layout.focused = Some(workspace.to_string());
            }
        }
        Ok(layout)
    }

    /// Note where the user's workspaces are now, for `restore`. Workspaces
    /// on Agent Displays keep the monitor noted before. Call it only when no
    /// Agent Display shows a workspace of the user's.
    pub(crate) fn remember(&self) {
        let Ok(now) = self.layout() else { return };
        keep(now);
    }

    /// `remember`, while no Agent Display is there to have taken anything:
    /// before the first one opens.
    pub(crate) fn remember_before_first(&self) {
        let Ok(now) = self.layout() else { return };
        if !now.monitor_of.values().any(|m| is_agent_display(m)) {
            keep(now);
        }
    }

    /// Where the user had a workspace, as a monitor AeroSpace can move it
    /// to now: the remembered monitor if it is still there, else the main.
    /// Returns `Err` if querying AeroSpace fails so callers abort instead of
    /// guessing `"main"`.
    pub(crate) fn home_of(&self, workspace: &str) -> Result<String, String> {
        let monitor = remembered()
            .as_ref()
            .and_then(|l| l.monitor_of.get(workspace).cloned());
        let Some(name) = monitor else {
            return Ok("main".to_string());
        };
        Ok(self
            .monitor_id(&name)?
            .unwrap_or_else(|| "main".to_string()))
    }

    /// After workspaces moved back from Agent Displays: show on each of the
    /// user's monitors the workspace it showed before, and focus the one
    /// that was focused.
    pub(crate) fn restore(&self) {
        let Some(before) = remembered().clone() else {
            return;
        };
        let Ok(now) = self.layout() else { return };
        for workspace in to_show(&before, &now) {
            tracing::info!("aerospace: showing workspace {workspace} where it was");
            if let Err(e) = self.focus_workspace(&workspace) {
                tracing::warn!("aerospace: showing workspace {workspace} failed: {e}");
            }
        }
        if let Some(focused) = before.focused
            && now.focused.as_ref() != Some(&focused)
            && !is_agent_display(before.monitor_of.get(&focused).map_or("", |m| m))
            && let Err(e) = self.focus_workspace(&focused)
        {
            tracing::warn!("aerospace: refocusing workspace {focused} failed: {e}");
        }
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        // Each command makes AeroSpace refresh every window first.
        tracing::debug!("aerospace {}", args.join(" "));
        let mut child = Command::new(self.executable)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Drain stdout while waiting, so a long window list cannot fill the pipe.
        let reader = child.stdout.take().map(|mut stdout| {
            std::thread::spawn(move || {
                let mut output = String::new();
                if let Err(e) = stdout.read_to_string(&mut output) {
                    tracing::debug!("aerospace: reading output failed: {e}");
                }
                output
            })
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
            if Instant::now() > deadline {
                // The command is being abandoned; a process that already exited
                // or cannot be reaped changes nothing for the caller.
                child.kill().ok();
                child.wait().ok();
                return Err(format!(
                    "aerospace {} timed out",
                    args.first().unwrap_or(&"")
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let output = reader.and_then(|r| r.join().ok()).unwrap_or_default();
        if !status.success() {
            let mut errors = String::new();
            child
                .stderr
                .take()
                .map(|mut s| s.read_to_string(&mut errors));
            return Err(errors.trim().to_string());
        }
        Ok(output)
    }
}

// MARK: The user's workspaces

/// Where AeroSpace keeps workspaces, by monitor name.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Layout {
    pub monitor_of: std::collections::HashMap<String, String>,
    /// The workspace each monitor shows.
    pub shown: std::collections::HashMap<String, String>,
    pub focused: Option<String>,
}

static REMEMBERED: parking_lot::Mutex<Option<Layout>> = parking_lot::Mutex::new(None);

fn remembered() -> parking_lot::MutexGuard<'static, Option<Layout>> {
    REMEMBERED.lock()
}

fn keep(now: Layout) {
    let mut remembered = remembered();
    *remembered = Some(merged(remembered.take(), now));
}

fn is_agent_display(monitor: &str) -> bool {
    monitor.starts_with("Agent Screen")
}

/// `now`, except that what sits on Agent Displays keeps its place in
/// `before`: AeroSpace put it there, the user didn't.
fn merged(before: Option<Layout>, now: Layout) -> Layout {
    let before = before.unwrap_or_default();
    let mut layout = Layout {
        focused: now
            .focused
            .clone()
            .filter(|w| !now.monitor_of.get(w).is_some_and(|m| is_agent_display(m)))
            .or(before.focused),
        ..Layout::default()
    };
    for (workspace, monitor) in now.monitor_of {
        let monitor = if is_agent_display(&monitor) {
            match before.monitor_of.get(&workspace) {
                Some(m) => m.clone(),
                None => continue,
            }
        } else {
            monitor
        };
        layout.monitor_of.insert(workspace, monitor);
    }
    for (monitor, workspace) in now.shown {
        if !is_agent_display(&monitor) {
            layout.shown.insert(monitor, workspace);
        }
    }
    layout
}

/// Workspaces to show again: each of the user's monitors showed one before
/// and shows another now, though the workspace is back on that monitor.
fn to_show(before: &Layout, now: &Layout) -> Vec<String> {
    let mut show: Vec<String> = before
        .shown
        .iter()
        .filter(|(monitor, workspace)| {
            now.shown.get(*monitor) != Some(*workspace)
                && now.monitor_of.get(*workspace) == Some(*monitor)
        })
        .map(|(_, workspace)| workspace.clone())
        .collect();
    show.sort();
    show
}

// MARK: ignored-monitors

/// Whether AeroSpace leaves Agent Displays alone, through its
/// `ignored-monitors` option (docs/adr/0006).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ignoring {
    /// The config ignores Agent Displays.
    Yes,
    /// The running AeroSpace has the option and the config doesn't use it.
    Available,
    /// The running AeroSpace has no such option, as stock AeroSpace.
    Unsupported,
}

/// What every Agent Display's name starts with.
const DISPLAY_NAME: &str = "Agent Screen 1";
const PATTERN: &str = "'^Agent Screen'";

/// None while AeroSpace isn't running. Reads AeroSpace's binary once per
/// build, about 20 MB: run it off the main thread.
pub(crate) fn ignoring() -> Option<Ignoring> {
    store(read_ignoring(false))
}

/// The same, asked while an Agent Display exists, which AeroSpace lists
/// unless it has loaded `ignored-monitors`. A Yes holds until AeroSpace or
/// its config file changes, so later checks skip asking AeroSpace, which
/// answers slowly just after a display appears.
pub(crate) fn ignoring_with_display() -> Option<Ignoring> {
    store(read_ignoring(true))
}

fn store(answer: Option<Ignoring>) -> Option<Ignoring> {
    IGNORES.store(
        answer == Some(Ignoring::Yes),
        std::sync::atomic::Ordering::Relaxed,
    );
    answer
}

static IGNORES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether AeroSpace left Agent Displays alone when last checked: then
/// nothing needs moving away from it.
pub(crate) fn ignores_now() -> bool {
    IGNORES.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether Agent Screen needs to move the user's workspaces off Agent Displays.
/// An unavailable or protecting AeroSpace needs no guard; another window
/// manager's availability does not change that answer.
pub(crate) fn needs_guard(ignoring: Option<Ignoring>) -> bool {
    ignoring.is_some_and(|answer| answer != Ignoring::Yes)
}

/// The AeroSpace process and config file last seen leaving an existing
/// Agent Display alone.
static LOADED: parking_lot::Mutex<Option<(i32, Option<std::time::SystemTime>)>> =
    parking_lot::Mutex::new(None);

fn read_ignoring(display_exists: bool) -> Option<Ignoring> {
    let bundle = super::app::running_bundle("bobko.aerospace")?;
    let binary = bundle.join("Contents/MacOS/AeroSpace");
    // It leaves the displays in Agent Screen's claim file alone, whatever
    // its config says.
    if contains(&binary, b"aerospace-claims-v1") {
        return Some(Ignoring::Yes);
    }
    if !supports_ignored_monitors(&binary) {
        return Some(Ignoring::Unsupported);
    }
    let path = config_path();
    let configured = path
        .as_ref()
        .and_then(|path| fs_err::read_to_string(path).ok())
        .is_some_and(|text| ignores_agent_displays(&text));
    let key = (
        super::app::running_pid(&bundle).unwrap_or(0),
        path.and_then(|p| fs_err::metadata(p).and_then(|m| m.modified()).ok()),
    );
    let mut loaded = LOADED.lock();
    // Asking AeroSpace makes it refresh every window, which takes a second
    // under load and stalls it meanwhile. With no Agent Display online it
    // would list none whatever its config, so the file decides; once one
    // is online, ask once per AeroSpace process and config.
    let display_exists = display_exists
        || super::cg::online()
            .into_iter()
            .any(super::cg::is_agent_screen);
    // The file may say so before AeroSpace reloads it: an AeroSpace that
    // still lists an Agent Display hasn't.
    let ignores = configured
        && (*loaded == Some(key)
            || !display_exists
            || !AeroSpace::current().is_some_and(|a| a.lists_agent_display().unwrap_or(true)));
    if ignores && display_exists {
        *loaded = Some(key);
    } else if !ignores {
        *loaded = None;
    }
    Some(if ignores {
        Ignoring::Yes
    } else {
        Ignoring::Available
    })
}

fn supports_ignored_monitors(binary: &std::path::Path) -> bool {
    contains(binary, b"ignored-monitors")
}

/// Whether a binary holds `needle`, remembered per build.
fn contains(binary: &std::path::Path, needle: &'static [u8]) -> bool {
    type Seen = Vec<(
        &'static [u8],
        std::path::PathBuf,
        std::time::SystemTime,
        bool,
    )>;
    static SEEN: parking_lot::Mutex<Seen> = parking_lot::Mutex::new(Vec::new());
    let modified = fs_err::metadata(binary).and_then(|m| m.modified()).ok();
    let mut seen = SEEN.lock();
    if let Some(modified) = modified
        && let Some((.., answer)) = seen
            .iter()
            .find(|(n, path, at, _)| *n == needle && path == binary && *at == modified)
    {
        return *answer;
    }
    let answer =
        fs_err::read(binary).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle));
    if let Some(modified) = modified {
        seen.retain(|(n, ..)| *n != needle);
        seen.push((needle, binary.to_path_buf(), modified, answer));
    }
    answer
}

/// The config AeroSpace reads: `~/.aerospace.toml`, else the one under
/// `$XDG_CONFIG_HOME`, by default `~/.config`.
pub(crate) fn config_path() -> Option<std::path::PathBuf> {
    configs().into_iter().next()
}

/// Every config file present. AeroSpace refuses to start with two.
pub(crate) fn configs() -> Vec<std::path::PathBuf> {
    [home().join(".aerospace.toml"), xdg_config_path()]
        .into_iter()
        .filter(|p| p.exists())
        .collect()
}

fn home() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
}

fn xdg_config_path() -> std::path::PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"))
        .join("aerospace/aerospace.toml")
}

/// The list of `ignored-monitors = [...]` in a config, as its span in
/// `text` between the brackets.
fn ignored_monitors_list(text: &str) -> Option<std::ops::Range<usize>> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let key = line.trim_start();
        if let Some(rest) = key.strip_prefix("ignored-monitors")
            && rest.trim_start().starts_with('=')
        {
            let open = offset + line.find('[')? + 1;
            return Some(open..open + list_end(&text[open..])?);
        }
        offset += line.len();
    }
    None
}

/// Where a TOML list of strings ends: the first `]` outside quotes.
fn list_end(text: &str) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    let mut comment = false;
    for (i, c) in text.char_indices() {
        if comment {
            comment = c != '\n';
            continue;
        }
        match (quote, c) {
            (None, '#') => comment = true,
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                continue;
            }
            (Some(q), c) if c == q && !escaped => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None, ']') => return Some(i),
            _ => {}
        }
        escaped = false;
    }
    None
}

/// TOML text without its `#` comments; quoted `#`s stay.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut quote, mut escaped, mut comment) = (None, false, false);
    for c in text.chars() {
        if comment {
            comment = c != '\n';
            if !comment {
                out.push(c);
            }
            continue;
        }
        match (quote, c) {
            (None, '#') => {
                comment = true;
                continue;
            }
            (Some('"'), '\\') if !escaped => {
                escaped = true;
                out.push(c);
                continue;
            }
            (Some(q), c) if c == q && !escaped => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            _ => {}
        }
        escaped = false;
        out.push(c);
    }
    out
}

/// Whether a config's `ignored-monitors` matches Agent Displays. AeroSpace
/// takes each entry as a case-insensitive regex searched in the name.
pub(crate) fn ignores_agent_displays(text: &str) -> bool {
    let Some(list) = ignored_monitors_list(text) else {
        return false;
    };
    let entries = regex::Regex::new(r#"'([^']*)'|"((?:[^"\\]|\\.)*)""#)
        .expect("the quoted-string pattern is a valid regex");
    entries
        .captures_iter(&without_comments(&text[list]))
        .any(|c| {
            let pattern = c.get(1).or_else(|| c.get(2)).map_or("", |m| m.as_str());
            regex::RegexBuilder::new(pattern)
                .case_insensitive(true)
                .build()
                .is_ok_and(|r| r.is_match(DISPLAY_NAME))
        })
}

/// A config with Agent Displays added to `ignored-monitors`.
pub(crate) fn with_agent_displays_ignored(text: &str) -> String {
    if let Some(list) = ignored_monitors_list(text) {
        let separator = if text[list.clone()].trim().is_empty() {
            ""
        } else {
            ", "
        };
        return format!(
            "{}{PATTERN}{separator}{}",
            &text[..list.start],
            &text[list.start..]
        );
    }
    // A top-level key: before any table, so at the top.
    format!(
        "# Agent Screen's virtual displays are for AI agents: leave them alone.\n\
         ignored-monitors = [{PATTERN}]\n\n{text}"
    )
}

/// What `ignore_agent_displays` did.
pub(crate) struct Ignored {
    pub config: std::path::PathBuf,
    /// The old config, kept beside it; None if there was none.
    pub backup: Option<std::path::PathBuf>,
}

/// Why `ignore_agent_displays` failed, and what the config is now.
pub(crate) struct NotIgnored {
    pub reason: String,
    /// The config as it was: nothing written, or the old one put back.
    pub unchanged: bool,
}

fn not_written(reason: impl Into<String>) -> NotIgnored {
    NotIgnored {
        reason: reason.into(),
        unchanged: true,
    }
}

/// Replace a file in one step, so AeroSpace never reads half of it. A
/// symlinked config, as dotfile managers make, keeps its link: the file it
/// points to changes.
fn replace(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let path = &fs_err::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temporary = path.with_file_name(format!(".{name}.agent-screen"));
    fs_err::write(&temporary, text)?;
    fs_err::rename(&temporary, path)
}

/// Add Agent Displays to `ignored-monitors` and reload AeroSpace's config.
/// Keeps the old config beside it and puts it back if AeroSpace refuses the
/// new one. A user without a config gets AeroSpace's default config, which
/// is what AeroSpace runs without one. Blocking.
pub(crate) fn ignore_agent_displays() -> Result<Ignored, NotIgnored> {
    let aerospace = AeroSpace::current().ok_or_else(|| not_written("AeroSpace isn't running"))?;
    let present = configs();
    if present.len() > 1 {
        let names: Vec<String> = present.iter().map(|p| p.display().to_string()).collect();
        return Err(not_written(format!(
            "there are two configs, {}; AeroSpace reads neither until one is gone",
            names.join(" and ")
        )));
    }
    let (path, old) = match present.into_iter().next() {
        Some(path) => {
            let old = fs_err::read_to_string(&path).map_err(|e| not_written(e.to_string()))?;
            (path, Some(old))
        }
        None => (xdg_config_path(), None),
    };
    let base = if let Some(old) = &old {
        old.clone()
    } else {
        let bundle = super::app::running_bundle("bobko.aerospace")
            .ok_or_else(|| not_written("AeroSpace isn't running"))?;
        fs_err::read_to_string(bundle.join("Contents/Resources/default-config.toml"))
            .map_err(|e| not_written(format!("AeroSpace's default config: {e}")))?
    };
    let backup = if let Some(old) = &old {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut backup = path.with_file_name(format!("{name}.before-agent-screen"));
        let mut n = 2;
        while backup.exists() {
            backup = path.with_file_name(format!("{name}.before-agent-screen-{n}"));
            n += 1;
        }
        fs_err::write(&backup, old).map_err(|e| not_written(e.to_string()))?;
        Some(backup)
    } else {
        if let Some(dir) = path.parent() {
            fs_err::create_dir_all(dir).map_err(|e| not_written(e.to_string()))?;
        }
        None
    };
    replace(&path, &with_agent_displays_ignored(&base)).map_err(|e| {
        not_written(format!(
            "{} can't be written ({e}); if your dotfiles manage it, add ignored-monitors = ['^Agent Screen'] there",
            path.display()
        ))
    })?;
    if let Err(refused) = aerospace.run(&["reload-config", "--no-gui"]) {
        let restored = match &old {
            Some(old) => replace(&path, old),
            None => fs_err::remove_file(&path),
        };
        if let Err(e) = aerospace.run(&["reload-config", "--no-gui"]) {
            tracing::warn!("aerospace: reloading the restored config failed: {e}");
        }
        return Err(NotIgnored {
            reason: refused,
            unchanged: restored.is_ok(),
        });
    }
    IGNORES.store(true, std::sync::atomic::Ordering::Relaxed);
    Ok(Ignored {
        config: path,
        backup,
    })
}
