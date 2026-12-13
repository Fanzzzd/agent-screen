use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::{
    Control, Value, capture, check, cut, instance, json, probe, profile_pids, quit_profile,
    sh_lenient, sleep_ms, stop_test_app, windows_of,
};

pub use crate::agentbrowser_server::{Log, serve};
use crate::agentbrowser_server::{mark, seen_within, since};

const KEY: &str = "agentbrowser";
const TOKEN: &str = "abq3m";

pub struct Browser {
    /// The name `launch_app` takes.
    pub app: &'static str,
    /// The main process's name, for pgrep.
    pub process: &'static str,
    pub bundle_id: &'static str,
}

pub fn browser() -> Browser {
    match std::env::var("E2E_BROWSER").as_deref() {
        Ok("Dia") => Browser {
            app: "Dia",
            process: "Dia",
            bundle_id: "company.thebrowser.dia",
        },
        _ => Browser {
            app: "Google Chrome",
            process: "Google Chrome",
            bundle_id: "com.google.Chrome",
        },
    }
}

pub fn pids(process: &str) -> Vec<u32> {
    sh_lenient("/usr/bin/pgrep", &["-x", process])
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn front_pid() -> Option<u32> {
    probe(&["frontpid"]).ok()?.trim().parse().ok()
}

/// The test instance's profile for the agents' instance (ADR 0022).
pub fn agents_profile(bundle_id: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    Path::new(&home)
        .join("Library/Application Support/Agent Screen")
        .join(format!(
            "Browser Profiles ({})",
            instance().unwrap_or_default()
        ))
        .join(bundle_id)
}

/// A display's global bounds: x, y, width, height.
fn bounds(id: u64) -> Result<[f64; 4]> {
    let said = probe(&["bounds", &id.to_string()])?;
    let v: Vec<f64> = said
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .collect();
    v.try_into()
        .map_err(|_| anyhow::anyhow!("no bounds in {said:?}"))
}

/// Watches every new process of the browser, sampling its windows, and
/// keeps those that showed outside the display.
struct Watcher {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watcher {
    fn start(process: &'static str, before: Vec<u32>, display: [f64; 4]) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (stopped, found) = (stop.clone(), seen.clone());
        let thread = std::thread::spawn(move || {
            let [x, y, w, h] = display;
            while !stopped.load(Ordering::SeqCst) {
                for pid in pids(process).into_iter().filter(|p| !before.contains(p)) {
                    for f in windows_of(pid) {
                        let inside = f.x >= x - 1.0
                            && f.y >= y - 1.0
                            && f.x + f.width <= x + w + 1.0
                            && f.y + f.height <= y + h + 1.0;
                        if f.layer == 0 && !inside {
                            found
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(format!(
                                    "pid {pid} window {} at {},{} {}x{}",
                                    f.id, f.x, f.y, f.width, f.height
                                ));
                        }
                    }
                }
                sleep_ms(20);
            }
        });
        Self {
            stop,
            seen,
            thread: Some(thread),
        }
    }

    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        seen.dedup();
        seen
    }
}

fn element(tree: &str, label: &str) -> Result<(i64, i64)> {
    let line = tree
        .lines()
        .find(|l| l.contains(&format!("\"{label}\"")))
        .with_context(|| format!("no {label} in the tree:\n{}", cut(tree, 2000)))?;
    let at = line
        .split(" at (")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .with_context(|| format!("no position in {line}"))?;
    let (x, y) = at.split_once(',').context("x,y")?;
    Ok((x.trim().parse()?, y.trim().parse()?))
}

fn said(reply: &Result<Value>) -> String {
    match reply {
        Ok(v) => v.to_string(),
        Err(e) => format!("error: {e}"),
    }
}

/// Posted: the answer names no accessibility route.
fn posted(reply: &Result<Value>) -> bool {
    reply
        .as_ref()
        .is_ok_and(|v| v.get("route").is_none_or(|r| r != "accessibility"))
}

/// Where a link from another app goes: `open -g -b` asks LaunchServices,
/// as a link clicked in another app does, without activating anything.
/// Only with the stand-in, never your Dia. `n` names the link in the log;
/// the answer is "agents" when it carried the agents' profile's cookie,
/// "user" when it reached the stand-in.
fn link(b: &Browser, port: u16, log: &Log, n: u32) -> Option<String> {
    let from = mark(log);
    sh_lenient(
        "/usr/bin/open",
        &[
            "-g",
            "-b",
            b.bundle_id,
            &format!("http://127.0.0.1:{port}/link?n={n}"),
        ],
    );
    let prefix = format!("link {n} ");
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if let Some(e) = since(log, from)
            .into_iter()
            .find(|e| e.starts_with(&prefix))
        {
            return Some(e[prefix.len()..].to_string());
        }
        sleep_ms(100);
    }
    None
}

