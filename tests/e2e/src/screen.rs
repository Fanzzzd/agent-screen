use crate::{
    Rect, check, command, debug_app, env_is, hide_sign, out, probe, root, script_name, sh,
    sleep_ms, tool,
};
use anyhow::{Context, Result, bail};
use md5::{Digest, Md5};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

/// tools/sighting.swift, watching the user's displays for the test's windows
/// while `run` runs the script.
static SIGHTING: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);

/// When the watch began: sightings count their times from it.
static SIGHTING_SINCE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// What a script lets show on the user's screen: an owner ("" for any),
/// how long each of its windows may show there, in ms, and from when, in
/// ms since the watch began.
static ALLOWED: std::sync::Mutex<Vec<(String, u64, i64)>> = std::sync::Mutex::new(Vec::new());

/// Let `owner`'s windows ("" for any process of the test) that first show
/// from now on stay on the user's screen for up to `ms` each, for the
/// reason `why`, printed with the result. The default is none at all: give
/// a budget only for what Agent Screen can't prevent, as a window macOS or
/// the app shows before any call reaches it, or for a window the script
/// puts there on purpose, as `alerts` does.
pub fn allow_on_your_screen(owner: &str, ms: u64, why: &str) {
    crate::e2e_println!("allowed on your screen from here: {owner:?} for {ms} ms, {why}");
    let from = SIGHTING_SINCE.get().map_or(0, |since| {
        i64::try_from(since.elapsed().as_millis()).unwrap_or(i64::MAX)
    });
    ALLOWED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((owner.to_string(), ms, from));
}

/// A window of the test's that showed on the user's screen.
#[derive(Debug, Deserialize)]
pub struct Sighting {
    pub owner: String,
    pub pid: i64,
    pub path: String,
    pub title: String,
    pub layer: i64,
    pub frame: [f64; 4],
    /// When it first and last showed, in ms since the script started.
    pub first: i64,
    pub last: i64,
    /// How long it showed, in all.
    pub ms: i64,
    /// The 1-minute load average as it first showed.
    #[serde(default)]
    pub load: f64,
}

/// The 1-minute load average above which a time budget isn't judged. The
/// scripts measure a window's time on the user's screen by the wall clock,
/// so on a busy Mac the time Agent Screen and the app wait for a core
/// counts against Agent Screen: with the load at 9 to 72, a running app's
/// new window showed 158 to 226 ms against its 150, nearly all of it in
/// the app's Accessibility answers to the catch. Over 30 launches on a
/// quiet Mac it showed 29 ms in the median and 138 ms at most.
pub const IDLE_LOAD: f64 = 4.0;

/// The 1-minute load average.
pub fn load_average() -> f64 {
    let mut load = [0.0f64; 1];
    // SAFETY: getloadavg writes at most `nelem` doubles into the buffer.
    if unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } == 1 {
        load[0]
    } else {
        0.0
    }
}

/// Check that something took `ms` at most `limit` ms. Over it with the
/// load above `IDLE_LOAD`, `load` at the time, it's not judged: the line
/// says so and counts neither way.
pub fn check_within(label: &str, ms: i64, limit: i64, load: f64, detail: impl AsRef<str>) -> bool {
    let detail = detail.as_ref();
    if ms > limit && load > IDLE_LOAD {
        crate::e2e_println!(
            "not judged {label}: {detail}, over {limit} ms at load {load:.1}, above {IDLE_LOAD}"
        );
        return true;
    }
    check(label, ms <= limit, detail)
}

