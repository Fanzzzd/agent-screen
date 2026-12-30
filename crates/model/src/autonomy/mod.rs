//! The Autonomy Mode (ADR 0025): the user's standing answer to how an
//! Agent Session may take what they are using, a window, their pointer and
//! keyboard, or the front of their app. Ask is the behavior before the
//! mode existed, at every crossing. Auto takes a window that is not In Use
//! and uses the pointer and keyboard while the hands are At Rest. YOLO
//! takes them at once.
//!
//! Only the user changes the mode, in Agent Screen's own UI. Every mode is
//! stored sealed (ADR 0036), YOLO too, and stays until the user picks
//! another or presses Stop.

use crate::model::WindowId;
#[cfg(not(test))]
use crate::prelude::*;
use crate::user_activity::Hands;
use alloc::collections::BTreeSet;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Mode {
    #[default]
    Ask,
    Auto,
    Yolo,
}

impl Mode {
    /// The name agents and the log read.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Yolo => "yolo",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "ask" => Some(Self::Ask),
            "auto" => Some(Self::Auto),
            "yolo" => Some(Self::Yolo),
            _ => None,
        }
    }

    /// Whether the mode decides a crossing by itself: Auto and YOLO.
    pub fn acts(self) -> bool {
        self != Self::Ask
    }
}

/// The user's setting, saved sealed (ADR 0036). Every mode is saved,
/// YOLO too: it stays on across a lock, sleep, a user switch and a
/// restart until the user picks another mode or presses Stop.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Setting {
    pub mode: Mode,
    /// The bundle ids the user added to the Protected Apps.
    pub protected: BTreeSet<String>,
    /// Whether agents may attach to the user's physical screens (`use_display`).
    pub user_displays: bool,
    /// No restrictions: Agent Screen's blocks on Protected Apps, macOS
    /// prompts, password fields, Secure Input and Kept Windows are lifted.
    /// Saved, and on until the user turns it off: a lock, sleep, a user
    /// switch, a restart or Stop leaves it on.
    pub unrestricted: bool,
}

