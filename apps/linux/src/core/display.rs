//! Live handle to one Linux Agent Display (headless Sway + private D-Bus/AT-SPI2
//! + Wayland capture + virtual input + per-window element numbering).

#[cfg(target_os = "linux")]
use crate::linux::DisplayEnv;
#[cfg(target_os = "linux")]
use crate::linux::capture::{self, CaptureHandle};
#[cfg(target_os = "linux")]
use crate::linux::compositor::{HeadlessCompositor, read_windows};
#[cfg(target_os = "linux")]
use crate::linux::elements::Elements;
#[cfg(target_os = "linux")]
use crate::linux::input::{InputHandle, TaskCancel};
#[cfg(target_os = "linux")]
use crate::linux::sway_ipc::{SwayWindow, window_at};
#[cfg(target_os = "linux")]
use crate::linux::sway_query::read_windows_until;
use agent_screen_model::model::DisplayId;
use agent_screen_model::numbers::Sent;
#[cfg(target_os = "linux")]
use anyhow::Result;
use parking_lot::Mutex;
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Coordinated registry of launched app PIDs and shutdown state so concurrent
/// `launch_app` and `end_display`/`shutdown` calls can never orphan a child.
pub(crate) struct LaunchRegistry {
    pub closing: bool,
    /// Active launched PIDs paired with their spawn-time `/proc/<pid>/stat` start ticks.
    pub pids: Vec<(u32, u64)>,
    /// Verified `<pid> -> <start_ticks>` loaded from `launched.pids` on crash recovery.
    #[cfg(target_os = "linux")]
    pub saved_pids: HashMap<u32, u64>,
}

/// Coordinated Takeover and Help Request state serialized under one display-level lock.
pub(crate) struct TakeoverState {
    pub help_reason: Option<String>,
    pub user_takeover: bool,
    pub last_resolution: Option<&'static str>,
    pub generation: u64,
}

/// Runtime state for a single active Linux Agent Display.
pub(crate) struct LinuxDisplay {
    pub id: DisplayId,
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub session_key: Mutex<Option<String>>,
    /// Verified owner session preserved across consecutive restarts prior to adoption.
    pub pending_owner: Mutex<Option<String>>,
    pub client: Mutex<String>,
    pub preview_url: Mutex<Option<String>>,
    pub elements: Elements,
    pub dispositions: Mutex<HashMap<i64, String>>,
    pub launch_registry: Mutex<LaunchRegistry>,
    pub in_takeover: Arc<AtomicBool>,
    pub takeover: Mutex<TakeoverState>,
    pub takeover_notify: Arc<tokio::sync::Notify>,
    #[cfg(target_os = "linux")]
    pub profile_token: String,
    #[cfg(target_os = "linux")]
    pub profile_dir: PathBuf,
    #[cfg(target_os = "linux")]
    pub sway_pid: Option<(u32, u64)>,
    #[cfg(target_os = "linux")]
    pub runtime_dir: PathBuf,
    /// Fixed for the display's life. Kept out of `compositor`, whose lock is
    /// held while Sway answers.
    #[cfg(target_os = "linux")]
    pub env: DisplayEnv,
    #[cfg(target_os = "linux")]
    pub compositor: Mutex<HeadlessCompositor>,
    #[cfg(target_os = "linux")]
    pub capture: Arc<CaptureHandle>,
    #[cfg(target_os = "linux")]
    pub input: Arc<InputHandle>,
}

/// How long a click waits for Sway to say where it lands. All other input to
/// the display waits meanwhile.
#[cfg(target_os = "linux")]
const LANDS_PATIENCE: Duration = Duration::from_millis(500);

