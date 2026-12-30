use crate::runner::{FIRST_FAILURE, PASSES};
use crate::{
    Control, card_of, command, env_is, json, locked, manifest, now_ms, probe, sh, sleep_ms, tool,
};
use agent_screen_model::i18n::{Lang, choose, parse};
use anyhow::{Context, Result};
use std::io::Read as _;
use std::process::{ChildStdin, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static LANGUAGE: OnceLock<Lang> = OnceLock::new();

fn select_language(preferred: &str) -> Lang {
    std::env::var("AGENTSCREEN_LANG")
        .ok()
        .as_deref()
        .and_then(parse)
        .unwrap_or_else(|| choose(&[preferred]))
}

pub(crate) fn language() -> Lang {
    LANGUAGE
        .get()
        .copied()
        .unwrap_or_else(|| select_language(""))
}

pub fn t(en: &'static str, zh: &'static str) -> &'static str {
    language().t(en, zh)
}

/// Select a plain keyboard layout for a script whose posted keys must
/// reach a field as typed: with an input method current, as Pinyin, a key
/// starts a composition instead, and the text arrives later, if at all.
/// The source it replaced, for [`restore_input_source`]; None when a
/// layout was already current.
pub fn plain_keyboard() -> Option<String> {
    let source = probe(&["source"]).ok()?.trim().to_string();
    if source.starts_with("com.apple.keylayout.") {
        return None;
    }
    let picked = ["com.apple.keylayout.ABC", "com.apple.keylayout.US"]
        .iter()
        .any(|layout| {
            hid(&["source", layout]).is_ok()
                && probe(&["source"]).is_ok_and(|now| now.trim() == *layout)
        });
    if !picked {
        crate::e2e_println!("note: no plain keyboard layout to select; {source} stays current");
    }
    Some(source)
}

/// Put back the input source [`plain_keyboard`] replaced, also in a run
/// `E2E_ABORT_ON_INPUT` stopped, where [`hid`] posts nothing.
pub fn restore_input_source(source: Option<String>) {
    if let Some(source) = source
        && probe(&["source"]).is_ok_and(|now| now.trim() != source)
    {
        tool("hid")
            .and_then(|hid| sh(hid, &["source", &source]))
            .ok();
    }
}

/// The sign `run` shows on every real screen (`tools/overlay.swift`): a
/// badge in the bottom-right corner while the script prepares, a count
/// from 3 in the middle with the script's name before it acts, then the
/// badge again with the current step and check counts, then the
/// result when the script ends, whatever the result: a
/// skip, an error and a panic too. One per process, however many
/// threads the script runs. `E2E_NO_SIGN=1` turns it off.
struct Sign {
    child: std::process::Child,
    acks: std::io::BufReader<std::process::ChildStdout>,
    hidden: usize,
}

static SIGN: parking_lot::Mutex<Option<Sign>> = parking_lot::Mutex::new(None);

fn sign() -> parking_lot::MutexGuard<'static, Option<Sign>> {
    SIGN.lock()
}

impl Sign {
    fn say(&mut self, line: &str) {
        use std::io::Write;
        if let Some(stdin) = self.child.stdin.as_mut() {
            writeln!(stdin, "{line}").ok();
        }
    }
}

/// The running script's name, its binary's.
pub(crate) fn script_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "e2e".into())
}

/// Set once `run` has started the body: only then does an action count
/// down first.
pub(crate) static RUNNING: AtomicBool = AtomicBool::new(false);
static COUNTDOWN: std::sync::Once = std::sync::Once::new();

/// Count down from 3 on the sign, once per run, and return once the count
/// is over. A script calls it after its setup, right before its first step
/// that needs hands off. A script that doesn't call it counts down at its
/// first real input, `create_display`, `launch_app` or debugShow. Later calls return at
/// once; other threads wait for the count to end. Outside `run`, nothing.
pub fn countdown() {
    if !RUNNING.load(Ordering::SeqCst) {
        return;
    }
    COUNTDOWN.call_once(|| start_sign(&script_name()));
}

/// Count down first when a tool or control method is one that acts.
pub(crate) fn countdown_before(method: &str) {
    // debugShow puts a surface on the user's screen.
    const ACTS: &[&str] = &[
        "create_display",
        "createDisplay",
        "launch_app",
        "launchApp",
        "debugShow",
    ];
    if ACTS.contains(&method) {
        countdown();
    }
}