impl Setting {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The user picked `mode`. Only the confirmation in Settings calls it
    /// with YOLO.
    pub fn choose(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn set_user_displays(&mut self, on: bool) {
        self.user_displays = on;
    }

    pub fn set_unrestricted(&mut self, on: bool) {
        self.unrestricted = on;
    }

    /// Stop: the chord, the Input Bar's Stop or the menu's. Always Ask.
    pub fn stop(&mut self) {
        self.mode = Mode::Ask;
    }

    /// What the record holds.
    pub fn to_json(&self) -> Value {
        json!({
            "mode": self.mode.as_str(),
            "protected": self.protected.iter().collect::<Vec<_>>(),
            "allowUserDisplays": self.user_displays,
            "unrestricted": self.unrestricted,
        })
    }

    /// An unknown mode or unreadable JSON loads as Ask. So does a record
    /// whose Protected Apps can't be read, with only the built-in ones: a
    /// damaged list never leaves Auto or YOLO acting on apps the user
    /// protected. Auto and YOLO also need `protected`, as `to_json` writes
    /// it: a record without it loads as Ask with both switches off.
    pub fn from_json(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let Some(Value::Array(list)) = value.get("protected") else {
            return Self::default();
        };
        let Some(protected): Option<BTreeSet<String>> = list
            .iter()
            .map(|id| id.as_str().map(str::trim))
            .filter(|id| id != &Some(""))
            .map(|id| id.map(String::from))
            .collect()
        else {
            return Self::default();
        };
        let Some(user_displays) = (match (value.get("allowUserDisplays"), value.get("userDisplays"))
        {
            (Some(Value::Bool(v)), None | Some(Value::Bool(_))) => Some(*v),
            (None, Some(Value::Bool(v))) => Some(*v),
            (None, None) => Some(false),
            _ => None,
        }) else {
            return Self::default();
        };
        let unrestricted = match value.get("unrestricted") {
            None => false,
            Some(Value::Bool(v)) => *v,
            Some(_) => return Self::default(),
        };
        let Some(mode) = value
            .get("mode")
            .and_then(Value::as_str)
            .and_then(Mode::parse)
        else {
            return Self::default();
        };
        Self {
            mode,
            protected,
            user_displays,
            unrestricted,
        }
    }

    /// The setting for a record whose seal didn't check (ADR 0036): Ask,
    /// agents off the user's screens, restrictions on. Never Auto or YOLO,
    /// whatever `raw` says. Only the apps the user added to the Protected
    /// Apps stay, when `raw` names them: they only ever protect more.
    pub fn unsealed(raw: Option<&str>) -> Self {
        let protected = raw
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|value| match value.get("protected") {
                Some(Value::Array(list)) => Some(
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(String::from)
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default();
        Self {
            protected,
            ..Self::default()
        }
    }
}

/// Apps no mode acts on by itself, by exact bundle id.
pub const PROTECTED: &[&str] = &[
    "com.apple.systempreferences",
    "com.apple.keychainaccess",
    "com.apple.Passwords",
    "com.bitwarden.desktop",
    "com.lastpass.LastPass",
    "com.dashlane.dashlanephonefinal",
    "org.keepassxc.keepassxc",
    "in.sinew.Enpass-Desktop",
    "me.proton.pass.electron",
    "com.keepersecurity.passwordmanager",
];

/// And by prefix, for apps with one id per build.
pub const PROTECTED_PREFIXES: &[&str] = &["com.1password.", "com.agilebits."];

/// Whether the app `bundle` is a Protected App: one of the list, the app a
/// connected session's client runs in (`clients`), or one the user added.
/// An app without a bundle id is not.
pub fn protected(
    bundle: Option<&str>,
    clients: &BTreeSet<String>,
    added: &BTreeSet<String>,
) -> bool {
    let Some(bundle) = bundle.filter(|b| !b.is_empty()) else {
        return false;
    };
    PROTECTED.contains(&bundle)
        || PROTECTED_PREFIXES.iter().any(|p| bundle.starts_with(p))
        || clients.contains(bundle)
        || added.contains(bundle)
}

/// Where an Agent Session crosses into the user's territory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Crossing {
    /// One of the user's windows, for `place_window`.
    UserWindow,
    /// A window waiting on a Review Display.
    ReviewWindow,
    /// The Input Queue: the user's real pointer and keyboard.
    RealInput,
    /// Taking the front from the user's app for a front request.
    FrontHold,
    /// `via_input_method`.
    KeyboardBorrow,
}

/// What the crossing is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts the shell reports, each read on its own"
)]
pub struct Subject {
    /// The window, or the target of real input, belongs to a Protected App.
    pub protected: bool,
    /// The window is a Kept Window.
    pub kept: bool,
    /// The window is In Use.
    pub in_use: bool,
    /// The user holds a mouse button with the pointer on the window.
    pub pressed: bool,
}

impl Subject {
    pub fn requires_consent(self, unrestricted: bool) -> bool {
        !unrestricted && (self.protected || self.kept)
    }
}

/// Why the hands are not free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    /// Input within the rest time.
    Active,
    /// A mouse button or a key is held.
    ButtonHeld,
    /// An input-method composition is open.
    Composing,
    SecureInput,
    /// A macOS system prompt is in front.
    SystemPrompt,
    /// The screen is locked.
    Locked,
    /// A hold ended less than `HOLD_GAP_MS` ago.
    HoldGap,
}

impl Busy {
    /// `input_queue status`'s `waitingOn`.
    pub fn waiting_on(self) -> &'static str {
        match self {
            Self::Active | Self::ButtonHeld | Self::HoldGap => "userActive",
            Self::Composing => "composing",
            Self::SecureInput => "secureInput",
            Self::SystemPrompt => "systemPrompt",
            Self::Locked => "locked",
        }
    }
}

/// What, other than the hands, keeps a mode from opening the Input Grant
/// for a request that waits for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker {
    /// The observer that sees the user's touch isn't running: no glow, no
    /// real input.
    Observer,
    /// A loan, a restoration or a Keyboard Borrow has the pointer or the
    /// keyboard now.
    Busy,
    /// The armed hold, which keeps the user's keys during a mode's grant,
    /// could not start.
    ArmedHold,
    /// The Red Glow didn't show for a grant the mode opened, which then
    /// ended.
    Glow,
    /// Nothing proves that the Red Glow would show on every screen macOS
    /// draws on, or the lid closed or opened under it.
    GlowUnproven,
    /// There is nowhere to show the Red Glow, as while the user's displays
    /// sleep (`glow::place::Place::Nowhere`).
    NoUserScreen,
}

