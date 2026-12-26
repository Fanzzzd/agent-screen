use super::NewPage;
use super::agents::{FORWARDED, forward_link, is_agents};
use crate::model::Rect;
use agent_screen_model::devtools as rules;
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// How long a starting app has to answer on its pipe before it counts as
/// one without.
const HELLO_WAIT: Duration = Duration::from_secs(30);

// MARK: The pipe

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Starting,
    Ready,
    Dead,
}

type Answer = Result<Value, String>;

pub(crate) struct Channel {
    pid: i32,
    /// The `--user-data-dir=` switch of an agents' browser instance.
    agents: OnceLock<String>,
    writer: Mutex<File>,
    /// The other end of the reader thread's pipe, for `KeptPipe`.
    reader: File,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::Sender<Answer>>>,
    /// Recent events, for `Input.dragIntercepted`.
    events: Mutex<VecDeque<Value>>,
    state: Mutex<State>,
    changed: Condvar,
    /// Target id to the session attached to it.
    sessions: Mutex<HashMap<String, String>>,
    /// The id of the `Target.setDiscoverTargets` call, then whether it
    /// answered: target events before it are the targets already there.
    discover_id: AtomicU64,
    discovering: AtomicBool,
    /// `Target.createTarget` calls in flight, and until when a page that
    /// appears is still taken for theirs.
    creating: AtomicUsize,
    created_until: Mutex<Option<Instant>>,
    /// Pages from outside with no address yet, since when (#235).
    addressless: Mutex<HashMap<String, Instant>>,
    /// Signaled as each new page is decided, for a wait on `addressless`.
    settled: Condvar,
}

fn channels() -> parking_lot::MutexGuard<'static, HashMap<i32, Arc<Channel>>> {
    static CHANNELS: std::sync::LazyLock<Mutex<HashMap<i32, Arc<Channel>>>> =
        std::sync::LazyLock::new(Default::default);
    CHANNELS.lock()
}

/// Whether Agent Screen holds a live pipe to `pid`.
pub(crate) fn has_pipe(pid: i32) -> bool {
    channels()
        .get(&pid)
        .is_some_and(|c| *c.state.lock() != State::Dead)
}

pub(super) fn note_agents(pid: i32, profile_argument: &str) {
    if let Some(c) = channels().get(&pid) {
        c.agents.get_or_init(|| profile_argument.to_string());
    }
}

/// Whether `pid` is an agents' browser instance whose pipe is open. The pipe
/// closes as the process ends, so this needs no look at the process table.
pub(crate) fn is_piped_agents(pid: i32) -> bool {
    channels()
        .get(&pid)
        .is_some_and(|c| c.agents.get().is_some() && *c.state.lock() != State::Dead)
}

/// The agents' browser instance on `profile` whose pipe is open, with the
/// switch that names its profile.
pub(crate) fn piped_agents(profile: &std::path::Path) -> Option<(i32, Vec<String>)> {
    channels()
        .values()
        .filter(|c| *c.state.lock() != State::Dead)
        .filter_map(|c| Some((c.pid, vec![c.agents.get()?.clone()])))
        .find(|(_, argv)| agent_screen_model::agent_browser::is_agents(argv, profile))
}

/// The app's pipe, once it answers on it; waits up to `wait` for a pipe
/// still starting.
pub(crate) fn channel(pid: i32, wait: Duration) -> Option<Arc<Channel>> {
    let channel = channels().get(&pid).cloned()?;
    let started = Instant::now();
    let mut state = channel.state.lock();
    while *state == State::Starting {
        let left = wait.checked_sub(started.elapsed())?;
        channel.changed.wait_for(&mut state, left);
    }
    (*state == State::Ready).then(|| channel.clone())
}

impl Channel {
    fn set_state(&self, state: State) {
        let mut s = self.state.lock();
        if *s != State::Dead {
            *s = state;
        }
        self.changed.notify_all();
    }

