//! Unified launch coordinator domain types and state machine (OS-free).
//!
//! Tracks each app-launch attempt with typed request ownership
//! (`LaunchId`, `(display_id, display_lifetime)`, app identity/bundle/pid,
//! launch mode, and timestamps), explicit outcomes (`launched`, `unsupported`,
//! `requested_pending`, `timed_out`, `user_intervened`, `failed`), and
//! queryable bounded terminal state for ADR 0007 late-window correlation.

mod registry;
mod request;

pub use registry::LaunchCoordinator;
pub use request::LaunchRequest;

#[cfg(not(test))]
use crate::prelude::*;
use core::fmt;

use crate::model::{DisplayId, WindowId};
use crate::new_window::Owner;

/// Maximum number of settled launch requests retained in bounded history for
/// late-window correlation and diagnostics. Active requests are stored
/// separately and never evicted.
pub const KEEP: usize = crate::ended::KEEP;

/// Monotonic identifier for one launch request registered with
/// [`LaunchCoordinator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LaunchId(pub u64);

impl LaunchId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for LaunchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Canonical top-level outcome tag for a launch attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchOutcomeKind {
    /// Confirmed window placed on the display (or phone launch completed).
    Launched,
    /// App, display kind, or launch mode cannot be launched onto this display.
    Unsupported,
    /// Launch request was issued and is still awaiting settlement or a window.
    RequestedPending,
    /// Settle, process-start, slot, or late-window budget elapsed before a
    /// window appeared.
    TimedOut,
    /// The user took over, activated or used the app, took back a window, or
    /// closed the display during launch settlement.
    UserIntervened,
    /// Definite operational failure (not found, open failed, screen locked,
    /// `OmniWM` refusal, display ended, or cancelled).
    Failed,
}

impl LaunchOutcomeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launched => "launched",
            Self::Unsupported => "unsupported",
            Self::RequestedPending => "requested_pending",
            Self::TimedOut => "timed_out",
            Self::UserIntervened => "user_intervened",
            Self::Failed => "failed",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "launched" => Some(Self::Launched),
            "unsupported" => Some(Self::Unsupported),
            "requested_pending" => Some(Self::RequestedPending),
            "timed_out" => Some(Self::TimedOut),
            "user_intervened" => Some(Self::UserIntervened),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::RequestedPending)
    }

    /// Derive a typed outcome from a legacy control reply that carries only
    /// `window` presence and optional `reason`.
    pub fn from_legacy_reply(has_window: bool, reason: Option<&str>) -> Self {
        if has_window {
            return Self::Launched;
        }
        match reason {
            Some(
                "no_new_window"
                | "menus_unreadable"
                | "opened_as_tab"
                | "existing_window"
                | "reopen_needs_consent"
                | "single_instance_with_args"
                | "agents_instance_with_args"
                | "display_kind_unsupported"
                | "unsupported",
            ) => Self::Unsupported,
            Some(
                "reopen_failed"
                | "settle_timeout"
                | "timed_out"
                | "process_start_timeout"
                | "launch_slot_timeout"
                | "late_window_expired",
            ) => Self::TimedOut,
            Some(
                "user_intervened"
                | "display_takeover"
                | "user_acted_in_app"
                | "user_activated_app"
                | "window_taken_back"
                | "display_closed_by_user",
            ) => Self::UserIntervened,
            Some("failed") => Self::Failed,
            Some(
                "still_starting" | "still_opening" | "just_started" | "app_busy"
                | "undescribed_window",
            )
            | None => Self::RequestedPending,
            Some(_) => Self::RequestedPending,
        }
    }
}

/// How a confirmed [`LaunchOutcome::Launched`] produced its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchedKind {
    /// A new window opened and settled on the display.
    NewWindow,
    /// Single-instance app was already running with its window on this display.
    AlreadyRunning,
    /// Put-away (minimized, hidden, or other-Space) window recovered onto this
    /// display without asking the user.
    Recovered,
    /// Running app could not open a new window, so the URL opened in a window
    /// this display already held.
    DisplayWindow,
}

impl LaunchedKind {
    pub const fn legacy_reason(self) -> Option<&'static str> {
        match self {
            Self::NewWindow => None,
            Self::AlreadyRunning => Some("already_running"),
            Self::Recovered => Some("recovered"),
            Self::DisplayWindow => Some("display_window"),
        }
    }
}

