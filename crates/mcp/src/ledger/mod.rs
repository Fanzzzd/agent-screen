//! Which session made which display, and the apps `launch_app` started there,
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
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

mod saver;

pub use saver::Kept;
use saver::Saver;

pub struct Ledger {
    state: Mutex<State>,
    /// Writes to the app's store; `None` for a v1 process, which keeps the
    /// ledger in memory.
    saver: Option<Arc<Saver>>,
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
            saver: None,
            identify: process::identity,
            kept_by_app: false,
        }
    }
}

#[derive(Default)]
struct State {
    run: u64,
    /// By display id and the run it was made in.
    made: FxHashMap<(u64, u64), Made>,
    /// The displays, with their session, seen in this run: made, or live in
    /// the app's model at a sync. One that ended in this run didn't end with
    /// the app, whatever an earlier run's entry for its id says.
    seen_this_run: HashSet<(u64, String)>,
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
/// `ledger.json` of earlier versions is wrapped with its mtime on import
/// (`crates/store/src/migration.rs`), so pre-boot ledgers always stay stale.
#[derive(Default)]
struct Saving {
    saved_ms: Option<u64>,
    displays: Vec<Saved>,
}

impl Record for Saving {
    const KEY: &'static str = "ledger";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        Some(Self {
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
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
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
            }),
            saver: Some(Saver::new(store)),
            identify,
            kept_by_app: true,
        };
        ledger.note(&ledger.state.lock());
        ledger.write();
        ledger
    }

    /// A v1 process opened another control connection: the app it reaches
    /// started anew. The app's own ledger has one run for its life.
    pub fn connected(&self) {
        if self.saver.is_none() {
            let mut state = self.state.lock();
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
        let mut state = self.state.lock();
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
    }

    /// Note an app `launch_app` started for a display.
    pub fn started_app(&self, display: u64, pid: i64) {
        if self.kept_by_app {
            return;
        }
        let process = (self.identify)(pid);
        let mut state = self.state.lock();
        let run = state.run;
        if let Some(made) = state.made.get_mut(&(display, run)) {
            made.started.push(Started { pid, process });
        }
    }

    /// The app's displays now: `live` are the ones live in its model, each
    /// with the apps it started that are still its own. They replace this
    /// run's, so a display that ended, as by `end_display` or the user
    /// closing it, and an app the user took back, are never handed on
    /// after a restart (ADR 0016). An app keeps the process it was noted
    /// with; one new here is noted with the process that has its pid now.
    /// Returns once the store has written them, or has failed to.
    pub fn sync(&self, live: &[Live]) {
        self.follow(live);
        self.write();
    }

    /// `sync`, for a thread that mustn't wait for the disk: the store's own
    /// thread writes, and `Kept::wait` waits for it.
    pub fn sync_later(&self, live: &[Live]) -> Kept {
        if self.follow(live)
            && let Some(saver) = &self.saver
        {
            saver.write_later();
        }
        self.kept()
    }

    /// The newest snapshot, which may still be on its way to the store.
    pub fn kept(&self) -> Kept {
        self.saver.as_ref().map(|s| s.kept()).unwrap_or_default()
    }

    /// Whether the store failed to write the newest snapshot. Displays that
    /// haven't changed since then need another `sync_later`.
    pub fn save_failed(&self) -> bool {
        self.saver.as_ref().is_some_and(|s| s.failed())
    }

    /// Whether a write has to be queued for them (`Saver::note`).
    fn follow(&self, live: &[Live]) -> bool {
        let mut state = self.state.lock();
        let run = state.run;
        let mut before: FxHashMap<u64, Made> = FxHashMap::default();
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
        self.note(&state)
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
        let state = self.state.lock();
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
    /// the app quit, by the display they were on, for its next `create_display`
    /// to adopt. Never another session's: an app one agent launched once
    /// went onto another agent's display (ADR 0016). Never a pid another
    /// process has now. Never a User Display: user screens have no agent-owned
    /// launched apps to adopt. They stay until `adopted`, so a `create_display`
    /// that fails hands them to the next one.
    pub fn orphans(&self, session: &str) -> Option<Vec<(u64, Vec<i64>)>> {
        let state = self.state.lock();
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
        keys.sort_unstable();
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
    /// ended when the app quit, for its next `create_display` to restore with
    /// its orphans (ADR 0030).
    pub fn orphan_turns(&self, session: &str) -> Vec<SavedTurn> {
        let state = self.state.lock();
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
        let mut state = self.state.lock();
        let run = state.run;
        for (&(_, r), m) in &mut state.made {
            if r < run && m.session == session {
                m.adopted = true;
                m.started.clear();
                m.turns.clear();
            }
        }
    }

    fn write(&self) {
        if let Some(saver) = &self.saver {
            saver.write();
        }
    }

    /// This run's displays, for the next app run. Earlier runs' are left
    /// out: the next run can't reach them either. Whether a write has to be
    /// queued for them (`Saver::note`).
    fn note(&self, state: &State) -> bool {
        let Some(saver) = &self.saver else {
            return false;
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
        saver.note(saved)
    }
}

#[cfg(test)]
mod tests;