    fn read(&self, mut reader: File) {
        let mut buffer = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buffer.extend_from_slice(&chunk[..n]);
            for message in rules::take_messages(&mut buffer) {
                let Ok(message) = serde_json::from_slice::<Value>(&message) else {
                    continue;
                };
                self.take(message);
            }
        }
        tracing::debug!("devtools: pid {}'s pipe closed", self.pid);
        self.set_state(State::Dead);
        for (_, waiting) in self.pending.lock().drain() {
            // The caller gave up waiting when its receiver is gone.
            waiting
                .send(Err("the app closed its DevTools pipe".into()))
                .ok();
        }
        let mut all = channels();
        if all
            .get(&self.pid)
            .is_some_and(|c| std::ptr::eq(&raw const **c, self))
        {
            all.remove(&self.pid);
        }
    }

    fn take(&self, message: Value) {
        if let Some(id) = message["id"].as_u64() {
            if id == self.discover_id.load(Ordering::SeqCst) {
                self.discovering.store(true, Ordering::SeqCst);
            }
            let waiting = self.pending.lock().remove(&id);
            if let Some(waiting) = waiting {
                let answer = match message.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("error").to_string()),
                    None => Ok(message["result"].clone()),
                };
                // The caller gave up waiting when its receiver is gone.
                waiting.send(answer).ok();
            }
            return;
        }
        if message["method"] == "Target.detachedFromTarget"
            && let Some(session) = message["params"]["sessionId"].as_str()
        {
            self.sessions.lock().retain(|_, s| s != session);
        }
        if self.discovering.load(Ordering::SeqCst)
            && matches!(
                message["method"].as_str(),
                Some("Target.targetCreated" | "Target.targetInfoChanged")
            )
        {
            self.page_seen(
                &message["params"]["targetInfo"],
                message["method"] == "Target.targetCreated",
            );
        }
        let mut events = self.events.lock();
        events.push_back(message);
        while events.len() > 64 {
            events.pop_front();
        }
    }

    pub(super) fn send(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> mpsc::Receiver<Answer> {
        self.send_as(
            self.next_id.fetch_add(1, Ordering::SeqCst),
            method,
            params,
            session,
        )
    }

    fn send_as(
        &self,
        id: u64,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> mpsc::Receiver<Answer> {
        let (tx, rx) = mpsc::channel();
        let mut message = json!({ "id": id, "method": method });
        message["params"] = params;
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.pending.lock().insert(id, tx.clone());
        let mut bytes = serde_json::to_vec(&message).unwrap_or_default();
        bytes.push(0);
        let written = self.writer.lock().write_all(&bytes);
        if written.is_err() {
            self.pending.lock().remove(&id);
            // `rx` is returned below, so this cannot fail; a caller that
            // already dropped it no longer waits.
            tx.send(Err("the app's DevTools pipe is closed".into()))
                .ok();
        }
        rx
    }

    pub(super) fn call(&self, method: &str, params: Value, session: Option<&str>) -> Answer {
        // Input goes in the process's App Turn (ADR 0030).
        if method.starts_with("Input.")
            && !crate::mac::app_turn::take(self.pid, agent_screen_model::app_turn::What::Pointer)
        {
            return Err(
                "another Agent Session kept sending input to the app; nothing was sent".into(),
            );
        }
        self.send(method, params, session)
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| Err(format!("{method} got no answer")))
    }

    /// Open a new browser window showing `url`, at `frame` in global
    /// points, in the background. Chromium makes it there, so it never
    /// shows elsewhere first.
    pub(crate) fn new_window(&self, url: &str, frame: Rect) -> Result<NewPage, String> {
        let before = self.page_windows();
        self.creating.fetch_add(1, Ordering::SeqCst);
        let created = self.call(
            "Target.createTarget",
            json!({
                "url": url,
                "newWindow": true,
                "background": true,
                "left": crate::num::round_i64(frame.x),
                "top": crate::num::round_i64(frame.y),
                "width": crate::num::round_i64(frame.width),
                "height": crate::num::round_i64(frame.height),
            }),
            None,
        );
        // Its own target event may come just after the answer.
        *self.created_until.lock() = Some(Instant::now() + Duration::from_secs(1));
        self.creating.fetch_sub(1, Ordering::SeqCst);
        let Some(target) = created?["targetId"].as_str().map(String::from) else {
            return Ok(NewPage::Unknown);
        };
        let Some((id, bounds)) = self.window_of(&target) else {
            return Ok(NewPage::Unknown);
        };
        // Dia answers a new window with one of no size that never shows,
        // and keeps its pages in its own windows, which the pipe can't
        // open: the launch opens the page in its window on the display.
        if bounds.width == 0.0 && bounds.height == 0.0 {
            self.close_target(&target);
            tracing::info!(
                "devtools: pid {} gave window {id} no frame; the page goes into its open window",
                self.pid
            );
            return Ok(NewPage::Frameless);
        }
        let existed = before.contains(&id);
        tracing::info!(
            "devtools: pid {} opened target {target} in window {id} at {bounds:?}, which existed before: {existed}",
            self.pid
        );
        Ok(if existed {
            NewPage::Tab { target, bounds }
        } else {
            NewPage::Window { target }
        })
    }

    /// Load `url` in the visible page of the window on `display`, in global
    /// points, for a browser that gives its windows no frame (Dia): each
    /// page says whether it is visible and where its window is.
    pub(crate) fn navigate_visible_page(&self, display: Rect, url: &str) -> Result<(), String> {
        let targets = self.call("Target.getTargets", json!({}), None)?;
        let pages: Vec<String> = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["targetId"].as_str().map(String::from))
            .collect();
        let shown = pages
            .iter()
            .find_map(|target| {
                let session = self.session(target).ok()?;
                let seen = self
                    .call(
                        "Runtime.evaluate",
                        json!({
                            "expression": "[document.visibilityState, screenX + outerWidth / 2, screenY + outerHeight / 2]",
                            "returnByValue": true,
                        }),
                        Some(&session),
                    )
                    .ok()?;
                let v = &seen["result"]["value"];
                tracing::info!("devtools: pid {} page {target} says {v}", self.pid);
                let visible = v[0] == "visible";
                let mid = (v[1].as_f64()?, v[2].as_f64()?);
                (visible && display.contains(mid)).then_some(session)
            })
            .ok_or_else(|| format!("none of its {} pages is visible on this display", pages.len()))?;
        self.call("Page.navigate", json!({ "url": url }), Some(&shown))
            .map(|_| ())
    }

    /// A command for a test, in the page `target` when given.
    pub(crate) fn raw(&self, method: &str, params: Value, target: Option<&str>) -> Answer {
        let session = target.map(|t| self.session(t)).transpose()?;
        self.call(method, params, session.as_deref())
    }

    /// Wait until every page the browser reported so far is decided: one
    /// round trip takes in its earlier events, which come first on the
    /// pipe, then a page still without an address waits up to `LINK_SECS`.
    pub(super) fn settle(&self) {
        use agent_screen_model::agent_browser::LINK_SECS;
        if let Err(error) = self.call("Target.getTargets", json!({}), None) {
            tracing::debug!(
                "devtools: pid {}: listing targets failed: {error}",
                self.pid
            );
        }
        let mut waiting = self.addressless.lock();
        // Settled or timed out: either way the pages are as decided as they
        // will get.
        self.settled.wait_while_for(
            &mut waiting,
            |w| {
                w.retain(|_, at| at.elapsed() < Duration::from_secs(LINK_SECS));
                !w.is_empty()
            },
            Duration::from_secs(LINK_SECS),
        );
    }

    /// Report the browser's new pages, for links that reach the agents'
    /// instance (#235).
    pub(super) fn discover(&self) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.discover_id.store(id, Ordering::SeqCst);
        let rx = self.send_as(
            id,
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
            None,
        );
        if let Err(e) = rx
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|_| Err("no answer".into()))
        {
            tracing::warn!("devtools: pid {} reports no new pages: {e}", self.pid);
        }
    }

    /// A page target appeared (`created`) or changed: a link from outside
    /// goes to the user's own browser. Only a page that appeared since
    /// discovery counts; a change is followed only for one still waiting
    /// for its address. Runs on the reader thread, so it never waits on the
    /// pipe.
    fn page_seen(&self, info: &Value, created: bool) {
        use agent_screen_model::agent_browser::{LINK_SECS, NewPage, PageOrigin, new_page};
        if info["type"] != "page" || !is_agents(self.pid) {
            return;
        }
        let Some(target) = info["targetId"].as_str() else {
            return;
        };
        let url = info["url"].as_str().unwrap_or_default();
        let mut addressless = self.addressless.lock();
        addressless.retain(|_, at| at.elapsed() < Duration::from_secs(LINK_SECS));
        let origin = if created {
            PageOrigin {
                opener: info.get("openerId").is_some(),
                through_pipe: self.creating.load(Ordering::SeqCst) > 0
                    || self
                        .created_until
                        .lock()
                        .is_some_and(|until| Instant::now() < until),
                agent_acted: crate::mac::catch::agent_drove(self.pid),
                user_acted: crate::mac::catch::user_acted_within(Duration::from_secs(LINK_SECS)),
            }
        } else if addressless.contains_key(target) {
            // A page from outside that the user's input explained, with no
            // address then: only the address is new.
            PageOrigin {
                user_acted: true,
                ..PageOrigin::default()
            }
        } else {
            return;
        };
        let decided = new_page(origin, url);
        match decided {
            NewPage::Wait => {
                tracing::debug!(
                    "devtools: pid {} page {target} has no address yet",
                    self.pid
                );
                addressless
                    .entry(target.to_string())
                    .or_insert_with(Instant::now);
            }
            NewPage::Keep => {
                tracing::debug!(
                    "devtools: pid {} keeps its new page {target}: {origin:?}",
                    self.pid
                );
                addressless.remove(target);
            }
            NewPage::Forward => {
                addressless.remove(target);
                // Set before the page moves, so the user's browser isn't
                // started a second time meanwhile (`start_users_browser`).
                *FORWARDED.lock() = Some(Instant::now());
                let (pid, target, url) = (self.pid, target.to_string(), url.to_string());
                std::thread::spawn(move || forward_link(pid, &target, &url));
            }
        }
        drop(addressless);
        self.settled.notify_all();
    }

    /// How many page targets the browser has: its tabs, across its windows.
    pub(crate) fn page_count(&self) -> Option<usize> {
        let targets = self.call("Target.getTargets", json!({}), None).ok()?;
        Some(
            targets["targetInfos"]
                .as_array()?
                .iter()
                .filter(|t| t["type"] == "page")
                .count(),
        )
    }

    /// Quit the browser, as its own Quit command would.
    pub(crate) fn close_browser(&self) -> bool {
        self.call("Browser.close", json!({}), None).is_ok()
    }

    /// Close the pages of the browser window whose frame, in global points,
    /// is `frame`. How many it closed.
    pub(crate) fn close_window_at(&self, frame: Rect) -> usize {
        let Ok(targets) = self.call("Target.getTargets", json!({}), None) else {
            return 0;
        };
        targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["targetId"].as_str())
            .filter(|id| {
                self.window_of(id).is_some_and(|(_, bounds)| {
                    agent_screen_model::agent_browser::same_frame(bounds, frame)
                })
            })
            .filter(|id| self.close_target(id))
            .count()
    }

    /// The browser window that shows target `id`, and its frame in global
    /// points.
    pub(crate) fn window_of(&self, id: &str) -> Option<(i64, Rect)> {
        let window = self
            .call(
                "Browser.getWindowForTarget",
                json!({ "targetId": id }),
                None,
            )
            .ok()?;
        let b = &window["bounds"];
        Some((
            window["windowId"].as_i64()?,
            Rect::new(
                b["left"].as_f64()?,
                b["top"].as_f64()?,
                b["width"].as_f64()?,
                b["height"].as_f64()?,
            ),
        ))
    }

    /// Set the browser window whose frame is `current` to `frame`, both in
    /// global points, through Chromium: Dia ignores `--window-size` and
    /// keeps its first window at the size of the main screen. Only that
    /// window: the instance is shared by every session.
    pub(crate) fn fit_window(&self, current: Rect, frame: Rect) -> bool {
        let Ok(targets) = self.call("Target.getTargets", json!({}), None) else {
            return false;
        };
        let window = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["targetId"].as_str())
            .filter_map(|id| self.window_of(id))
            .find(|(_, bounds)| agent_screen_model::agent_browser::same_frame(*bounds, current))
            .map(|(id, _)| id);
        let Some(id) = window else {
            return false;
        };
        // A maximized or full-screen window takes no frame until normal.
        if let Err(error) = self.call(
            "Browser.setWindowBounds",
            json!({ "windowId": id, "bounds": { "windowState": "normal" } }),
            None,
        ) {
            tracing::debug!(
                "devtools: pid {}: restoring the window failed: {error}",
                self.pid
            );
        }
        self.call(
            "Browser.setWindowBounds",
            json!({ "windowId": id, "bounds": {
                "left": crate::num::round_i64(frame.x),
                "top": crate::num::round_i64(frame.y),
                "width": crate::num::round_i64(frame.width),
                "height": crate::num::round_i64(frame.height),
            } }),
            None,
        )
        .is_ok()
    }

    /// Close a page target, such as a tab opened in the wrong window.
    pub(crate) fn close_target(&self, target: &str) -> bool {
        self.call("Target.closeTarget", json!({ "targetId": target }), None)
            .is_ok()
    }

    /// The browser window ids of this process's pages.
    fn page_windows(&self) -> Vec<i64> {
        let Ok(targets) = self.call("Target.getTargets", json!({}), None) else {
            return Vec::new();
        };
        let mut windows: Vec<i64> = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["type"] == "page")
            .filter_map(|t| t["targetId"].as_str())
            .filter_map(|id| self.window_of(id).map(|(id, _)| id))
            .collect();
        windows.sort_unstable();
        windows.dedup();
        windows
    }

    /// The session attached to a target, attaching once.
    pub(super) fn session(&self, target: &str) -> Result<String, String> {
        if let Some(s) = self.sessions.lock().get(target) {
            return Ok(s.clone());
        }
        let attached = self.call(
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            None,
        )?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or("no session")?
            .to_string();
        self.sessions
            .lock()
            .insert(target.to_string(), session.clone());
        Ok(session)
    }

    /// The data of an HTML5 drag the page started in `session`, taken.
    pub(super) fn intercepted(&self, session: &str) -> Option<Value> {
        let mut events = self.events.lock();
        let i = events.iter().position(|e| {
            e["method"] == "Input.dragIntercepted" && e["sessionId"].as_str() == Some(session)
        })?;
        events.remove(i).map(|e| e["params"]["data"].clone())
    }

    pub(super) fn forget_intercepted(&self, session: &str) {
        self.events.lock().retain(|e| {
            !(e["method"] == "Input.dragIntercepted" && e["sessionId"].as_str() == Some(session))
        });
    }
}

