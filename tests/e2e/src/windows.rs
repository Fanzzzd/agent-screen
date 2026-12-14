use crate::{check, osa, out, probe, same_pt, sh_lenient, sleep_ms};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A region of the screen: x, y, width and height in global points.
pub type Rect = [f64; 4];

/// An on-screen window of a process, as `probe windows` lists it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Frame {
    pub id: u64,
    pub layer: i64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The room around each floating card in its window, top, left, bottom,
/// right, where the app draws the card's shadow: its elevation's whole
/// extent (`Panel::Floating`).
#[must_use]
pub fn card_margin() -> [f64; 4] {
    agent_screen_model::elevation::FLOATING.margin()
}

/// The card in a floating panel's window, as x, y, width and height from
/// the window's: the window less `card_margin()`. `debugViewer`'s
/// `frame` is the Viewer's whole window.
#[must_use]
pub fn card_rect([x, y, width, height]: Rect) -> Rect {
    let [top, left, bottom, right] = card_margin();
    [
        x + left,
        y + top,
        width - left - right,
        height - top - bottom,
    ]
}

impl Frame {
    /// The card in this window: the window less `card_margin()`.
    #[must_use]
    pub fn card(&self) -> Self {
        let [top, left, bottom, right] = card_margin();
        Self {
            id: self.id,
            layer: self.layer,
            x: self.x + left,
            y: self.y + top,
            width: self.width - left - right,
            height: self.height - top - bottom,
        }
    }
}

/// The test app's floating card `width` points wide (the Help Card and
/// the cards that drop from the menu bar icon are 320), as the card alone,
/// less the margin its window keeps for the card's shadow.
pub fn card_of(pid: u32, width: f64) -> Option<Frame> {
    windows_of(pid)
        .into_iter()
        .find(|w| w.layer > 0 && same_pt(w.card().width, width))
        .map(|w| w.card())
}

pub fn windows_of(pid: u32) -> Vec<Frame> {
    probe(&["windows", &pid.to_string()])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

pub fn pid_of(pattern: &str) -> Option<u32> {
    sh_lenient("/usr/bin/pgrep", &["-f", pattern])
        .lines()
        .next()
        .and_then(|p| p.parse().ok())
}

pub fn running(name: &str) -> bool {
    !sh_lenient("/usr/bin/pgrep", &["-x", name]).is_empty()
}

/// Wait up to `ms` for no process named `name` to run; false when one
/// still does.
pub fn wait_gone(name: &str, ms: u64) -> bool {
    for _ in 0..ms / 100 {
        if !running(name) {
            return true;
        }
        sleep_ms(100);
    }
    !running(name)
}

/// The front app is a system alert, a prompt `UserNotificationCenter`
/// draws. macOS then gives an app that starts the front, so the app shows
/// its first window on the main display for a moment however it was
/// started (#358).
pub fn system_alert_in_front() -> bool {
    probe(&["front"]).is_ok_and(|name| name == "UserNotificationCenter")
}

/// `name` is running with windows: a headless browser that a script on this
/// Mac drives is no one's to look at.
pub fn running_headed(name: &str) -> bool {
    sh_lenient("/usr/bin/pgrep", &["-x", name])
        .lines()
        .any(|pid| !sh_lenient("/bin/ps", &["-o", "args=", "-p", pid]).contains("--headless"))
}

/// Kill the processes whose command line holds `path`, a path inside this
/// checkout: a run of the same script in another worktree has its own path,
/// so its fixtures live on.
pub fn kill_ours(path: impl AsRef<Path>) {
    Command::new("/usr/bin/pkill")
        .arg("-f")
        .arg(path.as_ref())
        .status()
        .ok();
}

/// The executable of the app `name`.app this checkout builds in `out()`,
/// by its real path, which process listings show: `target` may link to a
/// shared target directory.
pub fn our_binary(name: &str) -> PathBuf {
    let path = out().join(format!("{name}.app/Contents/MacOS/{name}"));
    fs_err::canonicalize(&path).unwrap_or(path)
}

/// Quit every browser process on the profile folder `dir`: TERM, then KILL
/// after 5 s, as a throwaway profile's browser has nothing to save. The
/// processes are found by their exact `--user-data-dir=` argument, never
/// by a pattern, so a folder such as `Browser Profiles (e2e)` matches. A
/// process still running after that fails the script.
pub fn quit_profile(dir: &Path) {
    let gone = |signal: libc::c_int| {
        for pid in profile_pids(dir) {
            // SAFETY: `kill` takes plain integers and touches no memory; the pid names a process on this profile.
            unsafe { libc::kill(pid, signal) };
        }
        for _ in 0..50 {
            if profile_pids(dir).is_empty() {
                return true;
            }
            sleep_ms(100);
        }
        false
    };
    if profile_pids(dir).is_empty() || gone(libc::SIGTERM) || gone(libc::SIGKILL) {
        return;
    }
    check(
        &format!("the browser on {} quit", dir.display()),
        false,
        format!("still running: {:?}", profile_pids(dir)),
    );
}

/// The processes whose command line has `--user-data-dir=<dir>` as a whole
/// argument.
pub fn profile_pids(dir: &Path) -> Vec<i32> {
    let listing = sh_lenient("/bin/ps", &["-axww", "-o", "pid=,command="]);
    listing
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            names_profile(command, dir)
                .then(|| pid.parse().ok())
                .flatten()
        })
        .filter(|&pid: &i32| u32::try_from(pid) != Ok(std::process::id()))
        .collect()
}