/// Start watching the user's displays for windows of processes the test
/// started. `E2E_NO_SIGHTING=1` turns it off.
pub(crate) fn start_sighting() {
    if env_is("E2E_NO_SIGHTING", "1") {
        return;
    }
    // The watcher times its sightings from `since`, and allowances count
    // from SIGHTING_SINCE: both clocks start here. Before, the watcher timed
    // from its own launch, some time after the spawn, so a window the script
    // allowed looked older than the allowance.
    SIGHTING_SINCE.set(Instant::now()).ok();
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let mark = root().to_string_lossy().into_owned() + "/";
    // The watcher compares real executable paths: a `target` that is a
    // symlink, as in a worktree sharing another's build, would hide neither.
    let real = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    let overlay = real(out().join("overlay")).to_string_lossy().into_owned();
    let app = real(debug_app()).to_string_lossy().into_owned() + "/";
    let started = tool("sighting").and_then(|watcher| {
        Ok(command(watcher)
            .args([
                &std::process::id().to_string(),
                &since.to_string(),
                &mark,
                &overlay,
                &app,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?)
    });
    match started {
        Ok(child) => {
            *SIGHTING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);
        }
        Err(e) => crate::e2e_println!("not watching your screen: {e:#}"),
    }
}

/// The sightings past what `allowed` lets show, and those only over their
/// allowance's time at a load above `IDLE_LOAD`, which aren't judged: the
/// wall clock counts the waits for a core. A window with no allowance
/// fails at any load.
fn judge_sightings<'a>(
    seen: &'a [Sighting],
    allowed: &[(String, u64, i64)],
) -> (Vec<&'a Sighting>, Vec<&'a Sighting>) {
    let mut offenders = Vec::new();
    let mut unjudged = Vec::new();
    for s in seen {
        let budgets: Vec<u64> = allowed
            .iter()
            .filter(|(owner, _, from)| (owner.is_empty() || *owner == s.owner) && s.first >= *from)
            .map(|(_, ms, _)| *ms)
            .collect();
        if budgets
            .iter()
            .any(|ms| u64::try_from(s.ms).is_ok_and(|have| have <= *ms))
        {
            continue;
        }
        if !budgets.is_empty() && s.load > IDLE_LOAD {
            unjudged.push(s);
        } else {
            offenders.push(s);
        }
    }
    (offenders, unjudged)
}

/// Stop watching and check that nothing the test started showed on the
/// user's screen, past what the script allowed. False when something did.
pub(crate) fn finish_sighting() -> bool {
    let Some(mut child) = SIGHTING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    else {
        return true;
    };
    drop(child.stdin.take());
    let Ok(output) = child.wait_with_output() else {
        return true;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    std::fs::write(
        out().join(format!("sightings-{}.jsonl", script_name())),
        text.as_bytes(),
    )
    .ok();
    let allowed = ALLOWED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let seen: Vec<Sighting> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let (offenders, unjudged) = judge_sightings(&seen, &allowed);
    let lines = |list: &[&Sighting]| -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for s in list {
            let [x, y, w, h] = s.frame;
            write!(
                out,
                "\n  {} (pid {}, layer {}) {:?} at {x},{y} {w}x{h}: {} ms, from {} to {} ms, load {:.1}",
                s.owner, s.pid, s.layer, s.title, s.ms, s.first, s.last, s.load
            ).ok();
        }
        out
    };
    if !unjudged.is_empty() {
        crate::e2e_println!(
            "not judged: {} window(s) over their allowance at a load above {IDLE_LOAD}{}",
            unjudged.len(),
            lines(&unjudged)
        );
    }
    check(
        "nothing the test started showed on your screen",
        offenders.is_empty(),
        format!(
            "{} window(s), {} allowed, {} not judged{}",
            offenders.len(),
            seen.len() - offenders.len() - unjudged.len(),
            unjudged.len(),
            lines(&offenders)
        ),
    )
}

/// A capture of a screen region in global points, written under target/e2e,
/// with the sign off the screen.
pub fn capture(name: &str, [x, y, w, h]: Rect) -> Result<PathBuf> {
    let _hidden = hide_sign();
    let file = out().join(format!("{name}.png"));
    let region = [x, y, w, h].map(|v| v.round().to_string()).join(",");
    sh(
        "/usr/sbin/screencapture",
        &[
            "-x",
            "-R",
            &region,
            file.to_str().expect("e2e paths are valid UTF-8"),
        ],
    )?;
    Ok(file)
}