/// A live pipe for the app's next run: an app whose pipe closes quits.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct KeptPipe {
    pid: i32,
    /// The `--user-data-dir=` argument of an agents' browser instance.
    agents: Option<String>,
    /// Past every id this run has sent or still sends, so a late reply to
    /// one of them answers no request of the next run.
    next_id: u64,
}

/// More requests than one run sends between `hand_over` and its end.
const IDS_LEFT: u64 = 100_000;

/// The two ends of each pipe, in the order `resume` takes them. None for
/// one with a write stuck for all of `wait`: its app reads no more, and half
/// a message is in it. They wait side by side, so one holds up no other.
pub(super) fn ends(pipes: &[(&Mutex<File>, &File)], wait: Duration) -> Vec<Option<[OwnedFd; 2]>> {
    let ends = |writer: &Mutex<File>, reader: &File| {
        let writer = writer.try_lock_for(wait)?.try_clone().ok()?;
        Some([writer.into(), reader.try_clone().ok()?.into()])
    };
    std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "each thread starts before the first is waited for"
        )]
        let waits: Vec<_> = pipes
            .iter()
            .map(|&(writer, reader)| scope.spawn(move || ends(writer, reader)))
            .collect();
        waits.into_iter().map(|w| w.join().ok().flatten()).collect()
    })
}