/// Count down from 3 and return once the count is over, the sign shrunk to
/// its badge, for a script that needs the user's hands off or asks them to
/// act. Any other script stays on Agent Displays: its badge only says it
/// runs, with no count and no watch for the user's input. A sign that can't
/// start leaves the script to run without.
fn start_sign(name: &str) {
    let acts = manifest::user_acts(name);
    if !counts_down() {
        sign_step("Testing in the background", "正在后台测试，可以继续操作");
        return;
    }
    if !open_sign() {
        return;
    }
    let Some(mut sign) = sign().take() else {
        return;
    };
    let instruction =
        acts.unwrap_or_else(|| t("Leave the mouse and keyboard idle", "请勿操作鼠标和键盘"));
    sign.say(&format!("count 3 {name}\t{instruction}"));
    sleep_ms(3000);
    let status = if acts.is_some() {
        t("Test in progress", "测试进行中")
    } else {
        t(
            "Testing. Leave the Mac idle.",
            "测试中，请暂时不要操作 Mac。",
        )
    };
    sign.say(&format!("badge {name}\t{status}"));
    *self::sign() = Some(sign);
    // The user's input is what the script asked for.
    if acts.is_none() {
        watch_for_you();
    }
}

/// Start the sign's process, once: the wait for the user shows on it too.
/// False when there is none.
pub(crate) fn open_sign() -> bool {
    if env_is("E2E_NO_SIGN", "1") {
        return false;
    }
    if sign().is_some() {
        return true;
    }
    let started = tool("overlay").and_then(|overlay| {
        Ok(command(overlay)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?)
    });
    let mut child = match started {
        Ok(child) => child,
        Err(e) => {
            crate::e2e_println!("no sign: {e:#}");
            return false;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        return false;
    };
    let mut sign = Sign {
        child,
        acks: std::io::BufReader::new(stdout),
        hidden: 0,
    };
    {
        use std::io::BufRead;
        let mut ready = String::new();
        sign.acks.read_line(&mut ready).ok();
        LANGUAGE.get_or_init(|| select_language(ready.trim().strip_prefix("ready ").unwrap_or("")));
    }
    sign.say(&format!(
        "badge {}\t{}",
        script_name(),
        t("Preparing the test", "正在准备测试")
    ));
    *self::sign() = Some(sign);
    true
}

/// When the user was asked to start this script, in ms: `run` and `suite`
/// pass it to the process that acts.
pub const ASKED_AT: &str = "E2E_ASKED_AT";

/// Whether the script may start: `E2E_NOW=1`, or the user was asked within
/// the last minute. A script that waited
/// longer since, as for a display to close, asks again.
pub(crate) fn asked() -> bool {
    env_is("E2E_NOW", "1")
        || std::env::var(ASKED_AT)
            .ok()
            .and_then(|at| at.parse::<u128>().ok())
            .is_some_and(|at| now_ms().abs_diff(at) < 60_000)
}

/// Ask on the user's screen to start `scripts`, which need their Mac for
/// about `secs`, and return once they click Start or leave the Mac unused for
/// 60 s. The card's snooze buttons take it away and bring it back later.
/// `E2E_NOW=1` starts without asking. False when the card can't show.
pub fn ask_to_start(scripts: &[&str], secs: Option<u64>) -> bool {
    use std::io::BufRead;
    if env_is("E2E_NOW", "1") {
        return true;
    }
    if !open_sign() {
        return false;
    }
    let Some(mut sign) = sign().take() else {
        return false;
    };
    let n = scripts.len();
    let what = match scripts {
        [one] => (*one).to_string(),
        _ => language()
            .t(&format!("{n} scripts"), &format!("{n} 个脚本"))
            .to_string(),
    };
    let needs = manifest::user_acts(&script_name())
        .unwrap_or_else(|| t("Uses your mouse and keyboard", "会使用你的鼠标和键盘"));
    let time = secs.map_or_else(String::new, |s| {
        let min = s.div_ceil(60).max(1);
        language()
            .t(&format!(", about {min} min"), &format!("，约 {min} 分钟"))
            .to_string()
    });
    sign.say(&format!(
        "ask {}\t{what}\t{needs}{time}\t{}\t{}\t{}",
        t("Ready to test", "测试已准备好"),
        t("Start", "开始"),
        t("In 10 min", "10 分钟后"),
        t("In 1 hour", "1 小时后"),
    ));
    crate::e2e_println!(
        "waiting: starts when you click Start on the card, or leave the Mac unused for 60 s"
    );
    let mut answer = String::new();
    let started = sign.acks.read_line(&mut answer).is_ok() && answer.trim() == "start";
    *self::sign() = Some(sign);
    started
}

/// Take the sign off the screen: each script `suite` starts shows its own.
pub fn close_sign() {
    if let Some(mut sign) = sign().take() {
        drop(sign.child.stdin.take());
        sign.child.wait().ok();
    }
}

/// When the user first used the Mac during the run, in seconds into it.
pub(super) static YOU_ACTED: parking_lot::Mutex<Option<u64>> = parking_lot::Mutex::new(None);

/// The watcher's stdin, open while the script's checks run.
static WATCHING: parking_lot::Mutex<Option<ChildStdin>> = parking_lot::Mutex::new(None);

/// With `E2E_ABORT_ON_INPUT=1`, a run the user touched stops acting: from
/// then on every action, new display and real input of the script fails,
/// so it ends through its usual cleanup. Reads, ends and closes still go.
pub fn stop_if_you_acted(what: &str) -> Result<()> {
    const ACTS: &[&str] = &[
        "click",
        "mouseDown",
        "mouseUp",
        "move",
        "drag",
        "scroll",
        "type",
        "key",
        "holdKey",
        "elementAction",
        "launchApp",
        "placeWindow",
        "createDisplay",
        "computer",
        "act_on_element",
        "launch_app",
        "place_window",
        "create_display",
        "hid",
    ];
    if !env_is("E2E_ABORT_ON_INPUT", "1") || !ACTS.contains(&what) {
        return Ok(());
    }
    match *YOU_ACTED.lock() {
        Some(at) => {
            anyhow::bail!("stopped: you used the Mac {at} s into the run, so {what} wasn't sent")
        }
        None => Ok(()),
    }
}

/// Watch for the user's mouse and keyboard while the script runs. A run
/// they touched may fail for that alone: the sign and the result say so.
/// The watcher ends when `WATCHING` closes: at the result, or as this
/// process dies.
fn watch_for_you() {
    let started = Instant::now();
    let watcher = tool("probe").and_then(|probe| {
        Ok(command(probe)
            .arg("touched")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?)
    });
    let Ok(mut watcher) = watcher else {
        crate::e2e_println!("     your input isn't watched: probe didn't start");
        return;
    };
    *WATCHING.lock() = watcher.stdin.take();
    std::thread::spawn(move || {
        let mut said = String::new();
        if let Some(mut out) = watcher.stdout.take() {
            out.read_to_string(&mut said).ok();
        }
        if watcher.wait().is_ok_and(|status| !status.success()) {
            crate::e2e_println!("     your input isn't watched: no event tap");
            return;
        }
        if said.is_empty() {
            return;
        }
        let at = started.elapsed().as_secs();
        *YOU_ACTED.lock() = Some(at);
        crate::e2e_println!(
            "     you used the mouse or keyboard {at} s into the run ({}); results may be off",
            said.trim()
        );
        sign_step(
            "Mac in use. Results may be affected.",
            "检测到操作，结果可能受影响。",
        );
    });
}

/// What the script does now, on the sign's badge.
pub fn sign_step(en: &str, zh: &str) {
    sign_status(language().t(en, zh));
}

pub(crate) fn sign_checks(passed: isize, failures: isize) {
    if let Some(sign) = sign().as_mut() {
        sign.say(&format!("checks {passed} {failures}"));
    }
}

fn sign_status(text: &str) {
    if let Some(sign) = sign().as_mut() {
        sign.say(&format!("step {}", text.replace('\n', " ")));
    }
}

pub(crate) fn send_guide(message: &str) {
    if let Some(sign) = sign().as_mut() {
        sign.say(message);
    }
}

/// How a script ended, as the sign shows it.
#[derive(Clone, Copy)]
pub(crate) enum Outcome<'a> {
    Passed,
    Failed,
    Skipped(&'a str),
}

/// The sign shows the result and goes a few seconds later, by itself.
pub(crate) fn finish_sign(outcome: Outcome) {
    WATCHING.lock().take();
    let Some(mut sign) = sign().take() else {
        return;
    };
    let name = script_name();
    let (kind, title, detail) = match outcome {
        Outcome::Passed => {
            let n = PASSES.load(Ordering::SeqCst);
            (
                "pass",
                t("All checks passed", "测试通过"),
                format!("{name} · {n} {}", t("checks", "项检查")),
            )
        }
        Outcome::Failed => {
            let first = FIRST_FAILURE.lock().clone().unwrap_or_default();
            (
                "fail",
                t("Test failed", "测试失败"),
                format!("{name} · {first}"),
            )
        }
        Outcome::Skipped(reason) => (
            "skip",
            t("Test skipped", "已跳过测试"),
            format!("{name} · {reason}"),
        ),
    };
    let release = t("You can use your Mac again.", "现在可以使用 Mac 了。");
    let phone_release = t(
        "You can use your iPhone and Mac again. No further cable changes are needed.",
        "现在可以使用手机和 Mac 了，无需再拔插。",
    );
    let detail = detail.replace(['\n', '\t', '\r'], " ");
    sign.say(&format!(
        "done {kind} {title}\t{detail}\t{release}\t{phone_release}"
    ));
    drop(sign.child.stdin.take());
}

/// The sign stays off the screen while this lives, so a capture of the
/// main screen doesn't show it.
pub struct SignHidden(());

pub fn hide_sign() -> SignHidden {
    if let Some(sign) = sign().as_mut() {
        sign.hidden += 1;
        if sign.hidden == 1 {
            use std::io::BufRead;
            sign.say("hide");
            // The overlay answers once WindowServer stops listing it.
            let mut ack = String::new();
            sign.acks.read_line(&mut ack).ok();
        }
    }
    SignHidden(())
}

impl Drop for SignHidden {
    fn drop(&mut self) {
        if let Some(sign) = sign().as_mut() {
            sign.hidden = sign.hidden.saturating_sub(1);
            if sign.hidden == 0 {
                sign.say("show");
            }
        }
    }
}

/// Real pointer and key input; `hover` with a region captures it, without
/// the sign.
pub fn hid(args: &[&str]) -> Result<String> {
    countdown();
    stop_if_you_acted("hid")?;
    let _hidden = (args.first() == Some(&"hover") && args.len() > 3).then(hide_sign);
    sh(tool("hid")?, args)
}

/// Click a painted Help Card button in the test app through real HID input.
/// Leave the pointer there: moving it back would revoke an Input Grant.
/// The caller restores the pointer after the grant ends.
pub fn click_card_button(control: &Control, pid: u32, button: &str) -> Result<(f64, f64)> {
    let card = card_of(pid, 320.0).context("no test card; refusing to click")?;
    let painted = control.call("debugCard", json!({}))?;
    let b = &painted["buttons"][button];
    let rect: Vec<f64> = (0..4).filter_map(|i| b[i].as_f64()).collect();
    anyhow::ensure!(
        rect.len() == 4
            && rect[0] >= 0.0
            && rect[1] >= 0.0
            && rect[2] > 0.0
            && rect[3] > 0.0
            && rect[0] + rect[2] <= card.width + 0.5
            && rect[1] + rect[3] <= card.height + 0.5,
        "invalid {button} bounds: {painted}"
    );
    let x = card.x + rect[0] + rect[2] / 2.0;
    let y = card.y + rect[1] + rect[3] / 2.0;
    crate::e2e_println!(
        "     actual HID click {button} at ({x}, {y}), card {} bounds {b}",
        card.id
    );
    hid(&["click", &x.to_string(), &y.to_string(), "--stay"])?;
    Ok((x, y))
}

/// Wait for `ready`, which says what it still waits for. The sign shows
/// that meanwhile.
fn wait_until(limit: Duration, mut ready: impl FnMut() -> Option<&'static str>) -> bool {
    let start = Instant::now();
    let mut shown = None;
    while start.elapsed() < limit {
        let Some(waiting) = ready() else {
            return true;
        };
        if shown != Some(waiting) {
            crate::e2e_println!("waiting: {waiting}");
            if open_sign() {
                sign_status(waiting);
            }
            shown = Some(waiting);
        }
        sleep_ms(500);
    }
    false
}

/// Whether the running script needs the user's hands off or asks them to
/// act: only then does it ask to start and count down.
pub(crate) fn counts_down() -> bool {
    let name = script_name();
    manifest::hands_off(&name) || manifest::user_acts(&name).is_some()
}

fn lock_hint() -> &'static str {
    t("Unlock your Mac to continue", "请解锁 Mac 以继续")
}

