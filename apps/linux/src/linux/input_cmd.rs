//! Input command definitions, cancellation guards, and reply timeout sizing.

use agent_screen_model::keychord::{KeyChord, Modifiers};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Linux evdev mouse button codes (`<linux/input-event-codes.h>`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

const INPUT_REPLY_BASE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputOrigin {
    /// Sent by an MCP agent; blocked whenever Takeover is active.
    Agent,
    /// Sent by the user via the Viewer Pointer Portal; allowed only during Takeover.
    UserPortal,
}

pub(super) struct TaskCancel<'a> {
    pub(super) task: &'a AtomicBool,
    pub(super) paused: &'a AtomicBool,
    pub(super) generation: &'a AtomicU64,
    pub(super) expected_gen: u64,
    pub(super) origin: InputOrigin,
}

impl TaskCancel<'_> {
    pub(super) fn is_cancelled(&self) -> bool {
        let paused = self.paused.load(Ordering::Acquire);
        let control_mismatch = match self.origin {
            InputOrigin::Agent => paused,
            InputOrigin::UserPortal => !paused,
        };
        self.task.load(Ordering::Acquire)
            || control_mismatch
            || self.generation.load(Ordering::Acquire) != self.expected_gen
    }

    pub(super) fn check(&self) -> anyhow::Result<()> {
        if self.is_cancelled() {
            anyhow::bail!("input command cancelled");
        }
        Ok(())
    }
}

pub(super) struct CancelGuard {
    pub(super) flag: Arc<AtomicBool>,
    pub(super) disarmed: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

pub(super) fn sleep_cancellable(duration: Duration, cancel: &TaskCancel<'_>) -> bool {
    const SLICE: Duration = Duration::from_millis(10);
    let deadline = Instant::now() + duration;
    while !cancel.is_cancelled() {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(SLICE));
    }
    true
}

pub(super) fn clamped_hold_seconds(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.clamp(0.0, 10.0)
    } else {
        0.0
    }
}

pub(crate) struct PreClickCheck(Box<dyn FnOnce() -> anyhow::Result<()> + Send>);

impl PreClickCheck {
    pub(crate) fn new<F>(f: F) -> Self
    where
        F: FnOnce() -> anyhow::Result<()> + Send + 'static,
    {
        Self(Box::new(f))
    }

    pub(super) fn run(self) -> anyhow::Result<()> {
        (self.0)()
    }
}

impl std::fmt::Debug for PreClickCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreClickCheck(..)")
    }
}

pub(super) enum InputMessage {
    Task(InputTask),
    ReleaseAll,
}

pub(super) struct InputTask {
    pub(super) cmd: InputCommand,
    pub(super) reply: tokio::sync::oneshot::Sender<anyhow::Result<()>>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) expected_gen: u64,
    pub(super) origin: InputOrigin,
}

#[derive(Debug)]
pub(crate) enum InputCommand {
    Click {
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        modifiers: Modifiers,
    },
    GuardedClick {
        x: f64,
        y: f64,
        button: MouseButton,
        pre_check: PreClickCheck,
    },
    Move {
        x: f64,
        y: f64,
        modifiers: Modifiers,
    },
    MouseDown {
        x: Option<f64>,
        y: Option<f64>,
        modifiers: Modifiers,
    },
    MouseUp {
        x: Option<f64>,
        y: Option<f64>,
        modifiers: Modifiers,
    },
    PortalButton {
        x: f64,
        y: f64,
        button: MouseButton,
        pressed: bool,
        modifiers: Modifiers,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        modifiers: Modifiers,
    },
    Scroll {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: Modifiers,
    },
    Key {
        chords: Vec<KeyChord>,
    },
    HoldKey {
        chord: KeyChord,
        seconds: f64,
    },
    TypeText {
        text: String,
    },
}

impl InputCommand {
    pub(super) fn effect(&self) -> Option<agent_screen_model::numbers::Sent> {
        use crate::linux::atspi_format::key_sent;
        use agent_screen_model::numbers::Sent;
        match self {
            Self::Click { x, y, .. }
            | Self::GuardedClick { x, y, .. }
            | Self::PortalButton {
                x,
                y,
                pressed: true,
                ..
            } => Some(Sent::Click((*x, *y))),
            Self::MouseDown {
                x: Some(x),
                y: Some(y),
                ..
            } => Some(Sent::Click((*x, *y))),
            Self::MouseDown { .. } | Self::Drag { .. } => Some(Sent::Navigate),
            Self::Scroll { .. } => Some(Sent::Scroll),
            Self::Key { chords } => key_sent(chords),
            Self::HoldKey { chord, .. } => key_sent(&[*chord]),
            Self::TypeText { text } => {
                agent_screen_model::keychord::text_navigates(text).then_some(Sent::Navigate)
            }
            _ => None,
        }
    }

    /// Reply timeout covering the command's own sleep schedule plus I/O headroom,
    /// without truncating legitimate long inputs; a stalled compositor still trips
    /// `INPUT_IO_TIMEOUT` inside `flush()`.
    pub(super) fn reply_timeout(&self) -> Duration {
        let extra = match self {
            Self::Click { count, .. } => {
                Duration::from_millis(u64::from((*count).max(1)).saturating_mul(60))
            }
            Self::HoldKey { seconds, .. } => {
                Duration::from_secs_f64(clamped_hold_seconds(*seconds))
            }
            Self::TypeText { text } => {
                let chars = u64::try_from(text.chars().count()).unwrap_or(0);
                Duration::from_millis(chars.saturating_mul(20))
            }
            Self::Key { chords } => {
                let count = u64::try_from(chords.len()).unwrap_or(0);
                Duration::from_millis(count.saturating_mul(60))
            }
            _ => Duration::ZERO,
        };
        INPUT_REPLY_BASE_TIMEOUT.saturating_add(extra)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    pub(crate) const ALL: [Self; 3] = [Self::Left, Self::Right, Self::Middle];

    pub(crate) fn bit(self) -> u8 {
        match self {
            Self::Left => 1 << 0,
            Self::Right => 1 << 1,
            Self::Middle => 1 << 2,
        }
    }

    pub(crate) fn parse(name: &str) -> Self {
        match name {
            "right" => Self::Right,
            "middle" => Self::Middle,
            _ => Self::Left,
        }
    }

    pub(super) const fn evdev(self) -> u32 {
        match self {
            Self::Left => BTN_LEFT,
            Self::Right => BTN_RIGHT,
            Self::Middle => BTN_MIDDLE,
        }
    }
}