/// A capture of one window alone, written under target/e2e: other windows
/// over it, such as the user's while they keep working, stay out of it.
pub fn capture_window(name: &str, id: u64) -> Result<PathBuf> {
    let file = out().join(format!("{name}.png"));
    sh(
        "/usr/sbin/screencapture",
        &[
            "-x",
            "-o",
            "-l",
            &id.to_string(),
            file.to_str().expect("e2e paths are valid UTF-8"),
        ],
    )?;
    Ok(file)
}

pub fn digest(file: &Path) -> String {
    use std::fmt::Write as _;
    let bytes = std::fs::read(file).unwrap_or_default();
    let digest = Md5::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        write!(out, "{b:02x}").ok();
    }
    out
}

/// The color at a point of a capture taken at 2x, given in capture points.
pub fn pixel(file: &Path, x: f64, y: f64) -> Vec<f64> {
    probe(&[
        "pixel",
        file.to_str().expect("e2e paths are valid UTF-8"),
        &(x * 2.0).to_string(),
        &(y * 2.0).to_string(),
    ])
    .unwrap_or_default()
    .split(' ')
    .filter_map(|v| v.parse().ok())
    .collect()
}

/// Where a display point is on screen, given the Viewer's image rect.
pub fn on_screen(image: Rect, (width, height): (f64, f64), x: f64, y: f64) -> (f64, f64) {
    (
        image[0] + x * image[2] / width,
        image[1] + y * image[3] / height,
    )
}

/// What tools/flash.swift saw of an app's windows on the user's main display.
#[derive(Debug, Deserialize)]
pub struct Flash {
    pub windows: i64,
    pub ms: i64,
}

/// Watch the main display for `app`'s windows while `work` runs.
pub fn watch_flash<T>(app: &str, work: impl FnOnce() -> Result<T>) -> Result<(Flash, T)> {
    let mut watcher = command(tool("flash")?)
        .arg(app)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("starting flash")?;
    sleep_ms(100);
    let done = work();
    drop(watcher.stdin.take());
    let out = watcher.wait_with_output()?;
    let done = done?;
    let seen = serde_json::from_slice(&out.stdout).context("flash's output")?;
    Ok((seen, done))
}

/// What tools/shown.swift captured of one process on one display: the
/// frames it got, and how many held any of the process's pixels.
#[derive(Debug, Deserialize)]
pub struct Shown {
    pub display: u64,
    pub frames: i64,
    pub shown: i64,
    pub first: Option<i64>,
    pub last: Option<i64>,
    pub saved: Option<String>,
}

/// Capture what process `pid` draws on the user's displays, and on the
/// `extra` displays, while `work` runs: pixels at 60 fps, so a minimize
/// or restore animation counts though the window list doesn't place the
/// window there. `name` names the saved first frame of each display.
pub fn watch_shown<T>(
    name: &str,
    pid: u64,
    extra: &[u64],
    work: impl FnOnce() -> Result<T>,
) -> Result<(Vec<Shown>, T)> {
    let prefix = out().join(name).to_string_lossy().into_owned();
    let mut args = vec![pid.to_string(), prefix];
    args.extend(extra.iter().map(u64::to_string));
    // ScreenCaptureKit leaves a display out of its list now and then while
    // displays change: try again, and fail rather than prove nothing.
    let mut tries = 0;
    let mut watcher = loop {
        tries += 1;
        let mut watcher = command(tool("shown")?)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("starting shown")?;
        // Its captures run once it says so on stderr.
        let mut err = std::io::BufReader::new(watcher.stderr.take().context("shown's stderr")?);
        let mut line = String::new();
        std::io::BufRead::read_line(&mut err, &mut line)?;
        if line.trim() == "ready" {
            break watcher;
        }
        watcher.kill().ok();
        watcher.wait().ok();
        if tries == 3 {
            bail!("shown: {}", line.trim());
        }
        crate::e2e_println!("     shown: {}; trying again", line.trim());
        sleep_ms(500);
    };
    // Frames already on screen arrive first: let them pass.
    sleep_ms(300);
    let done = work();
    // The animation may run on after the call answers.
    sleep_ms(800);
    drop(watcher.stdin.take());
    let out = watcher.wait_with_output()?;
    let done = done?;
    let seen = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    Ok((seen, done))
}