/// Wait until the user has no Agent Display open (restarting the app ends
/// every display) and the screen is unlocked. `E2E_NOW=1` skips the wait.
pub fn wait_for_quiet() -> bool {
    if env_is("E2E_NOW", "1") {
        return true;
    }
    wait_until(Duration::from_secs(3600), || {
        if locked() {
            Some(lock_hint())
        } else {
            (!probe(&["displays"]).is_ok_and(|s| s == "0")).then(|| {
                t(
                    "Close Agent Displays before restarting",
                    "请先关闭 Agent Display 再重启",
                )
            })
        }
    })
}

/// Wait until the screen is unlocked.
pub fn wait_for_unlocked() -> bool {
    wait_until(Duration::from_secs(3600), || {
        locked().then_some(lock_hint())
    })
}

/// tools/keyholder.swift as the user's front app on their screen, its
/// field's text reported (ADR 0025's scripts): keys the armed hold held
/// for the user land there.
pub struct Holder {
    child: std::process::Child,
    printed: std::sync::Arc<parking_lot::Mutex<String>>,
}

impl Holder {
    /// Start it for `seconds`; it takes the front and its field the
    /// keyboard.
    pub fn start(seconds: u32) -> Result<Self> {
        use std::io::Read;
        let mut child = command(tool("keyholder")?)
            .arg(seconds.to_string())
            .env("KEYHOLDER_TEXT", "1")
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdout = child.stdout.take().context("keyholder's stdout")?;
        let printed = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
        let sink = printed.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while let Ok(n) = stdout.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        Ok(Self { child, printed })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Everything it printed: key changes and each text, in order.
    pub fn printed(&self) -> String {
        self.printed.lock().clone()
    }

    /// The field's text now.
    pub fn text(&self) -> String {
        let printed = self.printed.lock().clone();
        printed
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("text "))
            .unwrap_or_default()
            .to_string()
    }