/// The user's front app, sampled every 50 ms through every launch: a new
/// window of the agents' instance must never make it front, not even for a
/// moment. Each time another app was front, from when to when, in ms since
/// the watch began.
/// Another front app, from when to when, in ms.
type Fronts = Arc<Mutex<Vec<(Option<u32>, u128, u128)>>>;

struct FrontWatch {
    stop: Arc<AtomicBool>,
    seen: Fronts,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FrontWatch {
    fn start(front: Option<u32>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let seen: Fronts = Arc::default();
        let (stopped, found) = (stop.clone(), seen.clone());
        let thread = std::thread::spawn(move || {
            let began = Instant::now();
            let mut last = front;
            while !stopped.load(Ordering::SeqCst) {
                let now = front_pid();
                let at = began.elapsed().as_millis();
                let mut v = found
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if now != front {
                    match v.last_mut() {
                        Some((pid, _, until)) if *pid == now && last == now => *until = at,
                        _ => v.push((now, at, at)),
                    }
                }
                last = now;
                drop(v);
                sleep_ms(50);
            }
        });
        Self {
            stop,
            seen,
            thread: Some(thread),
        }
    }

    /// The other front apps it saw, in order.
    fn finish(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|(pid, from, until)| format!("{pid:?} from {from} to {until} ms"))
            .collect()
    }
}

/// What Agent Screen would do if the agents' instance came to the front by
/// another app (ADR 0022), asked without doing it, so the user's own
/// browser never starts here. With no input of the user's, it only gives
/// the front back. Right after a key press to the Dock, the user meant to
/// open the browser: once the stand-in for theirs has quit, Agent Screen
/// starts theirs.
fn activated(control: &Control, pid: u32, stand_in: bool) {
    let decision = |control: &Control| {
        control
            .call("debugAgentsActivated", json!({ "pid": pid }))
            .map(|v| v["decision"].as_str().unwrap_or("").to_string())
            .unwrap_or_else(|e| format!("{e:#}"))
    };
    let alone = decision(control);
    check(
        "the agents' instance coming to the front by itself only gets the front given back",
        alone == "GiveBack",
        alone,
    );
    let dock: Option<i64> = sh_lenient("/usr/bin/pgrep", &["-x", "Dock"])
        .lines()
        .next()
        .and_then(|p| p.trim().parse().ok());
    let Some(dock) = dock else {
        check("the Dock runs", false, "no Dock pid");
        return;
    };
    control.call("debugUserKey", json!({ "pid": dock })).ok();
    let opened = decision(control);
    // With the user's own browser running, theirs already has the launch.
    let expected = if stand_in {
        "GiveBackAndStartUsers"
    } else {
        "GiveBack"
    };
    check(
        "the agents' instance coming to the front right after the user used the Dock starts the user's own browser",
        opened == expected,
        format!("{opened}, expected {expected}"),
    );
}

