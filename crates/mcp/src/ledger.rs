//! Which session made which display, and the apps launch_app started there,
//! so a display that ended when the app quit can say so and hand its apps
//! to the session's next display.
//!
//! Entries belong to a run. A v1 process counts a run per control
//! connection, since each new connection is a new app. The app counts two:
//! the previous app run, read from its store at start, and its own, which it
//! writes back on every change (ADR 0021, ADR 0035). The app's own run follows its
//! model (`Ledger::sync`): only displays still live, each with the apps
//! still its own, so a display that ended or an app the user took back is
//! never handed on after a restart (#285).
//!
//! Each app is kept with its process's identity, its start time and
//! executable, and handed on only while the process with its pid still has
//! it: a pid macOS gave to another process since, maybe one of the user's
//! apps, is never adopted.

use crate::process::{self, Identity};
use agent_screen_model::model::DisplayKind;
use agent_screen_store::{Record, Scope, Store};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub struct Ledger {
    state: Mutex<State>,
    /// The app's store; `None` for a v1 process, which keeps it in memory.
    store: Option<&'static Store>,
    /// Who has a pid now; tests give their own.
    identify: fn(i64) -> Option<Identity>,
    /// The app keeps this run's displays with `sync`, from its model; the
    /// MCP host's notes of what it made and launched are then left out.
    kept_by_app: bool,
}

/// A display live in the app's model, with the apps that are still its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Live {
    pub display: u64,
    pub kind: DisplayKind,
    pub session: String,
    pub apps: Vec<i64>,
    /// The windows it has with a turn other than `use`, or that go back to
    /// another session (ADR 0030).
    pub turns: Vec<SavedTurn>,
}

/// A window's Window Turn in the file: its holder's state and the session
/// it goes back to (ADR 0030). Places in line are not saved: a place lives
/// only while a call waits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedTurn {
    pub window: u32,
    pub pid: i64,
    /// The app's name, for its entries until the window is seen again.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    /// `use`, `free` or `done`.
    pub turn: String,
    /// The session key of the session it goes back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Short declared purpose tag for waiting peer sessions (#412).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            store: None,
            identify: process::identity,
            kept_by_app: false,
        }
    }
}

#[derive(Default)]
struct State {
    run: u64,
    /// By display id and the run it was made in.
    made: HashMap<(u64, u64), Made>,
    /// The displays, with their session, seen in this run: made, or live in
    /// the app's model at a sync. One that ended in this run didn't end with
    /// the app, whatever an earlier run's entry for its id says.
    seen_this_run: HashSet<(u64, String)>,
    /// The displays last written, so an unchanged ledger isn't written
    /// again.
    written: Option<String>,
}

#[derive(Clone)]
struct Made {
    kind: DisplayKind,
    session: String,
    started: Vec<Started>,
    turns: Vec<SavedTurn>,
    /// Its apps were handed to a later display.
    adopted: bool,
}

impl Default for Made {
    fn default() -> Self {
        Self {
            kind: DisplayKind::Virtual,
            session: String::new(),
            started: Vec::new(),
            turns: Vec::new(),
            adopted: false,
        }
    }
}

/// An app launch_app started, and its process when it started.
#[derive(Clone, Serialize, Deserialize)]
struct Started {
    pid: i64,
    /// `None` when macOS didn't say; such an app is never handed on.
    process: Option<Identity>,
}

/// One display in the store.
#[derive(Serialize, Deserialize)]
struct Saved {
    display: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    session: String,
    apps: Vec<Started>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    turns: Vec<SavedTurn>,
}

/// The `ledger` record: the last run's displays and when it wrote them.
/// `ledger.json` of earlier versions held the bare list, with no time: the
/// store imports it with the file's modification time as `savedMs`, so a
/// file from before the Mac booted stays stale. A bare list read anyway
/// has no time and is read as current.
#[derive(Default)]
struct Saving {
    saved_ms: Option<u64>,
    displays: Vec<Saved>,
}