/// Every live pipe, with its ends, for the next run. An agents' browser
/// whose pipe is stuck ends here. Blocking, for about `wait` at most.
pub(crate) fn hand_over(wait: Duration) -> Vec<(KeptPipe, [OwnedFd; 2])> {
    let live: Vec<_> = channels()
        .values()
        .filter(|c| *c.state.lock() != State::Dead)
        .cloned()
        .collect();
    let pipes: Vec<_> = live.iter().map(|c| (&c.writer, &c.reader)).collect();
    live.iter()
        .zip(ends(&pipes, wait))
        .filter_map(|(c, ends)| {
            let Some(ends) = ends else {
                tracing::warn!("devtools: pid {}'s pipe is stuck and stays behind", c.pid);
                super::agents::kill(c.pid);
                return None;
            };
            let pipe = KeptPipe {
                pid: c.pid,
                agents: c.agents.get().cloned(),
                next_id: c.next_id.load(Ordering::SeqCst) + IDS_LEFT,
            };
            Some((pipe, ends))
        })
        .collect()
}

/// Take over the last run's pipes, with the ends of all in `ends`.
pub(crate) fn resume(pipes: Vec<KeptPipe>, ends: Vec<OwnedFd>) {
    let mut ends = ends.into_iter().map(File::from);
    for pipe in pipes {
        let (Some(writer), Some(reader)) = (ends.next(), ends.next()) else {
            return;
        };
        if let Err(error) = attach(pipe.pid, writer, reader, pipe.next_id) {
            tracing::warn!("devtools: pid {}'s pipe didn't go on: {error}", pipe.pid);
        } else if let Some(argument) = pipe.agents {
            super::mark_agents(pipe.pid, &argument);
        }
    }
}

