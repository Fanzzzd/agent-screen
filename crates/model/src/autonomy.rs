//! The Autonomy Mode (ADR 0025): the user's standing answer to how an
//! Agent Session may take what they are using, a window, their pointer and
//! keyboard, or the front of their app. Ask is the behavior before the
//! mode existed, at every crossing. Auto takes a window that is not In Use
//! and uses the pointer and keyboard while the hands are At Rest. YOLO
//! takes them at once.
//!
//! Only the user changes the mode, in Agent Screen's own UI. Ask and Auto
//! are stored; YOLO lives in memory and ends with the sitting.

use crate::model::WindowId;
use crate::user_activity::Hands;
use serde_json::{Value, json};
use std::collections::BTreeSet;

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
            Mode::Ask => "ask",
            Mode::Auto => "auto",
            Mode::Yolo => "yolo",
        }
    }

    pub fn parse(name: &str) -> Option<Mode> {
        match name {
            "ask" => Some(Mode::Ask),
            "auto" => Some(Mode::Auto),
            "yolo" => Some(Mode::Yolo),
            _ => None,
        }
    }

    /// Whether the mode decides a crossing by itself: Auto and YOLO.
    pub fn acts(self) -> bool {
        self != Mode::Ask
    }
}

/// What is stored: never YOLO.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Base {
    #[default]
    Ask,
    Auto,
}

impl Base {
    pub fn mode(self) -> Mode {
        match self {
            Base::Ask => Mode::Ask,
            Base::Auto => Mode::Auto,
        }
    }
}

/// Why YOLO ended, for one line of copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YoloEnd {
    Locked,
    Slept,
    SwitchedOut,
    Restarted,
    Stopped,
}

impl YoloEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            YoloEnd::Locked => "locked",
            YoloEnd::Slept => "slept",
            YoloEnd::SwitchedOut => "switchedOut",
            YoloEnd::Restarted => "restarted",
            YoloEnd::Stopped => "stopped",
        }
    }

    pub fn parse(name: &str) -> Option<YoloEnd> {
        match name {
            "locked" => Some(YoloEnd::Locked),
            "slept" => Some(YoloEnd::Slept),
            "switchedOut" => Some(YoloEnd::SwitchedOut),
            "restarted" => Some(YoloEnd::Restarted),
            "stopped" => Some(YoloEnd::Stopped),
            _ => None,
        }
    }

    /// YOLO ended by itself, which Settings says once: not on Stop, which
    /// the user did.
    pub fn by_itself(self) -> bool {
        self != YoloEnd::Stopped
    }
}