/// Which window a click at a point lands in, asked right before it goes out.
/// None where Sway can't tell in time, or the click is cancelled.
#[cfg(target_os = "linux")]
pub(crate) fn click_lands(
    sway_socket: PathBuf,
) -> impl Fn((f64, f64), &TaskCancel<'_>) -> Option<i64> + Send + 'static {
    move |at, cancel| {
        let deadline = Instant::now() + LANDS_PATIENCE;
        window_at(
            &read_windows_until(&sway_socket, deadline, cancel).ok()?,
            at,
        )
    }
}

impl LinuxDisplay {
    #[cfg(target_os = "linux")]
    pub(crate) async fn create(
        base_runtime: &Path,
        id: DisplayId,
        label: String,
        session_key: String,
        client: String,
        width: u32,
        height: u32,
    ) -> Result<Arc<Self>> {
        let profile_token = crate::state::generate_profile_token()?;
        let profile_dir = crate::state::profiles_dir_for_token(&profile_token);
        let compositor = HeadlessCompositor::start(base_runtime, id, width, height).await?;
        let runtime_dir = compositor.env.runtime_dir.clone();
        let sway_pid = compositor.sway_pid();
        let in_takeover = Arc::new(AtomicBool::new(false));
        let capture = CaptureHandle::new(compositor.env.wayland_socket.clone());
        let elements = Elements::default();
        let input = Arc::new(InputHandle::start(
            compositor.env.wayland_socket.clone(),
            width,
            height,
            in_takeover.clone(),
            elements.clone(),
            click_lands(compositor.env.sway_socket.clone()),
        )?);

        let cap_for_web = capture.clone();
        let preview_url = crate::web::register_display(
            id,
            label.clone(),
            (width, height),
            Arc::new(move || {
                let frame = cap_for_web.capture_now()?;
                capture::encode_preview_jpeg(&frame, 80)
            }),
        );

        Ok(Arc::new(Self {
            id,
            label,
            width,
            height,
            session_key: Mutex::new(Some(session_key)),
            pending_owner: Mutex::new(None),
            client: Mutex::new(client),
            preview_url: Mutex::new(preview_url),
            elements,
            dispositions: Mutex::new(HashMap::new()),
            launch_registry: Mutex::new(LaunchRegistry {
                closing: false,
                pids: Vec::new(),
                saved_pids: HashMap::new(),
            }),
            in_takeover,
            takeover: Mutex::new(TakeoverState {
                help_reason: None,
                user_takeover: false,
                last_resolution: None,
                generation: 0,
            }),
            takeover_notify: Arc::new(tokio::sync::Notify::new()),
            profile_token,
            profile_dir,
            sway_pid,
            runtime_dir,
            env: compositor.env.clone(),
            compositor: Mutex::new(compositor),
            capture,
            input,
        }))
    }

    #[cfg(target_os = "linux")]
    pub(crate) async fn attach_existing(
        dir: &Path,
        id: DisplayId,
        label: String,
        saved_meta: Option<&crate::state::SavedDisplayMeta>,
    ) -> Result<Arc<Self>> {
        let compositor = HeadlessCompositor::attach_existing(dir).await?;
        let runtime_dir = compositor.env.runtime_dir.clone();
        let sway_pid = compositor.sway_pid();
        let saved_pids = crate::linux::compositor::load_verified_launched_pids(&runtime_dir);
        // Only trust persisted ownership, profile token, and Takeover state when bound
        // to this exact live Sway compositor `(pid, starttime_ticks)`.
        let matched = saved_meta.filter(|m| m.sway_pid.is_some() && m.sway_pid == sway_pid);
        let (pending_owner, profile_token, in_takeover_flag, user_takeover_flag, help_reason) =
            if let Some(meta) = matched {
                (
                    Some(meta.session_key.clone()),
                    meta.profile_token.clone(),
                    meta.in_takeover,
                    meta.user_takeover,
                    meta.help_reason.clone(),
                )
            } else {
                (
                    None,
                    crate::state::generate_profile_token()?,
                    false,
                    false,
                    None,
                )
            };
        let in_takeover = Arc::new(AtomicBool::new(
            in_takeover_flag || user_takeover_flag || help_reason.is_some(),
        ));
        let profile_dir = crate::state::profiles_dir_for_token(&profile_token);
        let width = compositor.width;
        let height = compositor.height;
        let capture = CaptureHandle::new(compositor.env.wayland_socket.clone());
        let elements = Elements::default();
        let input = Arc::new(InputHandle::start(
            compositor.env.wayland_socket.clone(),
            width,
            height,
            in_takeover.clone(),
            elements.clone(),
            click_lands(compositor.env.sway_socket.clone()),
        )?);

        let cap_for_web = capture.clone();
        let preview_url = crate::web::register_display(
            id,
            label.clone(),
            (width, height),
            Arc::new(move || {
                let frame = cap_for_web.capture_now()?;
                capture::encode_preview_jpeg(&frame, 80)
            }),
        );

        Ok(Arc::new(Self {
            id,
            label,
            width,
            height,
            session_key: Mutex::new(None),
            pending_owner: Mutex::new(pending_owner),
            client: Mutex::new(String::new()),
            preview_url: Mutex::new(preview_url),
            elements,
            dispositions: Mutex::new(HashMap::new()),
            launch_registry: Mutex::new(LaunchRegistry {
                closing: false,
                pids: Vec::new(),
                saved_pids,
            }),
            in_takeover,
            takeover: Mutex::new(TakeoverState {
                help_reason,
                user_takeover: user_takeover_flag,
                last_resolution: None,
                generation: 0,
            }),
            takeover_notify: Arc::new(tokio::sync::Notify::new()),
            profile_token,
            profile_dir,
            sway_pid,
            runtime_dir,
            env: compositor.env.clone(),
            compositor: Mutex::new(compositor),
            capture,
            input,
        }))
    }

    pub(crate) fn owner_session(&self) -> Option<String> {
        self.session_key.lock().clone()
    }

    pub(crate) fn pending_owner_session(&self) -> Option<String> {
        self.pending_owner.lock().clone()
    }

    pub(crate) fn set_owner(&self, session_key: Option<String>, client: Option<String>) {
        *self.session_key.lock() = session_key;
        *self.pending_owner.lock() = None;
        if let Some(c) = client {
            *self.client.lock() = c;
        }
    }

    /// Snapshot persisted metadata for surviving consecutive daemon restarts.
    #[cfg(target_os = "linux")]
    pub(crate) fn saved_meta(&self) -> Option<crate::state::SavedDisplayMeta> {
        let session_key = self
            .owner_session()
            .or_else(|| self.pending_owner_session())?;
        let (in_takeover, user_takeover, help_reason) = {
            let state = self.takeover.lock();
            (
                self.in_takeover.load(Ordering::Acquire),
                state.user_takeover,
                state.help_reason.clone(),
            )
        };
        Some(crate::state::SavedDisplayMeta {
            display_id: self.id,
            session_key,
            profile_token: self.profile_token.clone(),
            sway_pid: self.sway_pid,
            in_takeover,
            user_takeover,
            help_reason,
        })
    }

    pub(crate) fn preview_url(&self) -> Option<String> {
        self.preview_url
            .lock()
            .clone()
            .or_else(|| crate::web::preview_url(self.id))
    }

    /// Runs under the Takeover lock, so whoever holds it sees a Takeover that
    /// is over as input cancelled.
    fn hand_back(&self) {
        if self.in_takeover.load(Ordering::Acquire) {
            self.elements.sent(Sent::Navigate, None);
        }
        self.in_takeover.store(false, Ordering::Release);
        #[cfg(target_os = "linux")]
        self.input.cancel_all();
    }

    pub(crate) fn is_in_takeover(&self) -> bool {
        self.in_takeover.load(Ordering::Acquire)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn user_takeover_generation(&self) -> Option<u64> {
        let state = self.takeover.lock();
        state.user_takeover.then_some(state.generation)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn is_same_takeover(&self, generation: u64) -> bool {
        let state = self.takeover.lock();
        self.in_takeover.load(Ordering::Acquire) && state.generation == generation
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn ui_takeover_state(&self) -> (bool, bool, Option<String>) {
        let state = self.takeover.lock();
        (
            self.in_takeover.load(Ordering::Acquire),
            state.user_takeover,
            state.help_reason.clone(),
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn client_name(&self) -> String {
        self.client.lock().clone()
    }

    /// Takes no lock, so nobody who asks waits for Sway.
    #[cfg(target_os = "linux")]
    pub(crate) fn display_env(&self) -> &DisplayEnv {
        &self.env
    }

    /// Atomically snapshot `(in_takeover, has_open_help, last_resolution)` under the Takeover lock.
    pub(crate) fn takeover_snapshot(&self) -> (bool, bool, Option<&'static str>) {
        let state = self.takeover.lock();
        (
            self.in_takeover.load(Ordering::Acquire),
            state.help_reason.is_some(),
            state.last_resolution,
        )
    }

    /// Open a Help Request and immediately enter Takeover, cancelling active input.
    pub(crate) fn request_help(&self, reason: String) {
        {
            let mut state = self.takeover.lock();
            state.help_reason = Some(reason);
            state.last_resolution = None;
            if !self.in_takeover.swap(true, Ordering::AcqRel) {
                state.generation = state.generation.wrapping_add(1);
            }
        }
        #[cfg(target_os = "linux")]
        self.input.cancel_all();
        self.takeover_notify.notify_waiters();
    }

    /// Withdraw an open Help Request; preserves Takeover if an explicit user Takeover is active.
    pub(crate) fn withdraw_help(&self) -> bool {
        let (had, ended_takeover) = {
            let mut state = self.takeover.lock();
            let had = state.help_reason.take().is_some();
            let ended = had && !state.user_takeover;
            if ended {
                state.last_resolution = Some("withdrawn");
                state.generation = state.generation.wrapping_add(1);
                self.hand_back();
            }
            (had, ended)
        };
        if ended_takeover {
            self.takeover_notify.notify_waiters();
        }
        had
    }

    /// Answer an open Help Request; fails if none is open and preserves explicit user Takeover.
    pub(crate) fn answer_help(&self) -> std::result::Result<(), &'static str> {
        let ended_takeover = {
            let mut state = self.takeover.lock();
            if state.help_reason.take().is_none() {
                return Err("there is no open Help Request to answer");
            }
            let ended = !state.user_takeover;
            if ended {
                state.last_resolution = Some("continue");
                state.generation = state.generation.wrapping_add(1);
                self.hand_back();
            }
            ended
        };
        if ended_takeover {
            self.takeover_notify.notify_waiters();
        }
        Ok(())
    }

    /// Apply an explicit user Takeover or hand-back transition atomically.
    pub(crate) fn set_user_control(&self, to_user: bool) {
        {
            let mut state = self.takeover.lock();
            state.user_takeover = to_user;
            if to_user {
                state.last_resolution = None;
                if !self.in_takeover.swap(true, Ordering::AcqRel) {
                    state.generation = state.generation.wrapping_add(1);
                }
                #[cfg(target_os = "linux")]
                self.input.cancel_all();
            } else {
                state.help_reason = None;
                state.last_resolution = Some("handedBack");
                state.generation = state.generation.wrapping_add(1);
                self.hand_back();
            }
        }
        self.takeover_notify.notify_waiters();
    }

    /// Scale factor mapping native display pixels to screenshot pixels (`<= 1.0`).
    pub(crate) fn shot_scale(&self) -> f64 {
        agent_screen_model::model::shot_scale((f64::from(self.width), f64::from(self.height)))
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.launch_registry.lock().closing
    }

    /// Atomically register a freshly spawned app PID or terminate it immediately
    /// if the display has already begun shutting down.
    #[cfg(target_os = "linux")]
    pub(crate) fn register_launched_pid(&self, pid: u32, start_ticks: Option<u64>) -> bool {
        let closing = {
            let mut reg = self.launch_registry.lock();
            if reg.closing {
                true
            } else {
                if let Some(start) = start_ticks
                    && !reg.pids.iter().any(|(existing, _)| *existing == pid)
                {
                    reg.pids.push((pid, start));
                    crate::linux::compositor::append_launched_pid(&self.runtime_dir, pid, start);
                }
                false
            }
        };
        if closing {
            if let Some(expected) = start_ticks {
                crate::linux::compositor::terminate_verified_pid(pid, expected);
            }
            return false;
        }
        true
    }

    /// Snapshot currently tracked launched app PIDs for ledger sync.
    pub(crate) fn launched_pid_list(&self) -> Vec<i64> {
        self.launch_registry
            .lock()
            .pids
            .iter()
            .map(|&(p, _)| i64::from(p))
            .collect()
    }

    /// Restore launched-PID tracking after adopting a surviving display.
    /// Every restored PID MUST match its original spawn-time start ticks recorded
    /// in `<display_dir>/launched.pids`; when `trusted_ledger_pids` is provided
    /// (first restart), PIDs are additionally intersected with the ledger's
    /// identity-verified list.
    #[cfg(target_os = "linux")]
    pub(crate) fn restore_launched_pids(&self, trusted_ledger_pids: Option<&[i64]>) {
        let mut reg = self.launch_registry.lock();
        if reg.closing {
            return;
        }
        let candidates: Vec<(u32, u64)> = match trusted_ledger_pids {
            Some(ledger_pids) => ledger_pids
                .iter()
                .filter_map(|&raw| u32::try_from(raw).ok())
                .filter_map(|pid| reg.saved_pids.get(&pid).map(|&start| (pid, start)))
                .collect(),
            None => reg.saved_pids.iter().map(|(&p, &s)| (p, s)).collect(),
        };
        for (pid, expected_start) in candidates {
            if reg.pids.iter().any(|(existing, _)| *existing == pid) {
                continue;
            }
            if crate::linux::compositor::proc_start_ticks(pid) == Some(expected_start) {
                reg.pids.push((pid, expected_start));
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn windows(&self) -> Result<Vec<SwayWindow>> {
        // Sway may take seconds, so nobody waits for the compositor meanwhile.
        let windows = read_windows(&self.display_env().sway_socket)?;
        self.saw_windows(&windows);
        Ok(windows)
    }

    /// Retire the numbers of windows that are not among `windows`, all there are.
    #[cfg(target_os = "linux")]
    pub(crate) fn saw_windows(&self, windows: &[SwayWindow]) {
        for (id, nums) in self.elements.lock().iter_mut() {
            if !windows.iter().any(|w| w.id == *id) {
                nums.left();
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn shutdown(&self) {
        let pids: Vec<(u32, u64)> = {
            let mut reg = self.launch_registry.lock();
            reg.closing = true;
            reg.saved_pids.clear();
            std::mem::take(&mut reg.pids)
        };
        self.input.cancel_all();
        self.takeover_notify.notify_waiters();
        crate::web::expire_display(self.id);
        let to_close: Vec<i64> = self
            .dispositions
            .lock()
            .iter()
            .filter(|(_, disp)| disp.as_str() == "close")
            .map(|(&win_id, _)| win_id)
            .collect();
        {
            let mut comp = self.compositor.lock();
            for win_id in to_close {
                comp.close_window(win_id).ok();
            }
            comp.shutdown();
        }
        for (pid, expected) in pids {
            crate::linux::compositor::terminate_verified_pid(pid, expected);
        }
        fs_err::remove_dir_all(&self.profile_dir).ok();
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn shutdown(&self) {
        self.launch_registry.lock().closing = true;
        self.takeover_notify.notify_waiters();
        crate::web::expire_display(self.id);
    }
}