/// With only the agents' instance running, a link from another app reaches
/// it; Agent Screen closes its page there and opens it in the user's own
/// browser, here a headless stand-in on the stand-in's profile (#235).
fn forwarded(control: &Control, b: &Browser, port: u16, log: &Log, pid: u32) {
    // The agent's last launch_app counts as driving the instance for 3 s
    // (`ACTION_WINDOW`): a page that opens then is the agent's and stays.
    sleep_ms(3500);
    let open = |n: u32| {
        sh_lenient(
            "/usr/bin/open",
            &[
                "-g",
                "-b",
                b.bundle_id,
                &format!("http://127.0.0.1:{port}/link?n={n}"),
            ],
        )
    };
    let reached = |from: usize, n: u32, until: &str| {
        let prefix = format!("link {n} ");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut reached = Vec::new();
        while Instant::now() < deadline && !reached.iter().any(|r| r == until) {
            reached = since(log, from)
                .into_iter()
                .filter(|e| e.starts_with(&prefix))
                .collect();
            sleep_ms(100);
        }
        sleep_ms(1000);
        reached
    };
    let pages = || -> Vec<String> {
        control
            .call(
                "debugDevtools",
                json!({ "pid": pid, "method": "Target.getTargets" }),
            )
            .ok()
            .and_then(|v| {
                v["result"]["targetInfos"].as_array().map(|t| {
                    t.iter()
                        .filter(|t| t["type"] == "page")
                        .filter_map(|t| t["url"].as_str().map(String::from))
                        .collect()
                })
            })
            .unwrap_or_default()
    };

    // No input of the user's: as an agent's `open <url>` from its shell, or
    // a native app on its display opening a sign-in page.
    let from = mark(log);
    open(4);
    let alone = reached(from, 4, "link 4 agents");
    let pages_now = pages();
    check(
        "a page that opens in the agents' instance with no input of the user's stays there",
        alone.iter().any(|r| r == "link 4 agents")
            && !alone.iter().any(|r| r == "link 4 user")
            && pages_now.iter().any(|u| u.contains("/link?n=4")),
        format!("reached {alone:?}, agents' pages {pages_now:?}"),
    );

    // The user clicks a link in another app: a click the global monitor
    // records, here a key press to the Dock.
    let dock: Option<i64> = sh_lenient("/usr/bin/pgrep", &["-x", "Dock"])
        .lines()
        .next()
        .and_then(|p| p.trim().parse().ok());
    let from = mark(log);
    control.call("debugUserKey", json!({ "pid": dock })).ok();
    open(3);
    let reached = reached(from, 3, "link 3 user");
    let pages = pages();
    let stays = pages.iter().any(|u| u.contains("/link?n=3"));
    check(
        "with only the agents' instance running, a link the user follows in another app opens in the user's browser and no page of it stays in the agents' instance",
        reached.iter().any(|r| r == "link 3 user") && !stays,
        format!("reached {reached:?}, agents' pages {pages:?}"),
    );
}