impl Record for Saving {
    const KEY: &'static str = "ledger";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        if let Ok(displays) = serde_json::from_str::<Vec<Saved>>(text) {
            return Some(Saving {
                saved_ms: None,
                displays,
            });
        }
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(Saving {
            saved_ms: value.get("savedMs").and_then(serde_json::Value::as_u64),
            displays: serde_json::from_value(value.get("displays")?.clone()).ok()?,
        })
    }
    fn encode(&self) -> String {
        serde_json::json!({ "savedMs": self.saved_ms, "displays": self.displays }).to_string()
    }
}

fn millis(at: std::time::SystemTime) -> u64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Ledger {
    /// The app's ledger: the previous run's displays from `store`, then
    /// this run's, written back to it.
    pub fn persistent(store: &'static Store) -> Self {
        Self::persistent_with(store, process::identity, process::boot_time())
    }

    /// `persistent`, with who has a pid and when the Mac booted given. A
    /// ledger written before the boot is the run before a restart, whose
    /// displays and apps are long gone.
    pub fn persistent_with(
        store: &'static Store,
        identify: fn(i64) -> Option<Identity>,
        boot: Option<std::time::SystemTime>,
    ) -> Self {
        let saving = store.get::<Saving>().unwrap_or_default();
        let stale = matches!((saving.saved_ms, boot), (Some(m), Some(b)) if m < millis(b));
        let saved = if stale { Vec::new() } else { saving.displays };
        let made = saved
            .into_iter()
            .map(|s| {
                let kind = s
                    .kind
                    .as_deref()
                    .and_then(DisplayKind::from_str_tag)
                    .unwrap_or(DisplayKind::Virtual);
                (
                    (s.display, 0),
                    Made {
                        kind,
                        session: s.session,
                        started: s.apps,
                        turns: s.turns,
                        adopted: false,
                    },
                )
            })
            .collect();
        let ledger = Self {
            state: Mutex::new(State {
                run: 1,
                made,
                seen_this_run: HashSet::new(),
                written: None,
            }),
            store: Some(store),
            identify,
            kept_by_app: true,
        };
        ledger.save(&mut ledger.state.lock().unwrap());
        ledger
    }

    /// A v1 process opened another control connection: the app it reaches
    /// started anew. The app's own ledger has one run for its life.
    pub fn connected(&self) {
        if self.store.is_none() {
            let mut state = self.state.lock().unwrap();
            state.run += 1;
            state.seen_this_run.clear();
        }
    }

    /// Note a display session `session` made, or reused when `reused`, in
    /// this run. A display made anew, or one the app handed to another
    /// session under an old id, starts with no apps: its old apps were
    /// another display's, maybe another session's (ADR 0016).
    pub fn made_display(&self, id: u64, kind: DisplayKind, session: &str, reused: bool) {
        if self.kept_by_app {
            return;
        }
        let mut state = self.state.lock().unwrap();
        let run = state.run;
        if Self::has_prior_run(&state, id, session) {
            state.seen_this_run.insert((id, session.to_string()));
        }
        let entry = state.made.entry((id, run)).or_default();
        if !reused || entry.session != session || entry.kind != kind {
            *entry = Made {
                kind,
                session: session.into(),
                ..Made::default()
            };
        }
        self.save(&mut state);
    }

    /// Note an app launch_app started for a display.
    pub fn started_app(&self, display: u64, pid: i64) {
        if self.kept_by_app {
            return;
        }
        let process = (self.identify)(pid);
        let mut state = self.state.lock().unwrap();
        let run = state.run;
        if let Some(made) = state.made.get_mut(&(display, run)) {
            made.started.push(Started { pid, process });
            self.save(&mut state);
        }
    }

    /// The app's displays now: `live` are the ones live in its model, each
    /// with the apps it started that are still its own. They replace this
    /// run's, so a display that ended, as by end_display or the user
    /// closing it, and an app the user took back, are never handed on
    /// after a restart (ADR 0016). An app keeps the process it was noted
    /// with; one new here is noted with the process that has its pid now.
    pub fn sync(&self, live: &[Live]) {
        let mut state = self.state.lock().unwrap();
        let run = state.run;
        let mut before: HashMap<u64, Made> = HashMap::new();
        state.made.retain(|&(display, r), made| {
            if r == run {
                before.insert(display, std::mem::take(made));
                false
            } else {
                true
            }
        });
        for l in live {
            if Self::has_prior_run(&state, l.display, &l.session) {
                state.seen_this_run.insert((l.display, l.session.clone()));
            }
            let known = before.get(&l.display).filter(|m| m.session == l.session);
            let started = l
                .apps
                .iter()
                .map(|&pid| {
                    known
                        .and_then(|m| m.started.iter().find(|s| s.pid == pid).cloned())
                        .unwrap_or_else(|| Started {
                            pid,
                            process: (self.identify)(pid),
                        })
                })
                .collect();
            state.made.insert(
                (l.display, run),
                Made {
                    kind: l.kind,
                    session: l.session.clone(),
                    started,
                    turns: l.turns.clone(),
                    adopted: false,
                },
            );
        }
        self.save(&mut state);
    }

    /// Whether any earlier run recorded display `id` for `session`. Limiting
    /// `seen_this_run` to pairs with a prior-run entry bounds its memory by
    /// the size of the previous ledger.
    fn has_prior_run(state: &State, id: u64, session: &str) -> bool {
        state
            .made
            .iter()
            .any(|(&(d, r), m)| d == id && r < state.run && m.session == session)
    }

    /// Whether a display session `session` made ended when the app quit:
    /// made in an earlier run, and not made for it again under its id since.
    /// Returns the display's kind so the error copy matches virtual vs user
    /// displays. Never for a display seen in this run: one the user detached
    /// or that ended since the app started didn't end with the app, and an
    /// earlier run's entry for its id is not its record.
    pub fn ended_with_app(&self, id: u64, session: &str) -> Option<DisplayKind> {
        let state = self.state.lock().unwrap();
        if state.seen_this_run.contains(&(id, session.to_string())) {
            return None;
        }
        if state
            .made
            .get(&(id, state.run))
            .is_some_and(|m| m.session == session)
        {
            return None;
        }
        state
            .made
            .iter()
            .filter(|&(&(d, r), m)| d == id && r < state.run && m.session == session)
            .max_by_key(|&(&(_, r), _)| r)
            .map(|(_, m)| m.kind)
    }

    /// The apps session `session` started on virtual displays that ended when
    /// the app quit, by the display they were on, for its next create_display
    /// to adopt. Never another session's: an app one agent launched once
    /// went onto another agent's display (ADR 0016). Never a pid another
    /// process has now. Never a User Display: user screens have no agent-owned
    /// launched apps to adopt. They stay until `adopted`, so a create_display
    /// that fails hands them to the next one.
    pub fn orphans(&self, session: &str) -> Option<Vec<(u64, Vec<i64>)>> {
        let state = self.state.lock().unwrap();
        let mut keys: Vec<(u64, u64)> = state
            .made
            .iter()
            .filter(|&(&(_, r), m)| {
                r < state.run
                    && m.session == session
                    && !m.adopted
                    && m.kind == DisplayKind::Virtual
            })
            .map(|(&key, _)| key)
            .collect();
        keys.sort();
        let groups: Vec<(u64, Vec<i64>)> = keys
            .into_iter()
            .map(|key| {
                let alive = state.made[&key]
                    .started
                    .iter()
                    .filter(|s| s.process.is_some() && (self.identify)(s.pid) == s.process)
                    .map(|s| s.pid)
                    .collect();
                (key.0, alive)
            })
            .collect();
        (!groups.is_empty()).then_some(groups)
    }

    /// The Window Turns of session `session`'s windows on displays that
    /// ended when the app quit, for its next create_display to restore with
    /// its orphans (ADR 0030).
    pub fn orphan_turns(&self, session: &str) -> Vec<SavedTurn> {
        let state = self.state.lock().unwrap();
        let mut turns: Vec<SavedTurn> = state
            .made
            .iter()
            .filter(|&(&(_, r), m)| r < state.run && m.session == session && !m.adopted)
            .flat_map(|(_, m)| m.turns.clone())
            .collect();
        turns.sort_by_key(|t| t.window);
        turns
    }

    /// A display of session `session` was made with its `orphans`: none is
    /// handed on again.
    pub fn adopted(&self, session: &str) {
        let mut state = self.state.lock().unwrap();
        let run = state.run;
        for (&(_, r), m) in state.made.iter_mut() {
            if r < run && m.session == session {
                m.adopted = true;
                m.started.clear();
                m.turns.clear();
            }
        }
    }

    /// Write this run's displays, for the next app run. Earlier runs' are
    /// left out: the next run can't reach them either.
    fn save(&self, state: &mut State) {
        let Some(store) = self.store else {
            return;
        };
        let mut saved: Vec<Saved> = state
            .made
            .iter()
            .filter(|&(&(_, r), _)| r == state.run)
            .map(|(&(display, _), m)| Saved {
                display,
                kind: Some(m.kind.as_str().into()),
                session: m.session.clone(),
                apps: m.started.clone(),
                turns: m.turns.clone(),
            })
            .collect();
        saved.sort_by_key(|s| s.display);
        let Ok(text) = serde_json::to_string(&saved) else {
            return;
        };
        if state.written.as_ref() == Some(&text) {
            return;
        }
        let saving = Saving {
            saved_ms: Some(millis(std::time::SystemTime::now())),
            displays: saved,
        };
        if store.put(&saving) {
            state.written = Some(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Pid 666 is a new process every time it is asked about; any other
    /// pid is the same one throughout.
    fn identify(pid: i64) -> Option<Identity> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let start_us = match pid {
            666 => NEXT.fetch_add(1, Ordering::Relaxed),
            p if p > 0 => p as u64,
            _ => return None,
        };
        Some(Identity {
            start_us,
            executable: format!("/Applications/App{pid}.app/Contents/MacOS/App"),
        })
    }

    fn ledger() -> Ledger {
        Ledger {
            identify,
            ..Ledger::default()
        }
    }

    /// A store for one test, shared by its runs as the app's would be.
    fn store() -> &'static Store {
        Box::leak(Box::new(Store::open_in_memory()))
    }

    /// The ledger record's text.
    fn saved(store: &Store) -> String {
        store
            .dump()
            .scopes
            .into_iter()
            .flat_map(|s| s.rows)
            .find(|r| r.key == "ledger")
            .map(|r| r.value)
            .unwrap_or_default()
    }

    #[test]
    fn turns_survive_a_restart_until_adopted() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        let turn = SavedTurn {
            window: 123,
            pid: 100,
            app: "WeCom".into(),
            turn: "free".into(),
            from: Some("watcher".into()),
            purpose: None,
        };
        let mut l = live(7, "s", &[100]);
        l.turns = vec![turn.clone()];
        first.sync(&[l]);
        let text = saved(file);
        assert!(
            text.contains(
                r#""turns":[{"window":123,"pid":100,"app":"WeCom","turn":"free","from":"watcher"}]"#
            ),
            "{text}"
        );
        let second = Ledger::persistent_with(file, identify, None);
        assert_eq!(second.orphan_turns("s"), vec![turn]);
        assert!(second.orphan_turns("other").is_empty());
        second.adopted("s");
        assert!(second.orphan_turns("s").is_empty());
    }

    fn live(display: u64, session: &str, apps: &[i64]) -> Live {
        Live {
            display,
            kind: DisplayKind::Virtual,
            session: session.into(),
            apps: apps.to_vec(),
            turns: Vec::new(),
        }
    }

    fn live_user(display: u64, session: &str) -> Live {
        Live {
            display,
            kind: DisplayKind::User,
            session: session.into(),
            apps: Vec::new(),
            turns: Vec::new(),
        }
    }

    #[test]
    fn after_a_restart_no_display_adopts_an_app_the_user_took_back() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(7, "s", &[100, 101])]);
        // The user took TextEdit (100) back: the model's display 7 no
        // longer counts it as its own.
        first.sync(&[live(7, "s", &[101])]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
        assert_eq!(second.orphans("s"), Some(vec![(7, vec![101])]));
    }

    #[test]
    fn a_display_that_ended_before_the_restart_is_not_said_to_end_with_the_app() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(7, "s", &[100]), live(8, "s", &[200])]);
        // The user closed display 8; its app stays theirs (ADR 0016).
        first.sync(&[live(7, "s", &[100])]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        assert_eq!(second.ended_with_app(7, "s"), Some(DisplayKind::Virtual));
        assert_eq!(second.ended_with_app(8, "s"), None);
        assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
    }

    #[test]
    fn orphans_wait_for_a_create_display_that_succeeds() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(7, "s", &[100])]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        // The first create_display after the restart was refused.
        assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
        // The retry still hands them on, and only once it made a display.
        assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
        second.adopted("s");
        assert_eq!(second.orphans("s"), None);
    }

    #[test]
    fn the_app_keeps_its_own_run_and_the_host_notes_are_left_out() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(7, "s", &[100])]);
        // The host's notes come after the model's and would undo them.
        first.made_display(7, DisplayKind::Virtual, "s", false);
        first.started_app(9, 300);
        // An app keeps the process it was noted with.
        first.sync(&[live(7, "s", &[100, 666])]);
        first.sync(&[live(7, "s", &[100, 666])]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        assert_eq!(second.orphans("s"), Some(vec![(7, vec![100])]));
        assert_eq!(second.ended_with_app(9, "s"), None);
    }

    #[test]
    fn a_display_ends_with_the_connection_it_was_made_on() {
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        assert_eq!(ledger.ended_with_app(7, "a"), None);
        ledger.connected();
        assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
        // Another session's, or none: the app's own answer stands.
        assert_eq!(ledger.ended_with_app(7, "b"), None);
        assert_eq!(ledger.ended_with_app(8, "a"), None);
        // The restarted app gave the id to a new display.
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        assert_eq!(ledger.ended_with_app(7, "a"), None);
    }

    #[test]
    fn a_user_display_ended_with_app_reports_user_kind_and_never_orphans() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live_user(1, "s")]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        assert_eq!(second.ended_with_app(1, "s"), Some(DisplayKind::User));
        assert_eq!(second.orphans("s"), None);
    }

    #[test]
    fn the_next_display_adopts_the_apps_started_on_ended_ones_once() {
        let ledger = ledger();
        ledger.connected();
        assert_eq!(ledger.orphans("a"), None);
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        ledger.started_app(7, 100);
        ledger.started_app(7, 101);
        // An app for a display this ledger doesn't know isn't kept.
        ledger.started_app(9, 102);
        assert_eq!(ledger.orphans("a"), None);
        ledger.connected();
        assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100, 101])]));
        ledger.adopted("a");
        assert_eq!(ledger.orphans("a"), None);
        // A display with no apps still says the app quit.
        ledger.made_display(8, DisplayKind::Virtual, "a", false);
        ledger.connected();
        assert_eq!(ledger.orphans("a"), Some(vec![(8, vec![])]));
    }

    #[test]
    fn a_session_adopts_only_its_own_apps_by_the_display_they_were_on() {
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        ledger.started_app(7, 100);
        ledger.made_display(8, DisplayKind::Virtual, "a", false);
        ledger.started_app(8, 101);
        ledger.made_display(9, DisplayKind::Virtual, "b", false);
        ledger.started_app(9, 200);
        ledger.connected();
        // The app gave id 9 to session a's new display: b's apps stay b's.
        ledger.made_display(9, DisplayKind::Virtual, "a", false);
        assert_eq!(
            ledger.orphans("a"),
            Some(vec![(7, vec![100]), (8, vec![101])])
        );
        assert_eq!(ledger.orphans("b"), Some(vec![(9, vec![200])]));
        assert_eq!(ledger.orphans("c"), None);
    }

    #[test]
    fn a_display_id_made_again_forgets_the_apps_of_the_display_before() {
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        ledger.started_app(7, 100);
        // Reused by its own session: the apps stay.
        ledger.made_display(7, DisplayKind::Virtual, "a", true);
        ledger.started_app(7, 101);
        // Session a ended it; the app handed the spare back to b as 7.
        ledger.made_display(7, DisplayKind::Virtual, "b", false);
        ledger.started_app(7, 200);
        ledger.connected();
        assert_eq!(ledger.orphans("a"), None);
        assert_eq!(ledger.orphans("b"), Some(vec![(7, vec![200])]));
    }

    #[test]
    fn a_pid_another_process_has_now_is_never_adopted() {
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        ledger.started_app(7, 100);
        // macOS gave pid 666 to another process after launch_app.
        ledger.started_app(7, 666);
        ledger.connected();
        assert_eq!(ledger.orphans("a"), Some(vec![(7, vec![100])]));
    }

    #[test]
    fn the_ledger_json_of_an_earlier_version_is_read_once() {
        let dir = std::env::temp_dir().join(format!("as-ledger-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ledger-t.json"),
            r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
        )
        .unwrap();
        let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
        let first = Ledger::persistent_with(store, identify, None);
        assert_eq!(first.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
        drop(first);
        // This run wrote its own, with none: the file is not read again.
        let second = Ledger::persistent_with(store, identify, None);
        assert_eq!(second.ended_with_app(3, "s"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ledger_json_from_before_the_mac_booted_is_dropped_on_import() {
        let dir = std::env::temp_dir().join(format!("as-ledger-preboot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ledger-t.json");
        std::fs::write(
            &file,
            r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
        )
        .unwrap();
        // Written an hour before the Mac booted.
        let boot = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let written = boot - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(written)
            .unwrap();
        let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
        let first = Ledger::persistent_with(store, identify, Some(boot));
        assert_eq!(first.ended_with_app(3, "s"), None);
        assert_eq!(first.orphans("s"), None);
        drop(first);

        // The same file written after the boot is this boot's last run.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &file,
            r#"[{"display":3,"session":"s","apps":[{"pid":501,"process":null}]}]"#,
        )
        .unwrap();
        let store: &'static Store = Box::leak(Box::new(Store::open(&dir, Some("t"))));
        let current = Ledger::persistent_with(store, identify, Some(boot));
        assert_eq!(current.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ledger_written_before_the_mac_booted_is_dropped() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(3, "s", &[501])]);
        drop(first);

        let booted_after = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        let after_boot = Ledger::persistent_with(file, identify, Some(booted_after));
        assert_eq!(after_boot.ended_with_app(3, "s"), None);
        assert_eq!(after_boot.orphans("s"), None);
    }

    #[test]
    fn the_apps_ledger_outlives_its_run_and_only_one() {
        let file = store();

        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(3, "claude-code:s", &[501])]);
        // The app aborts here: nothing else is written.
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        // A reconnecting pipe's connection is still this run.
        second.connected();
        assert_eq!(
            second.ended_with_app(3, "claude-code:s"),
            Some(DisplayKind::Virtual)
        );
        assert_eq!(second.ended_with_app(3, "codex:t"), None);
        assert_eq!(second.orphans("claude-code:s"), Some(vec![(3, vec![501])]));
        second.sync(&[live(4, "codex:t", &[])]);
        drop(second);

        // The run before last is gone; only the last run's displays stay.
        let third = Ledger::persistent_with(file, identify, None);
        assert_eq!(third.ended_with_app(3, "claude-code:s"), None);
        assert_eq!(
            third.ended_with_app(4, "codex:t"),
            Some(DisplayKind::Virtual)
        );
    }

    #[test]
    fn a_user_display_detached_in_this_run_did_not_end_with_the_app() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live_user(1, "s")]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        // Before the session reaches the display again, the app quit.
        assert_eq!(second.ended_with_app(1, "s"), Some(DisplayKind::User));
        second.sync(&[live_user(1, "s")]);
        assert_eq!(second.ended_with_app(1, "s"), None);
        // The user detaches it: the app's own error stands.
        second.sync(&[]);
        assert_eq!(second.ended_with_app(1, "s"), None);
    }

    #[test]
    fn a_virtual_display_ended_in_this_run_did_not_end_with_the_app() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        first.sync(&[live(3, "s", &[501])]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        second.sync(&[live(3, "s", &[])]);
        second.sync(&[]);
        assert_eq!(second.ended_with_app(3, "s"), None);
    }

    #[test]
    fn orphans_stay_until_adopted_when_the_id_ended_in_this_run() {
        let file = store();
        let first = Ledger::persistent_with(file, identify, None);
        let turn = SavedTurn {
            window: 9,
            pid: 501,
            app: "App".into(),
            turn: "free".into(),
            from: None,
            purpose: None,
        };
        let mut display = live(3, "s", &[501]);
        display.turns = vec![turn.clone()];
        first.sync(&[display]);
        drop(first);

        let second = Ledger::persistent_with(file, identify, None);
        second.sync(&[live(3, "s", &[])]);
        second.sync(&[]);
        assert_eq!(second.ended_with_app(3, "s"), None);
        assert_eq!(second.orphans("s"), Some(vec![(3, vec![501])]));
        assert_eq!(second.orphan_turns("s"), vec![turn]);
        second.adopted("s");
        assert_eq!(second.orphans("s"), None);
        assert!(second.orphan_turns("s").is_empty());
    }

    #[test]
    fn another_session_that_did_not_come_back_still_ended_with_the_app() {
        // Seed both historical entries in separate earlier runs of one ledger
        // so both resolve as app-quit before session "s" comes back.
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(3, DisplayKind::Virtual, "s", false);
        ledger.connected();
        ledger.made_display(3, DisplayKind::Virtual, "t", false);
        ledger.connected();
        assert_eq!(ledger.ended_with_app(3, "s"), Some(DisplayKind::Virtual));
        assert_eq!(ledger.ended_with_app(3, "t"), Some(DisplayKind::Virtual));

        // Only "s" returns and then ends in the current run; "t" still ended
        // with the app.
        ledger.sync(&[live(3, "s", &[])]);
        ledger.sync(&[]);
        assert_eq!(ledger.ended_with_app(3, "s"), None);
        assert_eq!(ledger.ended_with_app(3, "t"), Some(DisplayKind::Virtual));
    }

    #[test]
    fn a_new_v1_connection_forgets_what_the_last_run_saw() {
        let ledger = ledger();
        ledger.connected();
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        assert_eq!(ledger.ended_with_app(7, "a"), None);
        ledger.connected();
        assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
        // Seen again in the new run, then another restart.
        ledger.made_display(7, DisplayKind::Virtual, "a", false);
        assert_eq!(ledger.ended_with_app(7, "a"), None);
        ledger.connected();
        assert_eq!(ledger.ended_with_app(7, "a"), Some(DisplayKind::Virtual));
    }
}