    /// Bring it to the front again.
    pub fn activate(&self) {
        probe(&["activate", &self.pid().to_string()]).ok();
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

/// What `f` gives, and what `watch` saw beside it. `watch` ends once its flag
/// is set, which is as soon as `f` returns or panics.
pub fn beside<W: Send, R>(
    watch: impl FnOnce(&AtomicBool) -> W + Send,
    f: impl FnOnce() -> R,
) -> (R, W) {
    struct Ends<'a>(&'a AtomicBool);
    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watching = scope.spawn(|| watch(&over));
        let ends = Ends(&over);
        let result = f();
        drop(ends);
        match watching.join() {
            Ok(seen) => (result, seen),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// The Red Glow's states and the mode that opened the Input Grant
/// (`debugAutonomy`'s `grant`), as a second connection reads them every
/// 30 ms until `stop` is set. An error when any read failed: a grant could
/// have come and gone in it.
pub fn watch_glow(stop: &AtomicBool) -> Result<(Vec<String>, Vec<String>)> {
    let mut glow = Vec::new();
    let mut opened = Vec::new();
    let control = Control::connect()?;
    loop {
        let read = control.call("debugGlow", serde_json::json!({ "alpha": false }))?;
        let state = read["state"].as_str().context("the glow's state")?;
        if glow.last().map(String::as_str) != Some(state) {
            glow.push(state.to_string());
        }
        let read = control.call("debugAutonomy", serde_json::json!({}))?;
        if let Some(by) = read["grant"].as_str()
            && opened.last().map(String::as_str) != Some(by)
        {
            opened.push(by.to_string());
        }
        if stop.load(Ordering::Relaxed) {
            return Ok((glow, opened));
        }
        sleep_ms(30);
    }
}

/// Wait up to `ms` for the Red Glow to read `state`.
pub fn wait_glow(control: &Control, state: &str, ms: u64) -> bool {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        if control
            .call("debugGlow", serde_json::json!({ "alpha": false }))
            .is_ok_and(|g| g["state"] == state)
        {
            return true;
        }
        sleep_ms(15);
    }
    false
}

/// Whether the user's hands are At Rest to the e2e instance now.
pub fn at_rest(control: &Control) -> bool {
    control
        .call("debugAutonomy", serde_json::json!({}))
        .is_ok_and(|s| s["tracker"]["hands"]["atRest"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn until(over: &AtomicBool) -> bool {
        let began = Instant::now();
        while !over.load(Ordering::Relaxed) && began.elapsed() < Duration::from_secs(20) {
            sleep_ms(5);
        }
        over.load(Ordering::Relaxed)
    }

    #[test]
    fn a_watch_ends_however_the_work_beside_it_does() {
        let (done, ended) = beside(until, || Ok::<_, &str>(1));
        assert_eq!((done, ended), (Ok(1), true));
        let (failed, ended) = beside(until, || {
            Err::<(), _>("withdraw failed")?;
            Ok::<_, &str>(())
        });
        assert_eq!((failed, ended), (Err("withdraw failed"), true));

        let ended = AtomicBool::new(false);
        let watch = |over: &AtomicBool| ended.store(until(over), Ordering::Relaxed);
        let panics = std::panic::AssertUnwindSafe(|| beside(watch, || panic!("mid-check")));
        assert!(std::panic::catch_unwind(panics).is_err());
        assert!(ended.load(Ordering::Relaxed));
    }
}