impl Blocker {
    /// `input_queue status`'s `waitingOn`.
    pub const fn waiting_on(self) -> &'static str {
        match self {
            Self::Observer => "observerUnavailable",
            Self::Busy => "inputBusy",
            Self::ArmedHold => "armedHoldUnavailable",
            Self::Glow => "glowUnavailable",
            Self::GlowUnproven => "glowUnproven",
            Self::NoUserScreen => "noUserScreen",
        }
    }

    /// Whether it ends the wait of the calls it blocks, where the others may
    /// clear by themselves: a request made for screens the glow can't be
    /// proven to cover must not run whenever that changes.
    pub fn ends_wait(self) -> bool {
        matches!(self, Self::GlowUnproven | Self::NoUserScreen)
    }

    /// How long until the next look. An armed hold or a glow that failed
    /// is not tried again at the monitor's fast pace.
    pub fn retry_ms(self) -> u64 {
        match self {
            Self::ArmedHold | Self::Glow | Self::GlowUnproven => ARMED_HOLD_RETRY_MS,
            Self::Observer | Self::Busy | Self::NoUserScreen => {
                crate::user_activity::WAITING_SAMPLE_MS
            }
        }
    }
}

/// The next look after an armed hold failed to start.
pub const ARMED_HOLD_RETRY_MS: u64 = 1000;
const _: () = assert!(ARMED_HOLD_RETRY_MS > crate::user_activity::WAITING_SAMPLE_MS);

/// When the mode may try to open a grant again after a blocker: neither
/// its own re-look nor the queue's other drives, such as the
/// once-a-second tick or a loan's end, start an attempt sooner. Times are
/// the caller's clock, in ms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retry {
    not_before_ms: Option<u64>,
}

impl Retry {
    /// How long until an attempt may start; 0 when it may now.
    pub fn wait_ms(&self, now_ms: u64) -> u64 {
        self.not_before_ms.map_or(0, |at| at.saturating_sub(now_ms))
    }

    /// `blocker` stopped an attempt at `now_ms`: the next waits its retry
    /// time, which this returns.
    pub fn blocked(&mut self, blocker: Blocker, now_ms: u64) -> u64 {
        let wait = blocker.retry_ms();
        self.not_before_ms = Some(now_ms + wait);
        wait
    }

    /// A grant opened, or nothing waits for the mode.
    pub fn clear(&mut self) {
        self.not_before_ms = None;
    }
}

/// What the last look found for the requests that wait for the mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeWait {
    /// The hands are not free.
    Hands(Busy),
    Blocked(Blocker),
}

impl ModeWait {
    pub fn waiting_on(self) -> &'static str {
        match self {
            Self::Hands(busy) => busy.waiting_on(),
            Self::Blocked(blocker) => blocker.waiting_on(),
        }
    }
}

/// `waitingOn` of a queued request that waits for the mode, from whether a
/// call waits on it (`attached`) and the last look. Only a look reports
/// the user's hands: a request no call waits on is driven by nothing until
/// the caller waits or retries, and one no look has reached yet is
/// pending.
pub fn mode_waiting_on(attached: bool, last: Option<ModeWait>) -> &'static str {
    match (attached, last) {
        (false, _) => "detached",
        (true, None) => "pending",
        (true, Some(wait)) => wait.waiting_on(),
    }
}

/// What keeps the mode's look from starting, as the shell finds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts the shell reports, each read on its own"
)]
pub struct Blockers {
    /// A look is already under way.
    pub looking: bool,
    pub loan_running: bool,
    pub restoring: bool,
    /// A Keyboard Borrow has the keyboard.
    pub borrowing: bool,
    /// The input observer runs.
    pub watching: bool,
    /// No screen can show the Red Glow.
    pub no_user_screen: bool,
}

/// What a mode's attempt to open the Input Grant does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenStep {
    /// Nothing waits for the mode, or the mode is Ask: no reason, no
    /// next look.
    Idle,
    /// A look under way reports and schedules what follows.
    Looking,
    /// Report the blocker and look again after `Blocker::retry_ms`.
    Blocked(Blocker),
    /// Read the hands and decide.
    Look,
}

