//! Core runtime owning live Agent Displays, session ownership, surviving display
//! adoption across restarts, and active `wait_for_change` cancellation tokens.

pub(crate) mod display;
#[cfg(target_os = "linux")]
pub(crate) mod ui_api;
#[cfg(target_os = "linux")]
pub(crate) mod windows;

use self::display::LinuxDisplay;
#[cfg(target_os = "linux")]
use agent_screen_mcp::ledger::Ledger;
use agent_screen_model::model::{DEFAULT_SIZE, DisplayId, EndReason};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const EARLY_CANCEL_TTL: Duration = Duration::from_secs(30);
const MAX_EARLY_CANCELS: usize = 256;

enum WaitSlot {
    Running(u64, CancellationToken),
    Cancelled(Instant, u64),
}

fn prune_early_cancels(waits: &mut HashMap<(u64, u64), WaitSlot>) {
    waits.retain(
        |_, slot| !matches!(slot, WaitSlot::Cancelled(at, _) if at.elapsed() > EARLY_CANCEL_TTL),
    );
}

fn evict_excess_early_cancels(waits: &mut HashMap<(u64, u64), WaitSlot>) {
    loop {
        let mut count = 0usize;
        let mut oldest: Option<((u64, u64), Instant, u64)> = None;
        for (&key, slot) in &*waits {
            if let WaitSlot::Cancelled(at, seq) = *slot {
                count += 1;
                if oldest.is_none_or(|(_, old_at, old_seq)| (at, seq) < (old_at, old_seq)) {
                    oldest = Some((key, at, seq));
                }
            }
        }
        if count < MAX_EARLY_CANCELS {
            break;
        }
        let Some((key, _, _)) = oldest else {
            break;
        };
        waits.remove(&key);
    }
}

/// Metadata recorded when a display ends so stale follow-up calls get an `ended` error.
#[derive(Clone, Debug)]
pub(crate) struct EndedDisplay {
    pub session_key: Option<String>,
    pub reason: EndReason,
}

/// Shared daemon state managing every live Linux Agent Display.
pub(crate) struct Core {
    inner: Mutex<CoreState>,
    #[cfg(target_os = "linux")]
    persist_lock: Mutex<()>,
    #[cfg(target_os = "linux")]
    ui_rev: tokio::sync::watch::Sender<u64>,
}

struct CoreState {
    next_id: DisplayId,
    next_wait_seq: u64,
    displays: HashMap<DisplayId, Arc<LinuxDisplay>>,
    unadopted: HashMap<DisplayId, Arc<LinuxDisplay>>,
    ended: HashMap<DisplayId, EndedDisplay>,
    connection_sessions: HashMap<u64, String>,
    session_create_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    waits: HashMap<(u64, u64), WaitSlot>,
}

impl Core {
    pub(crate) fn new() -> Arc<Self> {
        #[cfg(target_os = "linux")]
        let (ui_rev, _) = tokio::sync::watch::channel(0_u64);
        Arc::new(Self {
            inner: Mutex::new(CoreState {
                next_id: 1,
                next_wait_seq: 1,
                displays: HashMap::new(),
                unadopted: HashMap::new(),
                ended: HashMap::new(),
                connection_sessions: HashMap::new(),
                session_create_locks: HashMap::new(),
                waits: HashMap::new(),
            }),
            #[cfg(target_os = "linux")]
            persist_lock: Mutex::new(()),
            #[cfg(target_os = "linux")]
            ui_rev,
        })
    }