/// The user's setting.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Setting {
    pub base: Base,
    /// Memory only.
    pub yolo: bool,
    pub yolo_ended: Option<YoloEnd>,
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
        if self.yolo {
            Mode::Yolo
        } else {
            self.base.mode()
        }
    }

    /// The user picked `mode`. YOLO keeps the stored mode under it; only
    /// the confirmation in Settings calls it with YOLO.
    pub fn choose(&mut self, mode: Mode) {
        match mode {
            Mode::Ask | Mode::Auto => {
                self.base = if mode == Mode::Ask {
                    Base::Ask
                } else {
                    Base::Auto
                };
                self.yolo = false;
                self.yolo_ended = None;
            }
            Mode::Yolo => {
                self.yolo = true;
                self.yolo_ended = None;
            }
        }
    }

    pub fn set_user_displays(&mut self, on: bool) {
        self.user_displays = on;
    }

    pub fn set_unrestricted(&mut self, on: bool) {
        self.unrestricted = on;
    }

    /// Stop: the chord, the Input Bar's Stop or the menu's. Always Ask.
    pub fn stop(&mut self) {
        if self.yolo {
            self.yolo_ended = Some(YoloEnd::Stopped);
        }
        self.yolo = false;
        self.base = Base::Ask;
    }

    /// YOLO ended by itself: the stored mode applies again. False when it
    /// was not on.
    pub fn end_yolo(&mut self, why: YoloEnd) -> bool {
        if !self.yolo {
            return false;
        }
        self.yolo = false;
        self.yolo_ended = Some(why);
        true
    }

    /// YOLO comes back on after Agent Screen's own update restart (ADR
    /// 0037), as the user left it: on, with the stored mode under it. The
    /// record it writes is the one it wrote while YOLO was on before.
    pub fn resume_yolo(&mut self) {
        self.yolo = true;
        self.yolo_ended = None;
    }

    /// What the file holds. `yolo` is never written: while it is on the
    /// file says it ended on a restart, which a clean end overwrites, so
    /// after a crash or an update that line is true.
    pub fn to_json(&self) -> Value {
        let ended = if self.yolo {
            Some(YoloEnd::Restarted)
        } else {
            self.yolo_ended
        };
        json!({
            "mode": self.base.mode().as_str(),
            "protected": self.protected.iter().collect::<Vec<_>>(),
            "yoloEnded": ended.map(YoloEnd::as_str),
            "allowUserDisplays": self.user_displays,
            "unrestricted": self.unrestricted,
        })
    }

    /// A file that says YOLO, an unknown mode or unreadable JSON loads as
    /// Ask. So does one whose Protected Apps can't be read, with only the
    /// built-in ones: a damaged list never leaves Auto acting on apps the
    /// user protected. Auto also needs its whole record, as `to_json`
    /// writes it: a file missing `protected` or `yoloEnded`, or with
    /// `yoloEnded` unreadable, loads as Ask.
    pub fn from_json(text: &str) -> Setting {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Setting::default();
        };
        let protected: Option<BTreeSet<String>> = match value.get("protected") {
            None => Some(BTreeSet::new()),
            Some(Value::Array(list)) => list
                .iter()
                .map(|id| id.as_str().map(str::trim))
                .filter(|id| id != &Some(""))
                .map(|id| id.map(String::from))
                .collect(),
            Some(_) => None,
        };
        let Some(protected) = protected else {
            return Setting::default();
        };
        let user_displays = match (value.get("allowUserDisplays"), value.get("userDisplays")) {
            (Some(Value::Bool(v)), None | Some(Value::Bool(_))) => Some(*v),
            (None, Some(Value::Bool(v))) => Some(*v),
            (None, None) => Some(false),
            _ => None,
        };
        let unrestricted = match value.get("unrestricted") {
            None => false,
            Some(Value::Bool(v)) => *v,
            Some(_) => return Setting::default(),
        };
        let Some(user_displays) = user_displays else {
            return Setting::default();
        };
        let Some(mode_str) = value.get("mode").and_then(Value::as_str) else {
            return Setting::default();
        };
        if !matches!(mode_str, "ask" | "auto" | "yolo") {
            return Setting::default();
        }
        let yolo_ended = match value.get("yoloEnded") {
            None => None,
            Some(Value::Null) => Some(None),
            Some(Value::String(end)) => match YoloEnd::parse(end) {
                Some(parsed) => Some(Some(parsed)),
                None => return Setting::default(),
            },
            Some(_) => return Setting::default(),
        };
        let whole = value.get("protected").is_some() && yolo_ended.is_some();
        let base = match mode_str {
            "auto" if whole => Base::Auto,
            _ => Base::Ask,
        };
        let user_displays = matches!(mode_str, "ask" | "auto") && whole && user_displays;
        let unrestricted = matches!(mode_str, "ask" | "auto") && whole && unrestricted;
        let yolo_ended = yolo_ended.flatten();
        Setting {
            base,
            yolo: false,
            yolo_ended,
            protected,
            user_displays,
            unrestricted,
        }
    }

    /// The setting for a record whose seal didn't check (ADR 0036): Ask,
    /// agents off the user's screens, restrictions on, YOLO off. Only the
    /// apps the user added to the Protected Apps stay, when `raw` names
    /// them: they only ever protect more.
    pub fn unsealed(raw: Option<&str>) -> Setting {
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
        Setting {
            protected,
            ..Setting::default()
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
            Busy::Active | Busy::ButtonHeld | Busy::HoldGap => "userActive",
            Busy::Composing => "composing",
            Busy::SecureInput => "secureInput",
            Busy::SystemPrompt => "systemPrompt",
            Busy::Locked => "locked",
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
}

impl Blocker {
    /// `input_queue status`'s `waitingOn`.
    pub fn waiting_on(self) -> &'static str {
        match self {
            Blocker::Observer => "observerUnavailable",
            Blocker::Busy => "inputBusy",
            Blocker::ArmedHold => "armedHoldUnavailable",
            Blocker::Glow => "glowUnavailable",
        }
    }

    /// How long until the next look. An armed hold or a glow that failed
    /// is not tried again at the monitor's fast pace.
    pub fn retry_ms(self) -> u64 {
        match self {
            Blocker::ArmedHold | Blocker::Glow => ARMED_HOLD_RETRY_MS,
            Blocker::Observer | Blocker::Busy => crate::user_activity::WAITING_SAMPLE_MS,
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
            ModeWait::Hands(busy) => busy.waiting_on(),
            ModeWait::Blocked(blocker) => blocker.waiting_on(),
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
pub struct Blockers {
    /// A look is already under way.
    pub looking: bool,
    pub loan_running: bool,
    pub restoring: bool,
    /// A Keyboard Borrow has the keyboard.
    pub borrowing: bool,
    /// The input observer runs.
    pub watching: bool,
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
/// opened without the observer, so its absence blocks first.
pub fn open_step(mode: Mode, wanted: bool, blockers: Blockers) -> OpenStep {
    if !mode.acts() || !wanted {
        OpenStep::Idle
    } else if blockers.looking {
        OpenStep::Looking
    } else if !blockers.watching {
        OpenStep::Blocked(Blocker::Observer)
    } else if blockers.loan_running || blockers.restoring || blockers.borrowing {
        OpenStep::Blocked(Blocker::Busy)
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
        protected,
        kept,
        in_use,
        pressed,
    } = subject;
    if mode == Mode::Ask || (!hands_now.unrestricted && (protected || kept)) {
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
            AskReason::AskMode => "ask_mode",
            AskReason::ProtectedApp => "protected_app",
            AskReason::KeptWindow => "kept_window",
            AskReason::ReviewWindowInAuto => "review_window_in_auto",
            AskReason::ScreenLocked => "screen_locked",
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

    /// Forget the windows not in `open`.
    pub fn retain_open(&mut self, open: &BTreeSet<WindowId>) {
        self.0.retain(|w| open.contains(w));
    }

    pub fn contains(&self, window: WindowId) -> bool {
        self.0.contains(&window)
    }

    pub fn ids(&self) -> impl Iterator<Item = WindowId> + '_ {
        self.0.iter().copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsealed_setting_is_ask_with_every_switch_off_and_the_users_apps_kept() {
        let raw = r#"{"mode":"auto","protected":["com.example.bank"," ",7],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#;
        let setting = Setting::unsealed(Some(raw));
        assert_eq!(setting.mode(), Mode::Ask);
        assert_eq!(setting.base, Base::Ask);
        assert!(!setting.yolo && !setting.user_displays && !setting.unrestricted);
        assert_eq!(setting.yolo_ended, None);
        assert_eq!(
            setting.protected.iter().collect::<Vec<_>>(),
            ["com.example.bank"]
        );
        for raw in [
            None,
            Some("not json"),
            Some(r#"{"protected":"x"}"#),
            Some("[]"),
        ] {
            assert_eq!(Setting::unsealed(raw), Setting::default(), "{raw:?}");
        }
    }

    #[test]
    fn resumed_yolo_writes_what_yolo_wrote_before_the_restart() {
        let mut before = Setting::default();
        before.choose(Mode::Auto);
        before.choose(Mode::Yolo);
        let on_disk = before.to_json();
        assert_eq!(on_disk["yoloEnded"], "restarted");
        assert_eq!(on_disk["mode"], "auto");

        // The next launch reads the record without YOLO, then resumes it.
        let mut after = Setting::from_json(&on_disk.to_string());
        assert_eq!(after.mode(), Mode::Auto);
        assert_eq!(after.yolo_ended, Some(YoloEnd::Restarted));
        after.resume_yolo();
        assert_eq!(after.mode(), Mode::Yolo);
        assert_eq!(after.yolo_ended, None);
        // The record never says YOLO, and a plain quit still reads as a
        // restart that ended it.
        assert_eq!(after.to_json(), on_disk);
        assert_eq!(after, before);
    }

    #[test]
    fn held_keys_go_out_only_to_the_saved_front_even_with_no_loan() {
        // A loan ran: the front comes back, then is checked.
        assert_eq!(grant_close(Some(7), true), GrantClose::Restore);
        // The grant ended before its first loan: nothing to put back, but
        // the keys held meanwhile go only to the saved front.
        assert_eq!(grant_close(Some(7), false), GrantClose::Verify);
        assert!(replay_confirmed(7, Some(3), Some(7), Some(3)));
        assert!(!replay_confirmed(7, Some(3), Some(9), Some(3)));
        assert!(!replay_confirmed(7, Some(3), Some(7), Some(4)));
        // No front saved: nothing to check the keys against.
        assert_eq!(grant_close(None, false), GrantClose::Drop);
        assert_eq!(grant_close(None, true), GrantClose::Drop);
    }
    use crate::user_activity::{HOLD_GAP_MS, REST_MS, Sample, Tracker};

    const ALL: [Crossing; 5] = [
        Crossing::UserWindow,
        Crossing::ReviewWindow,
        Crossing::RealInput,
        Crossing::FrontHold,
        Crossing::KeyboardBorrow,
    ];

    fn sample(idle_ms: u64) -> Sample {
        Sample {
            now_ms: 100_000,
            idle_ms,
            ..Sample::default()
        }
    }

    fn hands_of(sample: Sample) -> Hands {
        let mut t = Tracker::default();
        t.observe(&sample);
        t.hands(sample.now_ms)
    }

    fn rested() -> Hands {
        hands_of(sample(60_000))
    }

    fn free() -> Subject {
        Subject::default()
    }

    fn used() -> Subject {
        Subject {
            in_use: true,
            ..Subject::default()
        }
    }

    #[test]
    fn ask_takes_todays_path_at_every_crossing() {
        for crossing in ALL {
            for subject in [free(), used()] {
                for h in [rested(), hands_of(sample(0))] {
                    assert_eq!(decide(Mode::Ask, crossing, subject, &h), Decision::AskPath);
                }
            }
        }
    }

    #[test]
    fn auto_takes_a_window_not_in_use_and_waits_for_one_in_use() {
        let busy = hands_of(sample(0));
        assert_eq!(
            decide(Mode::Auto, Crossing::UserWindow, free(), &busy),
            Decision::Go
        );
        assert_eq!(
            decide(Mode::Auto, Crossing::UserWindow, used(), &rested()),
            Decision::WaitWindow
        );
    }

    #[test]
    fn no_mode_takes_a_window_while_the_screen_is_locked() {
        let locked = hands_of(Sample {
            locked: true,
            ..sample(60_000)
        });
        for mode in [Mode::Auto, Mode::Yolo] {
            for crossing in [Crossing::UserWindow, Crossing::ReviewWindow] {
                let d = decide(mode, crossing, free(), &locked);
                assert!(
                    d == Decision::WaitHands(Busy::Locked) || d == Decision::AskPath,
                    "{mode:?} {crossing:?}: {d:?}"
                );
            }
            assert_eq!(
                decide(mode, Crossing::UserWindow, free(), &locked),
                Decision::WaitHands(Busy::Locked)
            );
        }
    }

    #[test]
    fn yolo_takes_a_window_in_use() {
        assert_eq!(
            decide(
                Mode::Yolo,
                Crossing::UserWindow,
                used(),
                &hands_of(sample(0))
            ),
            Decision::Go
        );
    }

    #[test]
    fn a_held_button_makes_yolo_wait_for_a_window() {
        let pressed = Subject {
            in_use: true,
            pressed: true,
            ..Subject::default()
        };
        for mode in [Mode::Auto, Mode::Yolo] {
            assert_eq!(
                decide(mode, Crossing::UserWindow, pressed, &rested()),
                Decision::WaitWindow
            );
        }
    }

    #[test]
    fn no_mode_takes_a_kept_window() {
        let kept = Subject {
            kept: true,
            ..Subject::default()
        };
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            for crossing in [Crossing::UserWindow, Crossing::ReviewWindow] {
                assert_eq!(decide(mode, crossing, kept, &rested()), Decision::AskPath);
            }
        }
    }

    #[test]
    fn no_mode_takes_a_protected_apps_window_or_sends_real_input_into_it() {
        let protected = Subject {
            protected: true,
            ..Subject::default()
        };
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            for crossing in ALL {
                assert_eq!(
                    decide(mode, crossing, protected, &rested()),
                    Decision::AskPath
                );
            }
        }
    }

    #[test]
    fn only_yolo_moves_a_review_displays_window() {
        assert_eq!(
            decide(Mode::Auto, Crossing::ReviewWindow, free(), &rested()),
            Decision::AskPath
        );
        assert_eq!(
            decide(Mode::Yolo, Crossing::ReviewWindow, free(), &rested()),
            Decision::Go
        );
        assert_eq!(
            ask_reason(Mode::Yolo, Crossing::ReviewWindow, free(), &rested()),
            None
        );
        assert_eq!(
            ask_reason(Mode::Auto, Crossing::ReviewWindow, free(), &rested()),
            Some(AskReason::ReviewWindowInAuto)
        );
        assert_eq!(
            ask_reason(Mode::Ask, Crossing::ReviewWindow, free(), &rested()),
            Some(AskReason::AskMode)
        );
        let kept = Subject {
            kept: true,
            ..free()
        };
        assert_eq!(
            ask_reason(Mode::Yolo, Crossing::ReviewWindow, kept, &rested()),
            Some(AskReason::KeptWindow)
        );
        let unrestricted = Hands {
            unrestricted: true,
            ..rested()
        };
        assert_eq!(
            decide(Mode::Yolo, Crossing::ReviewWindow, kept, &unrestricted),
            Decision::Go
        );
        assert_eq!(
            ask_reason(Mode::Yolo, Crossing::ReviewWindow, kept, &unrestricted),
            None
        );
        let locked = Hands {
            locked: true,
            ..unrestricted
        };
        assert_eq!(
            ask_reason(Mode::Yolo, Crossing::ReviewWindow, free(), &locked),
            Some(AskReason::ScreenLocked)
        );
    }

    #[test]
    fn auto_opens_real_input_only_at_rest() {
        assert_eq!(
            decide(Mode::Auto, Crossing::RealInput, free(), &rested()),
            Decision::Go
        );
        assert_eq!(
            decide(
                Mode::Auto,
                Crossing::RealInput,
                free(),
                &hands_of(sample(REST_MS - 1))
            ),
            Decision::WaitHands(Busy::Active)
        );
        let held = Sample {
            button_down: true,
            ..sample(60_000)
        };
        assert_eq!(
            decide(Mode::Auto, Crossing::RealInput, free(), &hands_of(held)),
            Decision::WaitHands(Busy::ButtonHeld)
        );
    }

    #[test]
    fn yolo_opens_real_input_at_once_but_respects_secure_input_prompts_and_lock() {
        assert_eq!(
            decide(
                Mode::Yolo,
                Crossing::RealInput,
                free(),
                &hands_of(sample(0))
            ),
            Decision::Go
        );
        let composing = Sample {
            composing: true,
            ..sample(0)
        };
        assert_eq!(
            decide(
                Mode::Yolo,
                Crossing::RealInput,
                free(),
                &hands_of(composing)
            ),
            Decision::Go
        );
        for (s, busy) in [
            (
                Sample {
                    secure_input: true,
                    ..sample(0)
                },
                Busy::SecureInput,
            ),
            (
                Sample {
                    system_prompt: true,
                    ..sample(0)
                },
                Busy::SystemPrompt,
            ),
            (
                Sample {
                    locked: true,
                    ..sample(0)
                },
                Busy::Locked,
            ),
            (
                Sample {
                    key_down: true,
                    ..sample(0)
                },
                Busy::ButtonHeld,
            ),
        ] {
            assert_eq!(
                decide(Mode::Yolo, Crossing::RealInput, free(), &hands_of(s)),
                Decision::WaitHands(busy)
            );
        }
        // The gap after a hold holds in YOLO too.
        let mut t = Tracker::default();
        t.observe(&sample(0));
        t.hold_ended(100_000 - HOLD_GAP_MS + 1);
        assert_eq!(
            decide(Mode::Yolo, Crossing::RealInput, free(), &t.hands(100_000)),
            Decision::WaitHands(Busy::HoldGap)
        );
    }

    #[test]
    fn auto_starts_a_front_hold_at_rest_and_never_during_composition() {
        assert_eq!(
            decide(Mode::Auto, Crossing::FrontHold, free(), &rested()),
            Decision::Go
        );
        let composing = Sample {
            composing: true,
            ..sample(60_000)
        };
        assert_eq!(
            decide(
                Mode::Auto,
                Crossing::FrontHold,
                free(),
                &hands_of(composing.clone())
            ),
            Decision::WaitHands(Busy::Composing)
        );
        assert_eq!(
            decide(
                Mode::Yolo,
                Crossing::FrontHold,
                free(),
                &hands_of(composing)
            ),
            Decision::Go
        );
    }

    #[test]
    fn auto_keyboard_borrow_waits_for_two_seconds_of_quiet() {
        use crate::user_activity::BORROW_REST_MS;
        assert_eq!(
            decide(
                Mode::Auto,
                Crossing::KeyboardBorrow,
                free(),
                &hands_of(sample(BORROW_REST_MS))
            ),
            Decision::Go
        );
        assert_eq!(
            decide(
                Mode::Auto,
                Crossing::KeyboardBorrow,
                free(),
                &hands_of(sample(BORROW_REST_MS - 1))
            ),
            Decision::WaitHands(Busy::Active)
        );
        let composing = Sample {
            composing: true,
            ..sample(60_000)
        };
        assert_eq!(
            decide(
                Mode::Auto,
                Crossing::KeyboardBorrow,
                free(),
                &hands_of(composing)
            ),
            Decision::WaitHands(Busy::Composing)
        );
    }

    #[test]
    fn the_client_app_of_any_session_is_protected() {
        let clients: BTreeSet<String> = ["com.mitchellh.ghostty".to_string()].into();
        let none = BTreeSet::new();
        assert!(protected(Some("com.mitchellh.ghostty"), &clients, &none));
        assert!(!protected(Some("com.mitchellh.ghostty"), &none, &none));
        let added: BTreeSet<String> = ["com.example.bank".to_string()].into();
        assert!(protected(Some("com.example.bank"), &none, &added));
        assert!(protected(Some("com.apple.systempreferences"), &none, &none));
        assert!(!protected(None, &clients, &added));
        assert!(!protected(Some("com.apple.Safari"), &clients, &added));
    }

    #[test]
    fn protected_prefixes_cover_1password_builds() {
        let none = BTreeSet::new();
        for id in ["com.1password.1password", "com.agilebits.onepassword7"] {
            assert!(protected(Some(id), &none, &none), "{id}");
        }
        assert!(!protected(Some("com.1passwordx"), &none, &none));
    }

    #[test]
    fn yolo_is_never_stored() {
        let mut s = Setting::default();
        s.choose(Mode::Auto);
        s.choose(Mode::Yolo);
        let text = s.to_json().to_string();
        assert!(!text.contains("yolo\""), "{text}");
        assert_eq!(s.to_json()["mode"], "auto");
        // While YOLO is on, the file says it ended on a restart.
        assert_eq!(s.to_json()["yoloEnded"], "restarted");
        let loaded = Setting::from_json(&text);
        assert_eq!(loaded.mode(), Mode::Auto);
        assert_eq!(loaded.yolo_ended, Some(YoloEnd::Restarted));
    }

    #[test]
    fn a_file_that_says_yolo_loads_as_ask() {
        let s = Setting::from_json(r#"{"mode":"yolo","protected":["com.example.bank"]}"#);
        assert_eq!(s.mode(), Mode::Ask);
        assert!(s.protected.contains("com.example.bank"));
        assert_eq!(Setting::from_json(r#"{"mode":"turbo"}"#).mode(), Mode::Ask);
    }

    #[test]
    fn unreadable_json_loads_as_ask() {
        for text in ["", "{", "null", "[1,2]", "\"auto\""] {
            assert_eq!(Setting::from_json(text), Setting::default(), "{text}");
        }
    }

    #[test]
    fn stop_returns_to_ask_from_auto_and_from_yolo() {
        let mut s = Setting::default();
        s.choose(Mode::Auto);
        s.stop();
        assert_eq!(s.mode(), Mode::Ask);
        assert_eq!(s.yolo_ended, None);
        s.choose(Mode::Auto);
        s.choose(Mode::Yolo);
        s.stop();
        assert_eq!(s.mode(), Mode::Ask);
        assert_eq!(s.base, Base::Ask);
        assert_eq!(s.yolo_ended, Some(YoloEnd::Stopped));
        let loaded = Setting::from_json(&s.to_json().to_string());
        assert_eq!(loaded.yolo_ended, Some(YoloEnd::Stopped));
        // Settings shows no line for it: the user did it.
        assert!(!YoloEnd::Stopped.by_itself());
    }

    #[test]
    fn yolo_ends_on_lock_sleep_and_switch_and_keeps_the_stored_mode() {
        for (base, why) in [
            (Mode::Ask, YoloEnd::Locked),
            (Mode::Auto, YoloEnd::Slept),
            (Mode::Auto, YoloEnd::SwitchedOut),
        ] {
            let mut s = Setting::default();
            s.choose(base);
            s.choose(Mode::Yolo);
            assert!(s.end_yolo(why));
            assert_eq!(s.mode(), base);
            assert_eq!(s.yolo_ended, Some(why));
            assert_eq!(s.to_json()["yoloEnded"], why.as_str());
            // Not on: nothing ends.
            assert!(!s.end_yolo(YoloEnd::Locked));
            assert_eq!(s.yolo_ended, Some(why));
        }
        // The line stays until the next change of mode.
        let mut s = Setting::default();
        s.choose(Mode::Yolo);
        s.end_yolo(YoloEnd::Locked);
        s.choose(Mode::Ask);
        assert_eq!(s.yolo_ended, None);
    }

    #[test]
    fn choosing_yolo_keeps_the_stored_mode() {
        let mut s = Setting::default();
        s.choose(Mode::Auto);
        s.choose(Mode::Yolo);
        assert_eq!(s.mode(), Mode::Yolo);
        assert_eq!(s.base, Base::Auto);
        s.choose(Mode::Ask);
        assert_eq!(s.mode(), Mode::Ask);
        assert!(!s.yolo);
    }

    #[test]
    fn a_kept_window_is_released_by_the_users_own_handover_and_by_closing() {
        let mut kept = Kept::default();
        kept.keep(7);
        kept.keep(8);
        kept.keep(9);
        assert!(kept.contains(7));
        assert!(kept.release(7));
        assert!(!kept.contains(7));
        kept.closed(8);
        assert!(!kept.contains(8));
        kept.retain_open(&BTreeSet::new());
        assert!(!kept.contains(9));
        assert_eq!(kept.ids().count(), 0);
    }

    #[test]
    fn the_stop_chord_is_control_option_command_period_only() {
        let chord = FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;
        assert!(stop_chord(PERIOD_KEYCODE, chord));
        // Caps Lock and the numeric-pad bit don't count.
        assert!(stop_chord(
            PERIOD_KEYCODE,
            chord | 0x0001_0000 | 0x0020_0000
        ));
        assert!(!stop_chord(PERIOD_KEYCODE, chord | FLAG_SHIFT));
        assert!(!stop_chord(PERIOD_KEYCODE, FLAG_CONTROL | FLAG_COMMAND));
        assert!(!stop_chord(PERIOD_KEYCODE, FLAG_COMMAND));
        assert!(!stop_chord(43, chord));
    }

    #[test]
    fn modes_read_and_write_their_names() {
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            assert_eq!(Mode::parse(mode.as_str()), Some(mode));
        }
        for end in [
            YoloEnd::Locked,
            YoloEnd::Slept,
            YoloEnd::SwitchedOut,
            YoloEnd::Restarted,
            YoloEnd::Stopped,
        ] {
            assert_eq!(YoloEnd::parse(end.as_str()), Some(end));
        }
    }

    #[test]
    fn a_damaged_protected_list_fails_closed() {
        let ok = Setting::from_json(
            r#"{"mode":"auto","protected":["com.example.bank"," "],"yoloEnded":null}"#,
        );
        assert_eq!(ok.mode(), Mode::Auto);
        assert_eq!(ok.protected.len(), 1);
        for text in [
            r#"{"mode":"auto","protected":"com.example.bank"}"#,
            r#"{"mode":"auto","protected":["com.example.bank",7]}"#,
            r#"{"mode":"auto","protected":null}"#,
            r#"{"mode":"auto","protected":{"a":1}}"#,
            r#"{"mode":"auto"}"#,
            r#"{"mode":"auto","yoloEnded":null}"#,
            r#"["auto"]"#,
            "{\"mode\":\"auto\"",
            r#"{"mode":"yolo"}"#,
            r#"{"mode":"AUTO"}"#,
        ] {
            let s = Setting::from_json(text);
            assert_eq!(s.mode(), Mode::Ask, "{text}");
            assert!(s.protected.is_empty(), "{text}");
        }
        let odd = Setting::from_json(r#"{"mode":"auto","protected":["x"],"yoloEnded":"later"}"#);
        assert_eq!(odd.mode(), Mode::Ask);
    }

    #[test]
    fn a_protected_app_keeps_ask_in_every_mode() {
        for mode in [Mode::Ask, Mode::Auto, Mode::Yolo] {
            assert_eq!(for_target(mode, true), Mode::Ask);
            assert_eq!(for_target(mode, false), mode);
        }
    }

    #[test]
    fn held_keys_go_out_only_with_the_front_and_window_back() {
        // Front and window back.
        assert!(replay_confirmed(7, Some(70), Some(7), Some(70)));
        // The app still reports its window, but the loan's app is front.
        assert!(!replay_confirmed(7, Some(70), Some(9), Some(70)));
        // Front back, another window focused.
        assert!(!replay_confirmed(7, Some(70), Some(7), Some(71)));
        // No saved window: the front decides.
        assert!(replay_confirmed(7, None, Some(7), None));
        assert!(!replay_confirmed(7, None, Some(9), None));
    }

    /// Issue #342: a detached request reported `userActive` with the hands
    /// at rest. Only a look names the hands.
    #[test]
    fn waiting_on_reports_what_the_last_look_found_and_never_guesses_the_hands() {
        for busy in [
            Busy::Active,
            Busy::ButtonHeld,
            Busy::Composing,
            Busy::SecureInput,
            Busy::SystemPrompt,
            Busy::Locked,
            Busy::HoldGap,
        ] {
            assert_eq!(
                mode_waiting_on(true, Some(ModeWait::Hands(busy))),
                busy.waiting_on()
            );
        }
        // A call that gave up: nothing drives the request, whatever the
        // last look said, in Auto and in YOLO alike (the rule takes no
        // mode).
        for last in [
            None,
            Some(ModeWait::Hands(Busy::Active)),
            Some(ModeWait::Blocked(Blocker::ArmedHold)),
        ] {
            assert_eq!(mode_waiting_on(false, last), "detached");
        }
        // Before the first look.
        assert_eq!(mode_waiting_on(true, None), "pending");
        assert_eq!(
            mode_waiting_on(true, Some(ModeWait::Blocked(Blocker::Observer))),
            "observerUnavailable"
        );
    }

    /// #342: with the armed hold failing, the once-a-second tick and the
    /// mode's own re-look both drive the queue; attempts still come no
    /// faster than the hold's retry time.
    #[test]
    fn a_failing_armed_hold_is_tried_at_most_once_a_second_whatever_drives() {
        let mut retry = Retry::default();
        let mut attempts = Vec::new();
        let mut relook_at = None;
        // Drives every 50 ms of a 5 s wait: the tick each 1000 ms, the
        // re-look when its time comes, and stray drives (a loan ending
        // elsewhere, a status call) at 50 ms steps.
        for now in (0..5000).step_by(50) {
            let tick = now % 1000 == 0;
            let relook = relook_at == Some(now);
            if !(tick || relook || now % 150 == 0) {
                continue;
            }
            let wait = retry.wait_ms(now);
            if wait > 0 {
                relook_at = Some(now + wait);
                continue;
            }
            attempts.push(now);
            relook_at = Some(now + retry.blocked(Blocker::ArmedHold, now));
        }
        assert_eq!(attempts, [0, 1000, 2000, 3000, 4000]);
        assert!(
            attempts
                .windows(2)
                .all(|w| w[1] - w[0] >= ARMED_HOLD_RETRY_MS)
        );
        // Without the deadline the same drives would have tried far more
        // often.
        assert!((0..5000).step_by(50).filter(|n| n % 150 == 0).count() > 30);
        // An observer that's down is looked at again at the fast pace.
        let mut retry = Retry::default();
        assert_eq!(retry.blocked(Blocker::Observer, 100), WAITING_SAMPLE);
        assert_eq!(retry.wait_ms(100 + WAITING_SAMPLE), 0);
        assert_eq!(retry.wait_ms(150), WAITING_SAMPLE - 50);
        retry.clear();
        assert_eq!(retry.wait_ms(150), 0);
        assert_eq!(Blocker::Glow.retry_ms(), ARMED_HOLD_RETRY_MS);
        assert_eq!(Blocker::Glow.waiting_on(), "glowUnavailable");
    }

    const WAITING_SAMPLE: u64 = crate::user_activity::WAITING_SAMPLE_MS;

    #[test]
    fn a_blocked_mode_reports_why_and_looks_again() {
        let free = Blockers {
            watching: true,
            ..Blockers::default()
        };
        for mode in [Mode::Auto, Mode::Yolo] {
            assert_eq!(open_step(mode, true, free), OpenStep::Look);
            let cases = [
                (
                    Blockers {
                        watching: false,
                        ..free
                    },
                    Blocker::Observer,
                ),
                (
                    Blockers {
                        loan_running: true,
                        ..free
                    },
                    Blocker::Busy,
                ),
                (
                    Blockers {
                        restoring: true,
                        ..free
                    },
                    Blocker::Busy,
                ),
                (
                    Blockers {
                        borrowing: true,
                        ..free
                    },
                    Blocker::Busy,
                ),
                // No observer outranks the rest: never a grant without it.
                (
                    Blockers {
                        watching: false,
                        loan_running: true,
                        ..free
                    },
                    Blocker::Observer,
                ),
            ];
            for (blockers, blocker) in cases {
                assert_eq!(
                    open_step(mode, true, blockers),
                    OpenStep::Blocked(blocker),
                    "{blockers:?}"
                );
                assert!(blocker.retry_ms() > 0);
            }
            // A look under way schedules its own next look.
            let looking = Blockers {
                looking: true,
                watching: false,
                ..free
            };
            assert_eq!(open_step(mode, true, looking), OpenStep::Looking);
            // Nothing waits: no reason, no next look.
            assert_eq!(open_step(mode, false, Blockers::default()), OpenStep::Idle);
        }
        // Ask never opens a grant, blocked or not.
        assert_eq!(open_step(Mode::Ask, true, free), OpenStep::Idle);
        assert_eq!(
            open_step(Mode::Ask, true, Blockers::default()),
            OpenStep::Idle
        );
        // A failed armed hold backs off; the rest follow the fast sample.
        assert_eq!(Blocker::ArmedHold.retry_ms(), ARMED_HOLD_RETRY_MS);
        assert_eq!(
            Blocker::Observer.retry_ms(),
            crate::user_activity::WAITING_SAMPLE_MS
        );
    }

    #[test]
    fn user_displays_and_unrestricted_persist_and_fail_closed() {
        let mut s = Setting::default();
        s.choose(Mode::Auto);
        s.set_user_displays(true);
        s.set_unrestricted(true);
        let json = s.to_json();
        assert_eq!(json.get("allowUserDisplays"), Some(&json!(true)));
        assert!(json.get("userDisplays").is_none());
        assert_eq!(json.get("unrestricted"), Some(&json!(true)));
        assert!(json.get("unrestrictedEnded").is_none());
        let loaded = Setting::from_json(&json.to_string());
        assert_eq!(loaded.mode(), Mode::Auto);
        assert!(loaded.user_displays);
        // No restrictions survives a restart, in Ask too.
        assert!(loaded.unrestricted);
        let ask = Setting::from_json(
            r#"{"mode":"ask","protected":[],"yoloEnded":null,"unrestricted":true}"#,
        );
        assert!(ask.unrestricted);
        // A round-1 file's `unrestrictedEnded` line is ignored.
        let ended = Setting::from_json(
            r#"{"mode":"auto","protected":[],"yoloEnded":null,"unrestrictedEnded":"locked"}"#,
        );
        assert_eq!(ended.mode(), Mode::Auto);
        assert!(!ended.unrestricted);
        // Legacy key `userDisplays` is still read.
        let legacy_key = Setting::from_json(
            r#"{"mode":"auto","protected":[],"yoloEnded":null,"userDisplays":true}"#,
        );
        assert!(legacy_key.user_displays);
        // Legacy files without the new fields load with both false.
        let legacy = Setting::from_json(r#"{"mode":"auto","protected":[],"yoloEnded":null}"#);
        assert_eq!(legacy.mode(), Mode::Auto);
        assert!(!legacy.user_displays);
        assert!(!legacy.unrestricted);
        // Malformed boolean, unknown mode, or malformed yoloEnded fails closed across all fields.
        for bad in [
            r#"{"mode":"auto","protected":[],"yoloEnded":null,"allowUserDisplays":"yes"}"#,
            r#"{"mode":"auto","protected":[],"yoloEnded":null,"userDisplays":"yes"}"#,
            r#"{"mode":"auto","protected":[],"yoloEnded":null,"unrestricted":1}"#,
            r#"{"mode":"turbo","protected":[],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#,
            r#"{"mode":"auto","protected":[],"yoloEnded":"later","allowUserDisplays":true,"unrestricted":true}"#,
            r#"{"mode":"auto","protected":[],"yoloEnded":123,"allowUserDisplays":true,"unrestricted":true}"#,
        ] {
            let loaded = Setting::from_json(bad);
            assert_eq!(loaded, Setting::default(), "{bad}");
        }
        // Incomplete/yolo records also clear user_displays and unrestricted.
        let yolo_file = Setting::from_json(
            r#"{"mode":"yolo","protected":[],"yoloEnded":null,"allowUserDisplays":true,"unrestricted":true}"#,
        );
        assert_eq!(yolo_file.mode(), Mode::Ask);
        assert!(!yolo_file.user_displays);
        assert!(!yolo_file.unrestricted);
    }

    #[test]
    fn unrestricted_stays_on_until_the_user_turns_it_off() {
        let mut s = Setting::default();
        s.choose(Mode::Yolo);
        s.set_unrestricted(true);
        // YOLO ends by itself; No restrictions does not.
        for why in [YoloEnd::Locked, YoloEnd::Slept, YoloEnd::SwitchedOut] {
            s.choose(Mode::Yolo);
            // A restart while YOLO is on keeps it too; YOLO itself ends.
            let saved = Setting::from_json(&s.to_json().to_string());
            assert_eq!(saved.mode(), Mode::Ask);
            assert_eq!(saved.yolo_ended, Some(YoloEnd::Restarted));
            assert!(saved.unrestricted);
            assert!(s.end_yolo(why));
            assert!(s.unrestricted);
        }
        // Stop leaves it on: Ask still stops input on its own.
        s.stop();
        assert_eq!(s.mode(), Mode::Ask);
        assert!(s.unrestricted);
        // A restart keeps it.
        assert!(Setting::from_json(&s.to_json().to_string()).unrestricted);
        // Only the user turns it off.
        s.set_unrestricted(false);
        assert!(!s.unrestricted);
        assert!(!Setting::from_json(&s.to_json().to_string()).unrestricted);
    }

    #[test]
    fn grant_close_for_grant_skips_restore_when_only_direct_untouched_and_no_held_keys() {
        assert_eq!(
            grant_close_for_grant(Some(7), true, true, false, false),
            GrantClose::Verify
        );
        assert_eq!(
            grant_close_for_grant(Some(7), true, true, true, false),
            GrantClose::Restore
        );
        // YOLO held keys must trigger Restore even if `touched` is false.
        assert_eq!(
            grant_close_for_grant(Some(7), true, true, false, true),
            GrantClose::Restore
        );
        assert_eq!(
            grant_close_for_grant(Some(7), true, false, false, false),
            GrantClose::Restore
        );
        assert_eq!(
            grant_close_for_grant(None, true, true, false, false),
            GrantClose::Drop
        );
    }

    #[test]
    fn unrestricted_bypasses_protected_kept_secure_input_and_system_prompt_but_not_ask_or_lock() {
        let mut h = hands_of(Sample {
            secure_input: true,
            system_prompt: true,
            ..sample(60_000)
        });
        h.unrestricted = true;
        let guarded = Subject {
            protected: true,
            kept: true,
            ..Subject::default()
        };
        assert_eq!(
            decide(Mode::Auto, Crossing::RealInput, guarded, &h),
            Decision::Go
        );
        assert_eq!(
            decide(Mode::Yolo, Crossing::RealInput, guarded, &h),
            Decision::Go
        );
        assert_eq!(
            decide(Mode::Auto, Crossing::UserWindow, guarded, &h),
            Decision::Go
        );
        // Ask mode still asks.
        assert_eq!(
            decide(Mode::Ask, Crossing::RealInput, guarded, &h),
            Decision::AskPath
        );
        // Locked screen still waits.
        let mut locked = hands_of(Sample {
            locked: true,
            ..sample(60_000)
        });
        locked.unrestricted = true;
        assert_eq!(
            decide(Mode::Yolo, Crossing::RealInput, free(), &locked),
            Decision::WaitHands(Busy::Locked)
        );
    }
}