/// `next_id`: the first request id, past every one the last run used on a
/// pipe it handed over.
pub(super) fn attach(pid: i32, writer: File, reader: File, next_id: u64) -> std::io::Result<()> {
    let channel = Arc::new(Channel {
        pid,
        agents: OnceLock::new(),
        writer: Mutex::new(writer),
        reader: reader.try_clone()?,
        next_id: AtomicU64::new(next_id),
        pending: Mutex::new(HashMap::new()),
        events: Mutex::new(VecDeque::new()),
        state: Mutex::new(State::Starting),
        changed: Condvar::new(),
        sessions: Mutex::new(HashMap::new()),
        discover_id: AtomicU64::new(0),
        discovering: AtomicBool::new(false),
        creating: AtomicUsize::new(0),
        created_until: Mutex::new(None),
        addressless: Mutex::new(HashMap::new()),
        settled: Condvar::new(),
    });
    channels().insert(pid, channel.clone());
    {
        let channel = channel.clone();
        std::thread::Builder::new()
            .name("agent-screen-devtools".into())
            .spawn(move || channel.read(reader))?;
    }
    // Chromium answers once its browser process is up, in about a second;
    // one that ignores the switch never does.
    std::thread::Builder::new()
        .name("agent-screen-devtools-hello".into())
        .spawn(move || {
            let answer = channel.send("Browser.getVersion", json!({}), None);
            let state = if let Ok(Ok(version)) = answer.recv_timeout(HELLO_WAIT) {
                tracing::info!(
                    "devtools: pid {pid} answers on its pipe: {}",
                    version["product"].as_str().unwrap_or("?")
                );
                State::Ready
            } else {
                tracing::info!(
                    "devtools: pid {pid} didn't answer on its pipe; it has none (the app may strip the switch)"
                );
                State::Dead
            };
            channel.set_state(state);
            if state == State::Dead {
                channels().remove(&pid);
            }
        })?;
    Ok(())
}