/// Why a launch attempt is [`LaunchOutcome::Unsupported`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnsupportedReason {
    /// Target display kind does not support `launch_app` (e.g. User Display).
    DisplayKindUnsupported,
    /// Running app menus have no command that opens a plain new window.
    NoNewWindow,
    /// Running app menus could not be read or used through Accessibility.
    MenusUnreadable,
    /// App opened the requested document as a tab in an existing window.
    OpenedAsTab,
    /// Running app opened the file in a window it already had.
    ExistingWindow,
    /// Single-instance app is already running off this display while startup
    /// arguments or environment variables were requested.
    SingleInstanceWithArgs,
    /// Agents' shared browser instance is already running while startup
    /// arguments or environment variables were requested.
    AgentsInstanceWithArgs,
    /// Windowless app cannot be reopened silently because it is a Protected App
    /// or its window is Kept or was taken back by the user.
    ReopenNeedsConsent,
    /// Another explicit unsupported launch condition.
    Other(String),
}

impl UnsupportedReason {
    pub const fn legacy_reason(&self) -> &'static str {
        match self {
            Self::DisplayKindUnsupported => "display_kind_unsupported",
            Self::NoNewWindow => "no_new_window",
            Self::MenusUnreadable => "menus_unreadable",
            Self::OpenedAsTab => "opened_as_tab",
            Self::ExistingWindow => "existing_window",
            Self::SingleInstanceWithArgs => "single_instance_with_args",
            Self::AgentsInstanceWithArgs => "agents_instance_with_args",
            Self::ReopenNeedsConsent => "reopen_needs_consent",
            Self::Other(_) => "unsupported",
        }
    }
}

/// Why a launch attempt is [`LaunchOutcome::RequestedPending`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingReason {
    /// Cold-started app has not shown its first window yet; background watch
    /// stays active within `COLD_START`.
    StillStarting,
    /// Running app opening a file has not shown its window yet; late-document
    /// watch stays active within `LAUNCH_MARK_MAX`.
    StillOpening,
    /// App started moments ago by the user or another session and is not ready.
    JustStarted,
    /// Running app's New Window item is disabled (e.g. showing a modal dialog).
    AppBusy,
    /// Running app created a window but was too busy to describe it within the
    /// RPC wait; background adoption watches within `UNDESCRIBED_ADOPT`.
    UndescribedWindow,
}

impl PendingReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StillStarting => "still_starting",
            Self::StillOpening => "still_opening",
            Self::JustStarted => "just_started",
            Self::AppBusy => "app_busy",
            Self::UndescribedWindow => "undescribed_window",
        }
    }

    pub const fn watches_late_window(self) -> bool {
        matches!(
            self,
            Self::StillStarting | Self::StillOpening | Self::UndescribedWindow
        )
    }
}

/// Which budget elapsed for [`LaunchOutcome::TimedOut`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeoutStage {
    /// Timed out waiting for another session's launch of the same app bundle.
    LaunchSlot,
    /// Process did not appear within the startup discovery budget.
    ProcessStart,
    /// Synchronous settle loop elapsed before a window appeared.
    SettleWindow,
    /// Background reopen cascade exhausted all steps without a window.
    ReopenExhausted,
    /// Asynchronous late-window watch expired without a window.
    LateWindowExpired,
}

impl TimeoutStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LaunchSlot => "launch_slot_timeout",
            Self::ProcessStart => "process_start_timeout",
            Self::SettleWindow => "settle_timeout",
            Self::ReopenExhausted => "reopen_failed",
            Self::LateWindowExpired => "late_window_expired",
        }
    }
}

/// How the user intervened during launch settlement or late-window watching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserIntervention {
    /// User entered Takeover on the target display.
    DisplayTakeover,
    /// User clicked or typed in the launching app during settlement.
    UserActedInApp,
    /// User activated or claimed the app themselves.
    UserActivatedApp,
    /// User took back a window of the app from the display.
    WindowTakenBack,
    /// User closed the Agent Display during launch or late-window watch.
    DisplayClosedByUser,
}

impl UserIntervention {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DisplayTakeover => "display_takeover",
            Self::UserActedInApp => "user_acted_in_app",
            Self::UserActivatedApp => "user_activated_app",
            Self::WindowTakenBack => "window_taken_back",
            Self::DisplayClosedByUser => "display_closed_by_user",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "display_takeover" => Some(Self::DisplayTakeover),
            "user_acted_in_app" => Some(Self::UserActedInApp),
            "user_activated_app" => Some(Self::UserActivatedApp),
            "window_taken_back" => Some(Self::WindowTakenBack),
            "display_closed_by_user" => Some(Self::DisplayClosedByUser),
            _ => None,
        }
    }
}

/// Definite operational failure category for [`LaunchOutcome::Failed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    AppNotFound,
    AmbiguousApp,
    OpenFailed,
    ReservationRefused,
    ScreenLocked,
    DisplayEnded,
    AppTurnBusy,
    Cancelled,
    ProcessExited,
    Other,
}

