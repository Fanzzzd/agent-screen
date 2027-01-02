//! Input command definitions, cancellation guards, and reply timeout sizing.

use crate::linux::elements::{Elements, Outgoing};
use agent_screen_model::keychord::{KeyChord, Keymap, Modifiers, navigates_on};
use agent_screen_model::numbers::Sent;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant};

/// Linux evdev mouse button codes (`<linux/input-event-codes.h>`).
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;

const INPUT_REPLY_BASE_TIMEOUT: Duration = Duration::from_secs(10);

/// How often a wait on the input thread looks for its cancellation.
pub(crate) const CANCEL_SLICE: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputOrigin {
    /// Sent by an MCP agent; blocked whenever Takeover is active.
    Agent,
    /// Sent by the user via the Viewer Pointer Portal; allowed only during Takeover.
    UserPortal,
}

pub(crate) struct TaskCancel<'a> {
    pub(crate) task: &'a AtomicBool,
    pub(crate) paused: &'a AtomicBool,
    pub(crate) generation: &'a AtomicU64,
    pub(crate) expected_gen: u64,
    pub(crate) origin: InputOrigin,
}

impl TaskCancel<'_> {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.task.load(Ordering::Acquire) || self.control_ended()
    }

    /// Whether all input was cancelled, not this command alone.
    pub(crate) fn control_ended(&self) -> bool {
        let paused = self.paused.load(Ordering::Acquire);
        let control_mismatch = match self.origin {
            InputOrigin::Agent => paused,
            InputOrigin::UserPortal => !paused,
        };
        control_mismatch || self.generation.load(Ordering::Acquire) != self.expected_gen
    }

    pub(crate) fn check(&self) -> anyhow::Result<()> {
        if self.is_cancelled() {
            anyhow::bail!("input command cancelled");
        }
        Ok(())
    }

    /// Ends once the command is cancelled.
    pub(crate) async fn cancelled(&self) {
        while !self.is_cancelled() {
            tokio::time::sleep(CANCEL_SLICE).await;
        }
    }
}

/// How an agent's action found its display when it began. It tells whether the
/// user has taken over since, even if they have handed back by now.
#[derive(Clone)]
pub(crate) struct ControlWatch {
    pub(super) paused: Arc<AtomicBool>,
    pub(super) generation: Arc<AtomicU64>,
    pub(super) expected_gen: u64,
}