#[expect(clippy::too_many_lines, reason = "one linear scenario")]
pub fn test(
    b: &Browser,
    stand_in: bool,
    port: u16,
    log: &Log,
    profile: &Path,
    user_profile: &Path,
) -> Result<()> {
    let control = Control::connect()?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Agent browser", "width": 1280, "height": 800 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    let agents = std::cell::Cell::new(None::<u32>);
    let result = (|| -> Result<()> {
        let display = bounds(id)?;
        if stand_in {
            // Stands in for the user's own Chrome.
            std::fs::remove_dir_all(user_profile).ok();
            control.call(
                "launchApp",
                json!({ "sessionKey": KEY, "displayId": id, "app": b.app, "arguments": [
                    format!("--user-data-dir={}", user_profile.display()),
                    "--no-first-run", "--no-default-browser-check",
                ] }),
            )?;
            sleep_ms(1000);
        }
        let before = pids(b.process);
        let front = front_pid();
        crate::e2e_println!("{} before: {before:?}, front pid {front:?}", b.process);
        if stand_in {
            // LaunchServices hands a link to the running instance whatever
            // its profile: the reason the agents' instance must not outlive
            // its displays.
            let reached = link(b, port, log, 1);
            check(
                "with one instance running, on its own profile, a link from another app reaches it",
                reached.as_deref() == Some("user") && pids(b.process) == before,
                format!("{reached:?}, pids {before:?} -> {:?}", pids(b.process)),
            );
        }
        let watcher = Watcher::start(b.process, before.clone(), display);
        let fronts = FrontWatch::start(front);
        let from = mark(log);
        let url = format!("http://127.0.0.1:{port}/agent");
        // The user's own windows, which must stay as they are.
        let theirs = |pids: &[u32]| -> Vec<u64> {
            let mut ids: Vec<u64> = pids
                .iter()
                .flat_map(|&p| windows_of(p))
                .filter(|f| f.layer == 0)
                .map(|f| f.id)
                .collect();
            ids.sort_unstable();
            ids
        };
        let user_windows = theirs(&before);
        // Your Dia gets no URL: should Dia hand a refused start's command
        // line to yours, it would open there. The page opens through the
        // agents' instance after.
        let launched = control.call(
            "launchApp",
            if stand_in {
                json!({ "sessionKey": KEY, "displayId": id, "app": b.app, "open": url })
            } else {
                json!({ "sessionKey": KEY, "displayId": id, "app": b.app })
            },
        )?;
        let first = launched["window"]["windowId"]
            .as_u64()
            .with_context(|| format!("no window: {launched}"))?;
        let after = pids(b.process);
        let new: Vec<u32> = after
            .iter()
            .copied()
            .filter(|p| !before.contains(p))
            .collect();
        agents.set(new.first().copied());
        let args = new
            .first()
            .map(|p| sh_lenient("/bin/ps", &["-o", "args=", "-p", &p.to_string()]))
            .unwrap_or_default();
        check(
            "launch_app started one new process, on the agents' profile, with the pipe",
            new.len() == 1
                && args.contains(&format!("--user-data-dir={}", profile.display()))
                && args.contains("--remote-debugging-pipe"),
            format!("new {new:?}: {}", cut(&args, 400)),
        );
        check(
            "the user's browser processes still run",
            before.iter().all(|p| after.contains(p)),
            format!("before {before:?}, after {after:?}"),
        );
        check(
            "launch_app answers with the agents' window, not shared",
            launched.get("shared").is_none(),
            cut(&launched.to_string(), 400),
        );
        let window = if stand_in {
            first
        } else {
            let paged = control.call(
                "launchApp",
                json!({ "sessionKey": KEY, "displayId": id, "app": b.app, "open": url }),
            )?;
            let window = paged["window"]["windowId"]
                .as_u64()
                .with_context(|| format!("no window: {paged}"))?;
            let frames = new.first().map(|&p| windows_of(p)).unwrap_or_default();
            // Dia may put the page in its open window as a tab.
            check(
                "a second launch_app opens the page in the same agents' instance, on the display",
                pids(b.process) == after && frames.iter().any(|f| f.id == window),
                format!(
                    "{} window | {} | its windows {frames:?}",
                    if window == first { "the same" } else { "a new" },
                    cut(&paged.to_string(), 400)
                ),
            );
            window
        };
        check(
            "the agent's page loaded",
            seen_within(log, from, "loaded", 15_000),
            format!("{:?}", since(log, from)),
        );
        check(
            "the user's front app didn't change",
            front_pid() == front,
            format!("{front:?} -> {:?}", front_pid()),
        );
        // For a look at what a fresh profile shows first, such as onboarding.
        if let Ok(file) = capture("agentbrowser-first", display) {
            crate::e2e_println!("the display after the first launch: {}", file.display());
        }

        let state = control.call(
            "windowState",
            json!({ "sessionKey": KEY, "displayId": id, "windowId": window }),
        )?;
        let tree = state["tree"].as_str().unwrap_or_default().to_string();
        let query = element(&tree, "agent query")?;
        let send = element(&tree, "agent send")?;
        let at = |(x, y): (i64, i64)| json!({ "sessionKey": KEY, "displayId": id, "x": x, "y": y });
        let clicked_at = mark(log);
        let clicked = control.call("click", at(query));
        check(
            "a click on the page's field is posted and focuses it",
            posted(&clicked) && seen_within(log, clicked_at, "focusin query", 3000),
            format!(
                "{} | page {:?}",
                cut(&said(&clicked), 400),
                since(log, clicked_at)
            ),
        );
        let typed = control.call(
            "type",
            json!({ "sessionKey": KEY, "displayId": id, "text": TOKEN }),
        );
        check(
            "typed text is posted and lands in the field",
            posted(&typed) && seen_within(log, clicked_at, &format!("value {TOKEN}"), 3000),
            format!(
                "{} | page {:?}",
                cut(&said(&typed), 400),
                since(log, clicked_at)
            ),
        );
        let sent_at = mark(log);
        let sent = control.call("click", at(send));
        check(
            "a click on the submit button is posted and submits the form",
            posted(&sent) && seen_within(log, sent_at, "submit", 3000),
            format!(
                "{} | page {:?}",
                cut(&said(&sent), 400),
                since(log, sent_at)
            ),
        );

        check(
            "the user's own windows are as they were",
            theirs(&before) == user_windows,
            format!("{user_windows:?} -> {:?}", theirs(&before)),
        );
        // Another session's launch, here on the same display: a new window
        // in the same instance.
        let again = control.call(
            "launchApp",
            json!({ "sessionKey": KEY, "displayId": id, "app": b.app }),
        );
        let second = again
            .as_ref()
            .ok()
            .and_then(|v| v["window"]["windowId"].as_u64());
        let still = pids(b.process);
        let frames = new.first().map(|&p| windows_of(p)).unwrap_or_default();
        check(
            "another launch_app opens a window, or a tab in the open one, in the same agents' instance",
            still.len() == after.len() && frames.iter().any(|f| second.is_some_and(|w| f.id == w)),
            format!(
                "{} | pids {still:?} | its windows {frames:?}",
                cut(&said(&again), 400)
            ),
        );
        let outside = watcher.finish();
        check(
            "no window of the agents' instance showed off the display",
            outside.is_empty(),
            format!("{outside:?}"),
        );
        let others = fronts.finish();
        check(
            "the user's front app stayed in front through every launch",
            others.is_empty(),
            format!("front {front:?}, then {others:?}"),
        );
        if let Ok(file) = capture("agentbrowser-second", display) {
            crate::e2e_println!("the display after the second launch: {}", file.display());
        }
        if stand_in {
            let reached = link(b, port, log, 2);
            check(
                "with the agents' instance beside the user's, a link from another app reaches the user's",
                reached.as_deref() == Some("user") && pids(b.process) == after,
                format!("{reached:?}, pids {after:?} -> {:?}", pids(b.process)),
            );
        }
        Ok(())
    })();
    // The stand-in goes before its display: a display that goes first hands
    // its windows to your screen.
    if stand_in {
        quit_profile(user_profile);
    }
    if result.is_ok()
        && let Some(pid) = agents.get()
    {
        activated(&control, pid, stand_in);
        if stand_in {
            forwarded(&control, b, port, log, pid);
            quit_profile(user_profile);
        }
    }
    control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    // Agent Screen closes the agents' windows through the pipe as it quits,
    // then quits the instance, so it never takes the user's Dock click or
    // links. The sighting watch fails the script if a window reached your
    // screen meanwhile.
    stop_test_app();
    // Chromium takes a moment to quit after Agent Screen asks.
    let mut left = profile_pids(profile);
    for _ in 0..50 {
        if left.is_empty() {
            break;
        }
        sleep_ms(100);
        left = profile_pids(profile);
    }
    check(
        "Agent Screen quit the agents' instance as it quit",
        left.is_empty(),
        format!("still running: {left:?}"),
    );
    result
}