/// The front app's changes while `act` runs, from `probe fronts`, polled
/// every 10 ms: "epoch-ms pid name" per line.
///
/// With `harness`, the window order too: "epoch-ms order:above" when the
/// harness's top window on the main screen is above the front app's,
/// "order:below" or "order:apart" otherwise, at each change.
pub fn fronts_during<T>(
    seconds: u64,
    harness: Option<&str>,
    act: impl FnOnce() -> T,
) -> Result<(T, Vec<String>)> {
    let probe = tool("probe")?;
    let fronts = std::process::Command::new(&probe)
        .args(["fronts", &seconds.to_string()])
        .stdout(Stdio::piped())
        .spawn()?;
    let order = match harness {
        Some(pid) => Some(
            std::process::Command::new(&probe)
                .args(["above", pid, &seconds.to_string()])
                .stdout(Stdio::piped())
                .spawn()?,
        ),
        None => None,
    };
    sleep_ms(200);
    let result = act();
    let output = fronts.wait_with_output()?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(String::from)
        .collect();
    if let Some(order) = order {
        let output = order.wait_with_output()?;
        lines.extend(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|l| l.split_once(' '))
                .map(|(at, how)| format!("{at} order:{how}")),
        );
        lines.sort();
    }
    Ok((result, lines))
}

/// The window of the app sampled with `fronts_during` rose above your front app's after it had been
/// below it: `order:above` lines after the first `order:below`.
pub fn raised(fronts: &[String]) -> Vec<String> {
    let Some(below) = fronts.iter().position(|l| l.ends_with(" order:below")) else {
        return Vec::new();
    };
    fronts[below..]
        .iter()
        .filter(|l| l.ends_with(" order:above"))
        .cloned()
        .collect()
}

/// The app `harness` came back to the front after another app had it: lines of
/// `fronts` naming pid `harness` after one that doesn't.
pub fn taken_back(fronts: &[String], harness: &str) -> Vec<String> {
    let fronts: Vec<String> = fronts
        .iter()
        .filter(|l| !l.contains(" order:"))
        .cloned()
        .collect();
    let is_harness = |l: &String| l.split_whitespace().nth(1) == Some(harness);
    let Some(left) = fronts.iter().position(|l| !is_harness(l)) else {
        return Vec::new();
    };
    fronts[left..]
        .iter()
        .filter(|l| is_harness(l))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    fn sighting(owner: &str, ms: i64, load: f64) -> super::Sighting {
        super::Sighting {
            owner: owner.into(),
            pid: 1,
            path: String::new(),
            title: String::new(),
            layer: 0,
            frame: [0.0; 4],
            first: 1000,
            last: 1000 + ms,
            ms,
            load,
        }
    }

    #[test]
    fn a_window_over_its_allowance_fails_at_idle_and_is_not_judged_under_load() {
        let allowed = vec![("TextEdit".to_string(), 150, 0)];
        let seen = [
            sighting("TextEdit", 120, 0.5),
            sighting("TextEdit", 300, 1.0),
            sighting("TextEdit", 187, 12.0),
            sighting("Calculator", 40, 12.0),
        ];
        let (offenders, unjudged) = super::judge_sightings(&seen, &allowed);
        let ms = |list: &[&super::Sighting]| list.iter().map(|s| s.ms).collect::<Vec<_>>();
        // At idle a 300 ms flash fails; with no allowance a window fails at
        // any load.
        assert_eq!(ms(&offenders), [300, 40]);
        assert_eq!(ms(&unjudged), [187]);
    }
}