impl FailureKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AppNotFound => "app_not_found",
            Self::AmbiguousApp => "ambiguous_app",
            Self::OpenFailed => "open_failed",
            Self::ReservationRefused => "reservation_refused",
            Self::ScreenLocked => "screen_locked",
            Self::DisplayEnded => "display_ended",
            Self::AppTurnBusy => "app_busy",
            Self::Cancelled => "cancelled",
            Self::ProcessExited => "process_exited",
            Self::Other => "failed",
        }
    }
}

/// Typed outcome of a launch attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    Launched {
        kind: LaunchedKind,
        window_id: Option<WindowId>,
        pid: Option<i32>,
        late_adopted: bool,
    },
    Unsupported {
        reason: UnsupportedReason,
    },
    RequestedPending {
        reason: PendingReason,
        awaiting_late_window: bool,
    },
    TimedOut {
        stage: TimeoutStage,
    },
    UserIntervened {
        intervention: UserIntervention,
    },
    Failed {
        kind: FailureKind,
        reason: String,
    },
}

impl LaunchOutcome {
    pub const fn kind(&self) -> LaunchOutcomeKind {
        match self {
            Self::Launched { .. } => LaunchOutcomeKind::Launched,
            Self::Unsupported { .. } => LaunchOutcomeKind::Unsupported,
            Self::RequestedPending { .. } => LaunchOutcomeKind::RequestedPending,
            Self::TimedOut { .. } => LaunchOutcomeKind::TimedOut,
            Self::UserIntervened { .. } => LaunchOutcomeKind::UserIntervened,
            Self::Failed { .. } => LaunchOutcomeKind::Failed,
        }
    }

    pub const fn as_str(&self) -> &'static str {
        self.kind().as_str()
    }

    pub const fn is_terminal(&self) -> bool {
        self.kind().is_terminal()
    }

    pub const fn legacy_reason(&self) -> Option<&'static str> {
        match self {
            Self::Launched { kind, .. } => kind.legacy_reason(),
            Self::Unsupported { reason } => Some(reason.legacy_reason()),
            Self::RequestedPending { reason, .. } => Some(reason.as_str()),
            Self::TimedOut { stage } => Some(stage.as_str()),
            Self::UserIntervened { .. } => Some("user_intervened"),
            Self::Failed { kind, .. } => Some(kind.as_str()),
        }
    }

    pub const fn intervention(&self) -> Option<UserIntervention> {
        match self {
            Self::UserIntervened { intervention } => Some(*intervention),
            _ => None,
        }
    }
}

/// Lifecycle phase of a [`LaunchRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchPhase {
    /// The synchronous launch RPC is executing and owns the bundle slot.
    InFlight,
    /// The launch RPC produced a typed outcome (either `RequestedPending`
    /// while awaiting a late window, or a terminal outcome).
    Outcome(LaunchOutcome),
}

/// How the launch interacts with the target application process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// Not yet determined whether the app was already running.
    Pending,
    /// Cold-starting a new process (or forced new instance).
    ColdStart,
    /// Asking an already-running process for a new window or document.
    RunningApp,
    /// Reopening a closed main window of a windowless running app (#413).
    Reopen { only_window: Option<WindowId> },
    /// Opening a window through the shared agents' browser instance (ADR 0022).
    AgentsBrowser,
}

/// Target application identity recorded on a launch ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchApp {
    pub name: String,
    pub path: Option<String>,
    pub bundle_id: Option<String>,
    pub pid: Option<i32>,
}

/// Specification used to register a new launch request with [`LaunchCoordinator`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub display_id: DisplayId,
    pub display_lifetime: u64,
    pub session_key: Option<String>,
    pub app: LaunchApp,
    pub target: Option<String>,
    pub mode: LaunchMode,
    pub requested_args_or_env: bool,
}

/// Why late-window eligibility on a settled launch request was revoked without
/// mutating its immutable terminal outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateWindowRevocation {
    UserIntervened(UserIntervention),
    DisplayEnded,
    ProcessExited,
}

/// Live OS process identity captured when a launch binds to a PID and
/// re-queried before authorizing late windows, preventing PID reuse from
/// authorizing an unrelated process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: i32,
    /// Kernel process start timestamp in microseconds when available.
    pub start_time_us: Option<u64>,
    /// Kernel PID incarnation/version counter when available.
    pub pid_version: Option<u32>,
    /// Live bundle or application identifier reported for `pid`.
    pub bundle_id: Option<String>,
}

impl ProcessIdentity {
    /// True only when `self` carries at least one kernel incarnation
    /// discriminator (`start_time_us` or `pid_version`) and `live` matches the
    /// same process incarnation and bundle identity.
    pub fn matches_live(&self, live: &Self) -> bool {
        if self.pid != live.pid {
            return false;
        }
        if self.start_time_us.is_none() && self.pid_version.is_none() {
            return false;
        }
        if let Some(expected) = self.start_time_us
            && live.start_time_us != Some(expected)
        {
            return false;
        }
        if let Some(expected) = self.pid_version
            && live.pid_version != Some(expected)
        {
            return false;
        }
        match (&self.bundle_id, &live.bundle_id) {
            (Some(expected), Some(live)) => expected == live,
            // macOS now and then finds no app for a running process. Only the
            // version, matched above, tells one that ran another program since.
            (Some(_), None) => self.pid_version.is_some(),
            (None, _) => true,
        }
    }