    /// Put a display a test made in place.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn show(&self, display: LinuxDisplay) {
        let mut inner = self.inner.lock();
        inner.displays.insert(display.id, Arc::new(display));
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn subscribe_ui(&self) -> tokio::sync::watch::Receiver<u64> {
        self.ui_rev.subscribe()
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn notify_ui(&self) {
        self.ui_rev.send_modify(|rev| *rev = rev.saturating_add(1));
    }

    #[cfg(target_os = "linux")]
    fn session_create_lock(&self, session_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut state = self.inner.lock();
        state
            .session_create_locks
            .retain(|_, lock| Arc::strong_count(lock) > 1);
        state
            .session_create_locks
            .entry(session_key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Re-attach any surviving headless Sway displays found under `$XDG_RUNTIME_DIR`,
    /// binding each to its persisted ownership & profile record verified by Sway PID.
    #[cfg(target_os = "linux")]
    pub(crate) async fn recover_surviving_displays(&self) {
        let base = crate::state::runtime_dir();
        let saved = crate::state::load_saved_displays();
        let dirs = crate::linux::compositor::discover_surviving_display_dirs(&base);
        for (id, path) in dirs {
            let label = format!("Agent {id}");
            let meta = saved.iter().find(|m| m.display_id == id);
            match LinuxDisplay::attach_existing(&path, id, label, meta).await {
                Ok(display) => {
                    tracing::info!("recovered surviving display {id} from {}", path.display());
                    let mut state = self.inner.lock();
                    if state.next_id <= id {
                        state.next_id = id + 1;
                    }
                    state.unadopted.insert(id, display);
                }
                Err(error) => {
                    tracing::warn!("could not recover display {id}: {error}");
                }
            }
        }
        self.persist_display_ownership();
    }

    /// Persist ownership and profile tokens for all live and verified pending displays
    /// so consecutive daemon crashes before reconnection never lose recovery state.
    #[cfg(target_os = "linux")]
    pub(crate) fn persist_display_ownership(&self) {
        let _persist_guard = self.persist_lock.lock();
        let mut entries: Vec<crate::state::SavedDisplayMeta> = {
            let state = self.inner.lock();
            state
                .displays
                .values()
                .chain(state.unadopted.values())
                .filter_map(|d| d.saved_meta())
                .collect()
        };
        entries.sort_by_key(|m| m.display_id);
        crate::state::save_displays(&entries);
        self.notify_ui();
    }

    pub(crate) fn bind_connection_session(&self, connection: u64, session_key: &str) {
        self.inner
            .lock()
            .connection_sessions
            .insert(connection, session_key.to_string());
    }

    pub(crate) fn session_of_connection(&self, connection: u64) -> Option<String> {
        self.inner
            .lock()
            .connection_sessions
            .get(&connection)
            .cloned()
    }

    pub(crate) fn connection_closed(&self, connection: u64) {
        let (wait_tokens, displays_to_release): (Vec<CancellationToken>, Vec<Arc<LinuxDisplay>>) = {
            let mut inner = self.inner.lock();
            let mut tokens = Vec::new();
            inner.waits.retain(|&(conn, _), slot| {
                if conn == connection {
                    if let WaitSlot::Running(_, tok) = slot {
                        tokens.push(tok.clone());
                    }
                    false
                } else {
                    true
                }
            });
            let displays = match inner.connection_sessions.remove(&connection) {
                Some(session_key)
                    if !inner
                        .connection_sessions
                        .values()
                        .any(|s| s == &session_key) =>
                {
                    inner
                        .displays
                        .values()
                        .filter(|d| d.owner_session().as_deref() == Some(session_key.as_str()))
                        .cloned()
                        .collect()
                }
                _ => Vec::new(),
            };
            (tokens, displays)
        };
        for tok in wait_tokens {
            tok.cancel();
        }
        #[cfg(target_os = "linux")]
        for display in displays_to_release {
            display.input.cancel_all();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = displays_to_release;
    }

    /// Return an existing display for this session, adopt surviving displays
    /// verified against the trusted persistent `ledger`, or start a new headless
    /// Sway compositor. Serialized per session so concurrent `new: false` calls
    /// never race to create duplicate displays.
    #[cfg(target_os = "linux")]
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors CreateDisplayRequest parameters cleanly"
    )]
    pub(crate) async fn create_or_reuse_display(
        &self,
        ledger: &Ledger,
        connection: u64,
        session_key: String,
        client: String,
        title: String,
        width: Option<u32>,
        height: Option<u32>,
        force_new: bool,
    ) -> anyhow::Result<(Arc<LinuxDisplay>, bool, bool)> {
        self.bind_connection_session(connection, &session_key);

        let session_lock = self.session_create_lock(&session_key);
        let _session_guard = session_lock.lock().await;

        // 1. Adopt ONLY surviving displays proven to belong to `session_key` by
        //    the trusted persistent ledger (never trust caller-supplied PIDs).
        let trusted_orphans = ledger.orphans(&session_key).unwrap_or_default();
        let adopted_list = self.adopt_surviving(&trusted_orphans, &session_key, &client);

        // 2. Return the latest adopted or existing display for this session unless `new: true`.
        if !force_new {
            if let Some(primary) = adopted_list.into_iter().max_by_key(|d| d.id) {
                ledger.adopted(&session_key);
                return Ok((primary, true, true));
            }
            if let Some(existing) = self.find_session_display(&session_key) {
                if !trusted_orphans.is_empty() {
                    ledger.adopted(&session_key);
                }
                return Ok((existing, true, false));
            }
        }

        // 3. Allocate a new DisplayId and launch a fresh headless Sway compositor.
        let (id, label) = {
            let mut state = self.inner.lock();
            let id = state.next_id;
            state.next_id = state.next_id.saturating_add(1);
            let label = if title.trim().is_empty() {
                format!("Agent {id}")
            } else {
                title
            };
            (id, label)
        };

        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "DEFAULT_SIZE is a small positive screen resolution"
        )]
        let w = width.unwrap_or(DEFAULT_SIZE.0 as u32).clamp(640, 3840);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "DEFAULT_SIZE is a small positive screen resolution"
        )]
        let h = height.unwrap_or(DEFAULT_SIZE.1 as u32).clamp(480, 2160);

        let base = crate::state::runtime_dir();
        let display =
            LinuxDisplay::create(&base, id, label, session_key.clone(), client, w, h).await?;
        self.inner.lock().displays.insert(id, display.clone());
        self.persist_display_ownership();
        if !trusted_orphans.is_empty() {
            ledger.adopted(&session_key);
        }
        Ok((display, false, false))
    }

    #[cfg(target_os = "linux")]
    fn adopt_surviving(
        &self,
        trusted_orphans: &[(u64, Vec<i64>)],
        session_key: &str,
        client: &str,
    ) -> Vec<Arc<LinuxDisplay>> {
        let ledger_map: HashMap<DisplayId, &[i64]> = trusted_orphans
            .iter()
            .filter_map(|(raw_id, pids)| {
                DisplayId::try_from(*raw_id)
                    .ok()
                    .map(|id| (id, pids.as_slice()))
            })
            .collect();

        let mut adopted = Vec::new();
        {
            let mut state = self.inner.lock();
            let mut candidate_ids: Vec<DisplayId> = state
                .unadopted
                .iter()
                .filter_map(|(&id, display)| {
                    // Require verified compositor `(pid, starttime_ticks)` ownership from
                    // `SavedDisplayMeta`; never fall back to matching by display ID alone.
                    (display.pending_owner_session().as_deref() == Some(session_key)).then_some(id)
                })
                .collect();
            candidate_ids.sort_unstable();

            for id in candidate_ids {
                if let Some(display) = state.unadopted.remove(&id) {
                    display.set_owner(Some(session_key.to_string()), Some(client.to_string()));
                    display.restore_launched_pids(ledger_map.get(&id).copied());
                    state.displays.insert(id, display.clone());
                    adopted.push(display);
                }
            }
        }
        if !adopted.is_empty() {
            self.persist_display_ownership();
        }
        adopted
    }

    pub(crate) fn find_session_display(&self, session_key: &str) -> Option<Arc<LinuxDisplay>> {
        let state = self.inner.lock();
        state
            .displays
            .values()
            .filter(|d| d.owner_session().as_deref() == Some(session_key))
            .max_by_key(|d| d.id)
            .cloned()
    }

    pub(crate) fn session_displays_summary(&self, session_key: &str) -> Vec<(DisplayId, String)> {
        let state = self.inner.lock();
        let mut out: Vec<_> = state
            .displays
            .values()
            .filter(|d| d.owner_session().as_deref() == Some(session_key))
            .map(|d| (d.id, d.label.clone()))
            .collect();
        out.sort_by_key(|(id, _)| *id);
        out
    }

    pub(crate) fn get_display(&self, id: DisplayId) -> Option<Arc<LinuxDisplay>> {
        self.inner.lock().displays.get(&id).cloned()
    }

    pub(crate) fn ended_info(&self, id: DisplayId) -> Option<EndedDisplay> {
        self.inner.lock().ended.get(&id).cloned()
    }

    pub(crate) fn end_display(
        &self,
        id: DisplayId,
        reason: EndReason,
    ) -> Option<Arc<LinuxDisplay>> {
        let removed = {
            let mut state = self.inner.lock();
            let display = state
                .displays
                .remove(&id)
                .or_else(|| state.unadopted.remove(&id))?;
            let owner = display.owner_session();
            state.ended.insert(
                id,
                EndedDisplay {
                    session_key: owner,
                    reason,
                },
            );
            display
        };
        #[cfg(target_os = "linux")]
        self.persist_display_ownership();
        removed.shutdown();
        Some(removed)
    }

    pub(crate) fn register_wait(&self, connection: u64, wait_id: u64) -> (u64, CancellationToken) {
        let token = CancellationToken::new();
        let mut inner = self.inner.lock();
        prune_early_cancels(&mut inner.waits);
        if matches!(
            inner.waits.get(&(connection, wait_id)),
            Some(WaitSlot::Cancelled(_, _))
        ) {
            inner.waits.remove(&(connection, wait_id));
            token.cancel();
            return (0, token);
        }
        let seq = inner.next_wait_seq;
        inner.next_wait_seq = inner.next_wait_seq.wrapping_add(1).max(1);
        if let Some(WaitSlot::Running(_, prev)) = inner
            .waits
            .insert((connection, wait_id), WaitSlot::Running(seq, token.clone()))
        {
            prev.cancel();
        }
        (seq, token)
    }

    pub(crate) fn cancel_wait(&self, connection: u64, wait_id: u64) -> bool {
        let mut inner = self.inner.lock();
        prune_early_cancels(&mut inner.waits);
        match inner.waits.remove(&(connection, wait_id)) {
            Some(WaitSlot::Running(_, token)) => {
                token.cancel();
                true
            }
            Some(WaitSlot::Cancelled(_, _)) | None => {
                evict_excess_early_cancels(&mut inner.waits);
                let seq = inner.next_wait_seq;
                inner.next_wait_seq = inner.next_wait_seq.wrapping_add(1).max(1);
                inner.waits.insert(
                    (connection, wait_id),
                    WaitSlot::Cancelled(Instant::now(), seq),
                );
                false
            }
        }
    }

    pub(crate) fn finish_wait(&self, connection: u64, wait_id: u64, seq: u64) {
        if seq == 0 {
            return;
        }
        let mut inner = self.inner.lock();
        if matches!(
            inner.waits.get(&(connection, wait_id)),
            Some(WaitSlot::Running(s, _)) if *s == seq
        ) {
            inner.waits.remove(&(connection, wait_id));
        }
    }

    /// Snapshot live display ledger entries for `agent_screen_mcp::ledger::Ledger::sync`.
    pub(crate) fn live_ledger_entries(&self) -> Vec<agent_screen_mcp::ledger::Live> {
        let state = self.inner.lock();
        state
            .displays
            .values()
            .filter_map(|d| {
                let session = d.owner_session()?;
                Some(agent_screen_mcp::ledger::Live {
                    display: u64::from(d.id),
                    kind: agent_screen_model::model::DisplayKind::Virtual,
                    session,
                    apps: d.launched_pid_list(),
                    turns: Vec::new(),
                })
            })
            .collect()
    }

    /// Summary of active displays for `getDiagnostics`.
    pub(crate) fn diagnostics_displays(&self) -> Vec<serde_json::Value> {
        let state = self.inner.lock();
        state
            .displays
            .values()
            .map(|d| {
                serde_json::json!({
                    "displayId": d.id,
                    "kind": "virtual",
                    "width": d.width,
                    "height": d.height,
                    "inTakeover": d.is_in_takeover(),
                })
            })
            .collect()
    }

    /// Shut down every active display cleanly (called on daemon SIGINT/SIGTERM).
    pub(crate) fn shutdown_all(&self) {
        let all: Vec<Arc<LinuxDisplay>> = {
            let mut state = self.inner.lock();
            let mut list: Vec<_> = state.displays.drain().map(|(_, d)| d).collect();
            list.extend(state.unadopted.drain().map(|(_, d)| d));
            for (_, slot) in state.waits.drain() {
                if let WaitSlot::Running(_, token) = slot {
                    token.cancel();
                }
            }
            list
        };
        #[cfg(target_os = "linux")]
        self.persist_display_ownership();
        for display in all {
            display.shutdown();
        }
    }
}