impl ControlWatch {
    /// What cancels one step of the action, which `task` ends on its own.
    pub(crate) fn cancel<'a>(&'a self, task: &'a AtomicBool) -> TaskCancel<'a> {
        TaskCancel {
            task,
            paused: &self.paused,
            generation: &self.generation,
            expected_gen: self.expected_gen,
            origin: InputOrigin::Agent,
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.cancel(&AtomicBool::new(false)).is_cancelled()
    }
}

/// Sets `flag` when dropped, unless disarmed: nobody waits for the work any more.
pub(crate) struct CancelGuard {
    pub(crate) flag: Arc<AtomicBool>,
    pub(crate) disarmed: bool,
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

pub(super) fn sleep_cancellable(duration: Duration, cancel: &TaskCancel<'_>) -> bool {
    let deadline = Instant::now() + duration;
    while !cancel.is_cancelled() {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(CANCEL_SLICE));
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

/// Where a click on an element goes, already counted as on its way.
pub(crate) struct Aimed {
    pub(crate) at: (f64, f64),
    pub(crate) out: Outgoing,
}

type Look = dyn FnOnce(&TaskCancel<'_>) -> anyhow::Result<Aimed> + Send;

/// The last look at an element, taken when its click's turn comes: where it
/// is by then, or why it must not be clicked. It holds up the input thread,
/// so it must end by itself soon, and at once when cancelled.
pub(crate) struct Aim(Box<Look>);

impl Aim {
    pub(crate) fn new<F>(f: F) -> Self
    where
        F: FnOnce(&TaskCancel<'_>) -> anyhow::Result<Aimed> + Send + 'static,
    {
        Self(Box::new(f))
    }

    fn take(self, cancel: &TaskCancel<'_>) -> anyhow::Result<Aimed> {
        (self.0)(cancel)
    }
}

impl std::fmt::Debug for Aim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Aim(..)")
    }
}

/// What must come true right before a command goes out, or why it must not go.
/// Like an [`Aim`], it must end soon, and at once when cancelled.
pub(crate) type Ready = Box<dyn FnOnce(&TaskCancel<'_>) -> anyhow::Result<()> + Send>;

/// What carries input to the compositor.
pub(crate) trait Device {
    /// Send `cmd`, or nothing if it is cancelled by now.
    fn execute(&mut self, cmd: InputCommand, cancel: &TaskCancel<'_>) -> anyhow::Result<()>;

    /// Whether any event went out since the last command began: a motion, a
    /// key, a button, a held modifier or the wheel.
    fn sent_any(&self) -> bool;

    /// Release what the last command pressed and still holds, and nothing
    /// that an earlier one left held.
    fn roll_back(&mut self);

    /// Release every key, mouse button and modifier, whoever pressed it.
    fn release_held_state(&mut self);
}

/// What a display's pointer and keyboard hold down, as sent: a compositor that
/// stalls still gets it. Like the compositor, it counts each button's presses,
/// so a click during a hold does not end the hold.
#[derive(Debug, Default)]
pub(crate) struct Held {
    buttons: [u8; MouseButton::ALL.len()],
    pub(super) mods: u32,
    /// What of it earlier commands left held.
    kept_buttons: [u8; MouseButton::ALL.len()],
    pub(super) kept_mods: u32,
}

impl Held {
    /// The next command begins: what is held now is not its own.
    pub(crate) fn begin(&mut self) {
        self.kept_buttons = self.buttons;
        self.kept_mods = self.mods;
    }

    /// Nothing is to stay held.
    pub(crate) fn keep_nothing(&mut self) {
        self.kept_buttons = Default::default();
        self.kept_mods = 0;
    }

    pub(crate) fn button(&mut self, button: MouseButton, pressed: bool) {
        let held = &mut self.buttons[button as usize];
        *held = if pressed {
            held.saturating_add(1)
        } else {
            held.saturating_sub(1)
        };
        let kept = &mut self.kept_buttons[button as usize];
        *kept = (*kept).min(*held);
    }

    /// The modifiers to put back, if the command changed them.
    pub(super) fn mods_to_restore(&self) -> Option<u32> {
        (self.mods != self.kept_mods).then_some(self.kept_mods)
    }

    /// The command's own presses that are still held, one entry for each.
    pub(crate) fn own(&self) -> Vec<MouseButton> {
        let presses = |button: MouseButton| {
            let count = self.buttons[button as usize] - self.kept_buttons[button as usize];
            std::iter::repeat_n(button, count.into())
        };
        MouseButton::ALL.into_iter().flat_map(presses).collect()
    }

    #[cfg(test)]
    pub(crate) fn is_down(&self, button: MouseButton) -> bool {
        self.buttons[button as usize] > 0
    }
}

/// Send one command. While it goes out, no element number vouches for the
/// view it may leave; its `Outgoing` counts it before the caller hears back,
/// unless it failed with nothing sent. `lands` says which window a click at a
/// point goes to. Like an [`Aim`], it must end soon, and at once when cancelled.
pub(super) fn deliver(
    device: &mut impl Device,
    cmd: InputCommand,
    cancel: &TaskCancel<'_>,
    pointer: Option<(f64, f64)>,
    elements: &Elements,
    lands: impl Fn((f64, f64), &TaskCancel<'_>) -> Option<i64>,
) -> anyhow::Result<()> {
    let (cmd, out) = if let InputCommand::GuardedClick { button, aim } = cmd {
        let Aimed { at: (x, y), out } = aim.take(cancel)?;
        if let Err(why) = cancel.check() {
            out.withdraw();
            return Err(why);
        }
        let click = InputCommand::Click {
            x,
            y,
            button,
            count: 1,
            modifiers: Modifiers::default(),
        };
        (click, Some(out))
    } else {
        let out = cmd.effect(pointer).map(|what| {
            let hit = match what {
                Sent::Click(at) => lands(at, cancel),
                _ => None,
            };
            elements.outgoing(what, hit)
        });
        (cmd, out)
    };
    let result = device.execute(cmd, cancel);
    if cancel.control_ended() {
        // The app also sees an earlier command's button come up.
        device.release_held_state();
    } else if result.is_err() || cancel.is_cancelled() {
        device.roll_back();
    }
    if result.is_err()
        && !device.sent_any()
        && let Some(out) = out
    {
        out.withdraw();
    }
    result
}

/// A command's result, and what its caller takes it with. A caller that is
/// gone by then drops it instead.
pub(super) type Reply = (anyhow::Result<()>, SyncSender<()>);

/// Give a command its result. A press belongs to its caller only once they
/// took the result; until then no other command runs, so that one nobody took
/// can be undone alone.
pub(super) fn hand_over(
    device: &mut impl Device,
    result: anyhow::Result<()>,
    leaves_held: bool,
    reply: tokio::sync::oneshot::Sender<Reply>,
    cancel: &TaskCancel<'_>,
    elements: &Elements,
) {
    let pressed = leaves_held && result.is_ok();
    let (take, taken) = std::sync::mpsc::sync_channel(1);
    // One that cannot be sent is dropped, and with it `take`.
    reply.send((result, take)).ok();
    if !pressed {
        return;
    }
    loop {
        match taken.recv_timeout(CANCEL_SLICE) {
            Ok(()) => return,
            Err(RecvTimeoutError::Disconnected) => {
                // The app sees the button come up.
                let _out = elements.outgoing(Sent::Navigate, None);
                device.roll_back();
                return;
            }
            // Whoever ended control also has everything released.
            Err(RecvTimeoutError::Timeout) if cancel.control_ended() => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

pub(super) enum InputMessage {
    Task(InputTask),
    ReleaseAll,
}

pub(super) struct InputTask {
    pub(super) ready: Option<Ready>,
    pub(super) cmd: InputCommand,
    pub(super) reply: tokio::sync::oneshot::Sender<Reply>,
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
        button: MouseButton,
        aim: Aim,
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
    /// Whether it leaves a button held for the commands after it.
    pub(super) fn leaves_held(&self) -> bool {
        matches!(
            self,
            Self::MouseDown { .. } | Self::PortalButton { pressed: true, .. }
        )
    }

    /// What the display's element numbers hear of this input, with the
    /// pointer at `pointer`.
    pub(super) fn effect(&self, pointer: Option<(f64, f64)>) -> Option<Sent> {
        match self {
            Self::Click { x, y, .. } | Self::PortalButton { x, y, .. } => {
                Some(Sent::Click((*x, *y)))
            }
            Self::MouseDown { x, y, .. } | Self::MouseUp { x, y, .. } => {
                let at = x.zip(*y).or(pointer);
                Some(at.map_or(Sent::Navigate, Sent::Click))
            }
            Self::Drag { .. } | Self::GuardedClick { .. } => Some(Sent::Navigate),
            Self::Scroll { .. } => Some(Sent::Scroll),
            Self::Key { chords } => key_sent(chords),
            Self::HoldKey { chord, .. } => key_sent(&[*chord]),
            Self::TypeText { text } => {
                agent_screen_model::keychord::text_navigates(text).then_some(Sent::Navigate)
            }
            Self::Move { .. } => None,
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

fn key_sent(chords: &[KeyChord]) -> Option<Sent> {
    let shown = chords.iter().any(|c| navigates_on(*c, Keymap::Pc));
    shown.then_some(Sent::Navigate)
}