/// `wanted`: a request a call waits on waits for the mode. A grant is never
/// opened without the observer, so its absence blocks first. Nor is one
/// opened with no user screen for the Red Glow, which would only end it.
pub fn open_step(mode: Mode, wanted: bool, blockers: Blockers) -> OpenStep {
    if !mode.acts() || !wanted {
        OpenStep::Idle
    } else if blockers.looking {
        OpenStep::Looking
    } else if !blockers.watching {
        OpenStep::Blocked(Blocker::Observer)
    } else if blockers.loan_running || blockers.restoring || blockers.borrowing {
        OpenStep::Blocked(Blocker::Busy)
    } else if blockers.no_user_screen {
        OpenStep::Blocked(Blocker::NoUserScreen)
    } else {
        OpenStep::Look
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Today's behavior for this crossing: the card, the button, the rule.
    AskPath,
    /// Now.
    Go,
    /// Until the window is no longer In Use, or the button on it is let go.
    WaitWindow,
    /// Until the hands are At Rest, or the one condition YOLO respects.
    WaitHands(Busy),
}

fn hands(result: Result<(), Busy>) -> Decision {
    match result {
        Ok(()) => Decision::Go,
        Err(busy) => Decision::WaitHands(busy),
    }
}

/// The matrix of ADR 0025, and nothing else.
pub fn decide(mode: Mode, crossing: Crossing, subject: Subject, hands_now: &Hands) -> Decision {
    let Subject {
        in_use, pressed, ..
    } = subject;
    if mode == Mode::Ask || subject.requires_consent(hands_now.unrestricted) {
        return Decision::AskPath;
    }
    // No mode moves a window while the screen is locked: In Use reads
    // nothing then, and the user may have been typing in it.
    if hands_now.locked && matches!(crossing, Crossing::UserWindow | Crossing::ReviewWindow) {
        return Decision::WaitHands(Busy::Locked);
    }
    match (crossing, mode) {
        (_, Mode::Ask) => Decision::AskPath,
        // Not yet reviewed is not unused.
        (Crossing::ReviewWindow, Mode::Auto) => Decision::AskPath,
        (Crossing::ReviewWindow, Mode::Yolo) => Decision::Go,
        (Crossing::UserWindow, Mode::Auto) if in_use || pressed => Decision::WaitWindow,
        (Crossing::UserWindow, Mode::Auto) => Decision::Go,
        (Crossing::UserWindow, Mode::Yolo) if pressed => Decision::WaitWindow,
        (Crossing::UserWindow, Mode::Yolo) => Decision::Go,
        (Crossing::RealInput | Crossing::FrontHold, Mode::Auto) => hands(hands_now.at_rest()),
        (Crossing::KeyboardBorrow, Mode::Auto) => hands(hands_now.quiet_for_borrow()),
        (Crossing::RealInput | Crossing::FrontHold | Crossing::KeyboardBorrow, Mode::Yolo) => {
            hands(hands_now.yolo_may_start())
        }
    }
}

/// Why a crossing still asks the user for approval under the current
/// Autonomy Mode (#414).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskReason {
    /// Mode is Ask.
    AskMode,
    /// Target belongs to a Protected App and `unrestricted` is off.
    ProtectedApp,
    /// User kept this window and `unrestricted` is off.
    KeptWindow,
    /// Auto still asks for windows waiting on a Review Display.
    ReviewWindowInAuto,
    /// Screen is locked; no mode moves a window while locked.
    ScreenLocked,
}

impl AskReason {
    /// Stable rule id included in agent-facing replies.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AskMode => "ask_mode",
            Self::ProtectedApp => "protected_app",
            Self::KeptWindow => "kept_window",
            Self::ReviewWindowInAuto => "review_window_in_auto",
            Self::ScreenLocked => "screen_locked",
        }
    }
}

/// Which rule prevented `decide` from proceeding automatically for this
/// crossing, if any (#414).
pub fn ask_reason(
    mode: Mode,
    crossing: Crossing,
    subject: Subject,
    hands_now: &Hands,
) -> Option<AskReason> {
    if mode == Mode::Ask {
        return Some(AskReason::AskMode);
    }
    if !hands_now.unrestricted {
        if subject.protected {
            return Some(AskReason::ProtectedApp);
        }
        if subject.kept {
            return Some(AskReason::KeptWindow);
        }
    }
    if hands_now.locked && matches!(crossing, Crossing::UserWindow | Crossing::ReviewWindow) {
        return Some(AskReason::ScreenLocked);
    }
    if mode == Mode::Auto && crossing == Crossing::ReviewWindow {
        return Some(AskReason::ReviewWindowInAuto);
    }
    None
}

