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

/// How much of the card in the app's floating panel `window` is drawn: the
/// share of nearly opaque pixels in a capture of the window alone, over
/// the card less its rounded corners. A window AppKit shows but GPUI never
/// drew is clear, 0; a drawn card is 1. The capture goes under target/e2e
/// as `name`.
pub fn card_drawn(name: &str, window: &Frame) -> f64 {
    let Ok(file) = crate::capture_window(name, window.id) else {
        return 0.0;
    };
    let Some(path) = file.to_str() else {
        return 0.0;
    };
    let size: Vec<f64> = probe(&["imagesize", path])
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    let Some(&image_width) = size.first() else {
        return 0.0;
    };
    let scale = image_width / window.width;
    // Clear of the corners' radius and the border's antialiasing.
    let inset = 16.0;
    let card = window.card();
    let rect = [
        card.x - window.x + inset,
        card.y - window.y + inset,
        card.width - 2.0 * inset,
        card.height - 2.0 * inset,
    ]
    .map(|v| (v * scale).round().to_string());
    probe(&["opaque", path, &rect[0], &rect[1], &rect[2], &rect[3]])
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

/// Whether `card`, in global points, lies whole on one screen and below
/// its menu bar: a card that drops from the menu bar icon is under it.
pub fn on_screen_below_menu_bar(card: &Frame) -> bool {
    probe(&["screens"])
        .unwrap_or_default()
        .lines()
        .map(|line| {
            line.split_whitespace()
                .filter_map(|v| v.parse::<f64>().ok())
                .collect::<Vec<_>>()
        })
        .filter(|s| s.len() == 8)
        .any(|s| {
            let (x, y, w, h, visible_top) = (s[0], s[1], s[2], s[3], s[5]);
            card.x >= x - 0.5
                && card.x + card.width <= x + w + 0.5
                && card.y >= visible_top - 0.5
                && card.y + card.height <= y + h + 0.5
        })
}

/// Check that the card in floating panel `window` is drawn and whole on a
/// screen below the menu bar, not only that AppKit shows its window: a
/// card whose window shows clear (0.1.55's Window Request card) fails,
/// and so does no window at all.
pub fn check_card_drawn(what: &str, name: &str, window: Option<&Frame>) {
    let Some(window) = window else {
        check(&format!("{what}: its card draws"), false, "no window found");
        return;
    };
    let drawn = card_drawn(name, window);
    check(
        &format!("{what}: its card draws"),
        drawn > 0.95,
        format!("{:.0} % of the card opaque", drawn * 100.0),
    );
    let card = window.card();
    check(
        &format!("{what}: its card is on screen, below the menu bar"),
        on_screen_below_menu_bar(&card),
        serde_json::json!(card).to_string(),
    );
}

/// The test app's floating panel window whose card is `width` points
/// wide, as the whole window, margin included.
pub fn card_window_of(pid: u32, width: f64) -> Option<Frame> {
    windows_of(pid)
        .into_iter()
        .find(|w| w.layer > 0 && same_pt(w.card().width, width))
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

/// Capture `card` under target/e2e as `name`, and print where as `label`;
/// nothing without a card.
pub fn capture_card(name: &str, label: &str, card: Option<&Frame>) -> anyhow::Result<()> {
    if let Some(c) = card {
        let file = crate::capture(name, [c.x, c.y, c.width, c.height])?;
        crate::e2e_println!("     {label}: {}", file.display());
    }
    Ok(())
}

pub fn windows_of(pid: u32) -> Vec<Frame> {
    probe(&["windows", &pid.to_string()])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Reject incomplete results before quitting an app. AX includes minimized
/// windows without the private backing surfaces in Core Graphics' full list.
pub fn app_window_ids(pid: u32) -> anyhow::Result<Vec<u64>> {
    let pid = pid.to_string();
    parse_windows(probe(&["windows", &pid]), probe(&["axwindows", &pid]))
}

fn parse_windows(
    visible: anyhow::Result<String>,
    ax: anyhow::Result<String>,
) -> anyhow::Result<Vec<u64>> {
    let mut ids: Vec<u64> = serde_json::from_str(&ax?)?;
    for line in visible?.lines() {
        let frame: Frame = serde_json::from_str(line)?;
        if frame.layer == 0 && !ids.contains(&frame.id) {
            ids.push(frame.id);
        }
    }
    Ok(ids)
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
    use super::{names_profile, parse_windows};
    use std::path::Path;

    #[test]
    fn only_a_successful_empty_probe_means_no_windows() {
        let failed = || Err(anyhow::anyhow!("probe failed"));
        assert!(parse_windows(failed(), Ok("[]".into())).is_err());
        assert!(parse_windows(Ok(String::new()), failed()).is_err());
        assert!(
            parse_windows(Ok(String::new()), Ok("[]".into()))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_malformed_window_invalidates_the_whole_list() {
        let frame = r#"{"id":1,"layer":0,"x":0,"y":0,"width":50,"height":50}"#;
        let ax = || Ok("[2]".into());
        assert_eq!(parse_windows(Ok(frame.into()), ax()).unwrap(), [2, 1]);
        assert!(parse_windows(Ok(format!("{frame}\n{{}}")), ax()).is_err());
        assert!(parse_windows(Ok(format!("{frame}\nbroken")), ax()).is_err());
        assert!(parse_windows(Ok(frame.into()), Ok("[2,null]".into())).is_err());
    }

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