#[cfg(test)]
mod wait_cancel_tests {
    use super::{Core, MAX_EARLY_CANCELS, WaitSlot};

    #[test]
    fn early_cancel_before_register_immediately_cancels_wait() {
        let core = Core::new();
        assert!(!core.cancel_wait(7, 42));
        let (seq, token) = core.register_wait(7, 42);
        assert_eq!(seq, 0);
        assert!(token.is_cancelled());
        core.finish_wait(7, 42, seq);
        assert!(core.inner.lock().waits.is_empty());
    }

    #[test]
    fn active_wait_cancels_cleanly_and_clears_slot() {
        let core = Core::new();
        let (seq, token) = core.register_wait(7, 43);
        assert_ne!(seq, 0);
        assert!(!token.is_cancelled());
        assert!(core.cancel_wait(7, 43));
        assert!(token.is_cancelled());
        core.finish_wait(7, 43, seq);
        assert!(core.inner.lock().waits.is_empty());
    }

    #[test]
    fn connection_closed_cancels_running_and_clears_early_cancels() {
        let core = Core::new();
        let (_s1, tok1) = core.register_wait(7, 1);
        let (_s2, tok2) = core.register_wait(8, 1);
        assert!(!core.cancel_wait(7, 2));
        assert!(!core.cancel_wait(8, 2));
        core.connection_closed(7);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());
        let inner = core.inner.lock();
        assert!(!inner.waits.contains_key(&(7, 1)));
        assert!(!inner.waits.contains_key(&(7, 2)));
        assert!(inner.waits.contains_key(&(8, 1)));
        assert!(inner.waits.contains_key(&(8, 2)));
    }

    #[test]
    fn early_cancel_slots_stay_bounded_and_evict_oldest() {
        let core = Core::new();
        for id in 0..u64::try_from(MAX_EARLY_CANCELS + 16).unwrap() {
            assert!(!core.cancel_wait(9, id));
        }
        let inner = core.inner.lock();
        let cancelled = inner
            .waits
            .values()
            .filter(|slot| matches!(slot, WaitSlot::Cancelled(_, _)))
            .count();
        assert_eq!(cancelled, MAX_EARLY_CANCELS);
        assert!(!inner.waits.contains_key(&(9, 0)));
        assert!(
            inner
                .waits
                .contains_key(&(9, u64::try_from(MAX_EARLY_CANCELS + 15).unwrap()))
        );
    }

    #[test]
    fn superseded_wait_finish_does_not_remove_replacement() {
        let core = Core::new();
        let (seq1, tok1) = core.register_wait(7, 99);
        let (seq2, tok2) = core.register_wait(7, 99);
        assert!(tok1.is_cancelled());
        assert!(!tok2.is_cancelled());
        core.finish_wait(7, 99, seq1);
        assert!(core.cancel_wait(7, 99));
        assert!(tok2.is_cancelled());
        core.finish_wait(7, 99, seq2);
        assert!(core.inner.lock().waits.is_empty());
    }
}