/// The mode an operation on a window of `protected`'s app runs under:
/// a Protected App keeps Ask's rules in every mode.
pub fn for_target(mode: Mode, protected: bool) -> Mode {
    if protected { Mode::Ask } else { mode }
}

/// Whether what an armed hold kept may go out after a mode's grant: the
/// saved front app `front` is in front again (`front_now`), and its saved
/// focused window, when there was one, is focused in it (`focused_now`).
/// The app reporting its window alone isn't enough: after a refused
/// activation the loan's app is still in front and would get the keys.
pub fn replay_confirmed(
    front: i32,
    window: Option<u32>,
    front_now: Option<i32>,
    focused_now: Option<u32>,
) -> bool {
    front_now == Some(front) && window.is_none_or(|w| focused_now == Some(w))
}

/// How a mode's grant ends, for what its armed hold kept (#342).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantClose {
    /// A loan ran: put the pointer and front app back, then send the
    /// held events if the saved front is in front again.
    Restore,
    /// No loan ran, so nothing moved: restore nothing, but send the held
    /// events only if the saved front is still in front, as focus may
    /// have moved meanwhile.
    Verify,
    /// No saved front to check against: the held events are dropped.
    Drop,
}

/// `saved_front`: the front app saved as the grant opened; `restore`:
/// the grant's end puts it back, which only a loan that ran asks for.
pub fn grant_close(saved_front: Option<i32>, restore: bool) -> GrantClose {
    match (saved_front, restore) {
        (None, _) => GrantClose::Drop,
        (Some(_), true) => GrantClose::Restore,
        (Some(_), false) => GrantClose::Verify,
    }
}

/// How an Input Grant closes when direct User Display loans may have run.
/// When every loan in the grant was direct (`only_direct`), the user did not
/// touch the screen to cancel (`!touched`), and the armed hold captured no
/// user keystrokes (`!has_held_keys`), leave the pointer and front app where
/// the direct action left them instead of yanking them back; when held keys
/// exist, always restore the saved front so those keys are replayed safely.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "independent facts the shell reports, each named at the call site"
)]
pub fn grant_close_for_grant(
    saved_front: Option<i32>,
    restore: bool,
    only_direct: bool,
    touched: bool,
    has_held_keys: bool,
) -> GrantClose {
    let should_restore = restore && !(only_direct && !touched && !has_held_keys);
    grant_close(saved_front, should_restore)
}

/// `kVK_ANSI_Period`.
pub const PERIOD_KEYCODE: u16 = 47;
/// `CGEventFlags`' device-independent modifier bits.
pub const FLAG_SHIFT: u64 = 0x0002_0000;
pub const FLAG_CONTROL: u64 = 0x0004_0000;
pub const FLAG_OPTION: u64 = 0x0008_0000;
pub const FLAG_COMMAND: u64 = 0x0010_0000;

/// The Stop chord, ⌃⌥⌘.: Control, Option and Command with Period, and no
/// Shift.
pub fn stop_chord(keycode: u16, flags: u64) -> bool {
    let modifiers = flags & (FLAG_SHIFT | FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND);
    keycode == PERIOD_KEYCODE && modifiers == FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND
}

/// Kept Windows: those the user took back or answered Keep for. No mode
/// takes one for any Agent Session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kept(BTreeSet<WindowId>);

impl Kept {
    /// Take Back or Keep.
    pub fn keep(&mut self, window: WindowId) {
        self.0.insert(window);
    }

    /// The user handed it over themselves, or their words named it.
    pub fn release(&mut self, window: WindowId) -> bool {
        self.0.remove(&window)
    }

    /// The window closed.
    pub fn closed(&mut self, window: WindowId) {
        self.0.remove(&window);
    }

    pub fn contains(&self, window: WindowId) -> bool {
        self.0.contains(&window)
    }

    pub fn ids(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.0.iter().copied()
    }
}

#[cfg(test)]
mod tests;