    /// True only when `self` and `other` describe the exact same process
    /// incarnation: each matches the other as a live read of it
    /// (`matches_live`), so both carry the same PID and kernel
    /// discriminators, at least one of them.
    pub fn same_incarnation(&self, other: &Self) -> bool {
        self.matches_live(other) && other.matches_live(self)
    }
}

/// Pure OS-free facts observed when a late-arriving window appears.
#[derive(Clone, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent ADR 0007 ownership facts captured at late-window evaluation"
)]
pub struct LateWindowProbe {
    pub display_id: DisplayId,
    pub display_lifetime: u64,
    pub display_live: bool,
    pub display_takeover: bool,
    pub pid: i32,
    /// Live OS process identity queried for `pid` at probe time. Late-window
    /// evaluation fails closed unless both the bound and live identities are
    /// present and match.
    pub live_process: Option<ProcessIdentity>,
    pub window_id: WindowId,
    pub now_ms: u64,
    /// True when the user acted in the app or an opener within ADR 0007's span.
    pub user_acted: bool,
    /// True when another Agent Display may have opened this window.
    pub other_display_active: bool,
    /// True when every other window of this app sits on `display_id`.
    pub only_on_display: bool,
    /// True when the window is already marked as user-owned, returned, kept, or undecided.
    pub is_user_window: bool,
    /// When the launch targeted a document file, whether this window's
    /// `AXDocument` matches that file (`Some(true)` / `Some(false)` / `None`).
    pub document_matches: Option<bool>,
    /// True when the window already existed before the launch started (and is
    /// not an eligible closed-reopenable window).
    pub was_pre_existing: bool,
}

/// Why a late-arriving window was rejected by [`LaunchCoordinator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateWindowRejection {
    NoMatchingRequest,
    DisplayEnded,
    LifetimeMismatch,
    PidMismatch,
    ProcessIdentityUnavailable,
    ProcessIdentityMismatch,
    WindowMismatch,
    UserIntervened(UserIntervention),
    UserOwnedWindow,
    Adr0007OwnerNotAgent(Owner),
    Unsupported,
    Failed,
    NotAwaitingWindow,
    Expired,
    WindowLimitReached,
    PreExistingWindow,
    DocumentMismatch,
    ProcessExited,
}

/// Result of evaluating a late-arriving window against a launch request under
/// ADR 0007 window ownership rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LateWindowVerdict {
    Accept {
        launch_id: LaunchId,
        display_id: DisplayId,
        display_lifetime: u64,
        mode: LaunchMode,
        from_timed_out: bool,
    },
    Reject(LateWindowRejection),
}

/// Error returned when [`LaunchCoordinator::try_begin`] cannot claim a bundle slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeginError {
    SlotBusy {
        holder: LaunchId,
        display_id: DisplayId,
    },
}

/// Error returned when an illegal launch state transition is attempted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchTransitionError {
    UnknownRequest {
        id: LaunchId,
    },
    AlreadyTerminal {
        id: LaunchId,
        current: LaunchOutcomeKind,
    },
    Revoked {
        id: LaunchId,
    },
    ProcessRebindMismatch {
        id: LaunchId,
    },
    EmptyFailureReason,
}

/// Resolve the final launch outcome for a polled backend (such as Linux Wayland)
/// after rechecking display closure and Takeover state post-scan.
pub const fn resolve_polled_launch(
    mapped: bool,
    display_closing: bool,
    display_takeover: bool,
) -> (
    LaunchOutcomeKind,
    Option<&'static str>,
    Option<UserIntervention>,
) {
    if display_closing {
        (LaunchOutcomeKind::Failed, Some("failed"), None)
    } else if display_takeover {
        (
            LaunchOutcomeKind::UserIntervened,
            Some("user_intervened"),
            Some(UserIntervention::DisplayTakeover),
        )
    } else if mapped {
        (LaunchOutcomeKind::Launched, None, None)
    } else {
        (
            LaunchOutcomeKind::RequestedPending,
            Some("still_starting"),
            None,
        )
    }
}

/// Normalize an app bundle path into a canonical case-insensitive slot key.
pub fn normalize_slot_key(path: &str) -> String {
    let normalized = path.trim().replace('\\', "/");
    normalized.trim_end_matches('/').to_lowercase()
}

#[cfg(test)]
mod late_window_tests;
#[cfg(test)]
mod tests;