/// Whether the command line `command`, as `ps` prints it, passes
/// `--user-data-dir=<dir>` as a whole argument.
fn names_profile(command: &str, dir: &Path) -> bool {
    let wanted = format!("--user-data-dir={}", dir.display());
    command.match_indices(&wanted).any(|(at, _)| {
        let before = command[..at].chars().next_back();
        let after = command[at + wanted.len()..].chars().next();
        before.is_none_or(|c| c == ' ') && after.is_none_or(|c| c == ' ')
    })
}

/// The screen is locked: it shows no windows, can't be captured and takes
/// no input.
pub fn locked() -> bool {
    probe(&["locked"]).is_ok_and(|s| s == "1")
}

/// What the tests must leave as they found it.
#[derive(Debug, PartialEq)]
pub struct Snapshot {
    pub front: String,
    pub workspace: String,
}

pub fn snapshot() -> Snapshot {
    Snapshot {
        front: osa(
            "tell application \"System Events\" to get name of first process whose frontmost is true",
        ),
        workspace: sh_lenient("aerospace", &["list-workspaces", "--focused"]),
    }
}

pub fn restore(before: &Snapshot) {
    let now = snapshot();
    if !before.front.is_empty() && now.front != before.front {
        osa(&format!(
            "tell application \"{}\" to activate",
            before.front
        ));
    }
    if !before.workspace.is_empty() && now.workspace != before.workspace {
        sh_lenient("aerospace", &["workspace", &before.workspace]);
    }
    let after = snapshot();
    check(
        "front app and workspace unchanged",
        after == *before,
        format!(
            "{}/{} → {}/{}",
            before.front, before.workspace, after.front, after.workspace
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::names_profile;
    use std::path::Path;

    #[test]
    fn a_profile_with_parentheses_and_spaces_matches_only_as_a_whole_argument() {
        let dir = Path::new("/U/Agent Screen/Browser Profiles (e2e)/com.google.Chrome");
        let chrome = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
        let agents = format!(
            "{chrome} --remote-debugging-pipe --user-data-dir={} --no-first-run",
            dir.display()
        );
        assert!(names_profile(&agents, dir));
        assert!(names_profile(
            &format!("{chrome} --user-data-dir={}", dir.display()),
            dir
        ));
        assert!(!names_profile(
            &format!("{chrome} --user-data-dir={}2", dir.display()),
            dir
        ));
        assert!(!names_profile(chrome, dir));
        assert!(!names_profile(
            &format!(
                "{chrome} --user-data-dir=/U/Agent Screen/Browser Profiles e2e/com.google.Chrome"
            ),
            dir
        ));
    }
}
