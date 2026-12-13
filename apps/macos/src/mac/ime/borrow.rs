use super::desk::{Mac, Watch, check_setup_stop, send_keys};
use super::handback::{
    SavedFront, finish_borrow_hold, give_back, handback_confirmed_now, save_front,
    unconfirmed_handback_suffix,
};
use super::idle::{untapped_hid_counter, user_idle};
use super::source::{
    Source, SourceSwitch, current_source_id, find_source, on_main, restore_source_if_still,
    secure_input, switch_source_if,
};
use super::{BorrowOutcome, HOLDING, QUIET, Typed, stop_signal};
use crate::keychord::KeyChord;
use crate::mac::real_input::ObserverToken;
use crate::mac::{app, ax};
use crate::model::WindowTarget;
use agent_screen_model::ime::{BorrowStop, fits_one_borrow, target_focused};
use objc2_core_foundation::{CFBoolean, CFRetained};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

pub(super) const OBSERVER_UNAVAILABLE: &str = "the input observer isn't running, so Agent Screen can't tell when the user touches the keyboard or pointer; keys can't go through the input method now";

pub(super) const HOLD_UNAVAILABLE: &str = "the armed hold couldn't start, so Agent Screen can't protect the user's keys; keys can't go through the input method in this Autonomy Mode now";

/// Whether `count` keys may borrow the user's keyboard now: why not, else
/// Ok. Checked before the Red Glow shows, and again by `type_keys`.
/// `mode` is the one the borrow runs under: Ask for a Protected App.
pub(crate) fn may_borrow(
    count: usize,
    mode: agent_screen_model::autonomy::Mode,
) -> Result<(), String> {
    if let Some(why) = crate::mac::activity::session_pause() {
        return Err(format!(
            "{why}, so keys can't go through the input method now"
        ));
    }
    may_borrow_with(
        count,
        mode,
        !crate::autonomy::unrestricted() && secure_input(),
        crate::mac::real_input::armed(),
        crate::mac::real_input::watching(),
        user_idle(),
    )
}

pub(super) fn may_borrow_with(
    count: usize,
    mode: agent_screen_model::autonomy::Mode,
    secure_blocks: bool,
    real_input_armed: bool,
    observer_watching: bool,
    idle: f64,
) -> Result<(), String> {
    if !fits_one_borrow(count) {
        return Err(format!(
            "at most {} keys go through the input method in one call; split the text",
            agent_screen_model::ime::MAX_BORROW_KEYS
        ));
    }
    // A password field has the keyboard, and keys would land in it.
    if secure_blocks {
        return Err(
            "a password field on the user's screen has the keyboard (secure input is on), so keys can't go through the input method now".into(),
        );
    }
    if real_input_armed {
        return Err("an approved Input Queue drag may be using the user's pointer; try again when the approval ends".into());
    }
    // Without the input observer a user keystroke arriving inside a post's
    // HID reset slack could be lost for the rest of the borrow.
    if !observer_watching {
        return Err(OBSERVER_UNAVAILABLE.into());
    }
    // YOLO overrides ADR 0008's 2 s of quiet: the user's keys are held
    // meanwhile (ADR 0025).
    let yolo = mode == agent_screen_model::autonomy::Mode::Yolo;
    if idle < QUIET.as_secs_f64() && !yolo {
        return Err(format!(
            "the user is using the keyboard or pointer (last input {idle:.1} s ago), and typing through the input method takes their keyboard; try again in a few seconds"
        ));
    }
    Ok(())
}

/// Start the armed hold required by Auto and YOLO (ADR 0025). Refuses to
/// proceed without a working hold when `mode.acts()`, so YOLO can never take
/// focus without holding the user's keys. Returns the active hold id.
pub(super) fn start_hold_for_borrow(
    mode: agent_screen_model::autonomy::Mode,
    start_hold: impl FnOnce(agent_screen_model::autonomy::Mode) -> Option<u64>,
) -> Result<Option<u64>, String> {
    if !mode.acts() {
        return Ok(None);
    }
    start_hold(mode)
        .map(Some)
        .ok_or_else(|| HOLD_UNAVAILABLE.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BorrowBaseline {
    pub(super) seq: u64,
    pub(super) untapped: u64,
    pub(super) token: ObserverToken,
}

/// Capture the input baseline BEFORE calling the quiet/admission check so
/// any touch or observer outage during or after the quiet check is caught
/// against the pre-check baseline rather than absorbed into a newer one.
pub(super) fn capture_baseline_and_admit(
    read_seq: impl FnOnce() -> u64,
    read_untapped: impl FnOnce() -> u64,
    read_token: impl FnOnce() -> Option<ObserverToken>,
    admit: impl FnOnce() -> Result<(), String>,
) -> Result<BorrowBaseline, String> {
    let seq = read_seq();
    let untapped = read_untapped();
    let token = read_token();
    admit()?;
    let Some(token) = token else {
        return Err(OBSERVER_UNAVAILABLE.into());
    };
    Ok(BorrowBaseline {
        seq,
        untapped,
        token,
    })
}

/// Verify target window focus without allowing a slow per-app window IPC
/// to mask a global focus switch to another app or non-activating panel.
///
/// Fast-fails if the global focused app is not `target_pid`; otherwise
/// queries `target_pid`'s focused window and re-reads the global focused
/// app AFTER the per-app query completes.
pub(super) fn target_focused_with(
    mut read_focused_app: impl FnMut() -> Option<i32>,
    read_focused_window: impl FnOnce() -> Option<u32>,
    target_pid: i32,
    target_window_id: u32,
) -> bool {
    if read_focused_app() != Some(target_pid) {
        return false;
    }
    let window = read_focused_window();
    let app_after = read_focused_app();
    target_focused(app_after, window, target_pid, target_window_id)
}

/// Why setup stopped before sending keys: either Takeover cancelled the
/// display or a `BorrowStop` condition triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SetupStop {
    Cancelled,
    Reason(BorrowStop),
}

impl SetupStop {
    fn into_typed(self) -> Typed {
        match self {
            Self::Cancelled => Typed::Cancelled(0),
            Self::Reason(why) => Typed::stopped(why, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusWait {
    Focused,
    Cancelled,
    Stopped(BorrowStop),
    TimedOut,
}

pub(super) fn wait_for_focus_with(
    mut focused: impl FnMut() -> bool,
    mut retry_window: impl FnMut(),
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> FocusWait {
    while !focused() {
        match stop_check() {
            Some(SetupStop::Cancelled) => return FocusWait::Cancelled,
            Some(SetupStop::Reason(why)) => return FocusWait::Stopped(why),
            None => {}
        }
        if elapsed() > Duration::from_secs(1) {
            return FocusWait::TimedOut;
        }
        retry_window();
        sleep(Duration::from_millis(20));
    }
    match stop_check() {
        Some(SetupStop::Cancelled) => FocusWait::Cancelled,
        Some(SetupStop::Reason(why)) => FocusWait::Stopped(why),
        None => FocusWait::Focused,
    }
}

/// Acquire keyboard focus on the target window in two phases so windows
/// that require a wake click to become key (file panels, newly-launched
/// background windows, or windows returning from a prior hand-back) receive
/// `wake()` once their app owns global focus, and exact target window focus
/// is still verified before any key is posted.
pub(super) fn acquire_target_focus_with(
    mut app_focused: impl FnMut() -> bool,
    wake: impl FnOnce(),
    mut window_focused: impl FnMut() -> bool,
    mut retry_window: impl FnMut(),
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Duration,
) -> FocusWait {
    let phase1 = now();
    match wait_for_focus_with(
        &mut app_focused,
        || {},
        &mut stop_check,
        &mut sleep,
        || now().saturating_sub(phase1),
    ) {
        FocusWait::Focused => {}
        other => return other,
    }
    wake();
    match stop_check() {
        Some(SetupStop::Cancelled) => return FocusWait::Cancelled,
        Some(SetupStop::Reason(why)) => return FocusWait::Stopped(why),
        None => {}
    }
    let phase2 = now();
    wait_for_focus_with(
        &mut window_focused,
        &mut retry_window,
        &mut stop_check,
        &mut sleep,
        || now().saturating_sub(phase2),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceWait {
    Ready,
    Cancelled,
    Stopped(BorrowStop),
    TimedOut,
}

pub(super) fn wait_for_source_with(
    mut ready: impl FnMut() -> bool,
    mut stop_check: impl FnMut() -> Option<SetupStop>,
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> SourceWait {
    while !ready() {
        match stop_check() {
            Some(SetupStop::Cancelled) => return SourceWait::Cancelled,
            Some(SetupStop::Reason(why)) => return SourceWait::Stopped(why),
            None => {}
        }
        if elapsed() >= Duration::from_secs(1) {
            return SourceWait::TimedOut;
        }
        sleep(Duration::from_millis(20));
    }
    match stop_check() {
        Some(SetupStop::Cancelled) => SourceWait::Cancelled,
        Some(SetupStop::Reason(why)) => SourceWait::Stopped(why),
        None => SourceWait::Ready,
    }
}

pub(super) fn sleep_watching(
    duration: Duration,
    mut stop_check: impl FnMut() -> Option<SetupStop>,
) -> Option<SetupStop> {
    let start = Instant::now();
    while start.elapsed() < duration {
        if let Some(why) = stop_check() {
            return Some(why);
        }
        let left = duration.saturating_sub(start.elapsed());
        thread::sleep(left.min(Duration::from_millis(20)));
    }
    stop_check()
}

/// What a borrow step hands `type_keys` when the borrow ends there: an
/// outcome, or why nothing was typed.
type Early = Result<BorrowOutcome, String>;

/// What admission found before anything of the user's was touched.
struct Admitted {
    baseline: BorrowBaseline,
    clock: Instant,
    wanted: Option<Source>,
}

fn cancelled_outcome() -> BorrowOutcome {
    BorrowOutcome {
        typed: Typed::Cancelled(0),
        restored: false,
    }
}

/// Stop and the Autonomy Mode, which must hold until the keys go.
fn still_allowed(mode: agent_screen_model::autonomy::Mode) -> Result<(), Early> {
    if let Some(why) = stop_signal() {
        return Err(Ok(BorrowOutcome {
            typed: Typed::stopped(why, 0),
            restored: true,
        }));
    }
    if mode.acts() && crate::autonomy::mode() != mode {
        return Err(Err(
            "the user changed the Autonomy Mode before the keys went, so nothing was typed; try again".into(),
        ));
    }
    Ok(())
}

/// Admit the borrow and read what it needs, before touching focus or arming
/// a hold. `Err` ends `type_keys` with that result.
fn admit(
    keys: &[KeyChord],
    source: Option<&str>,
    mode: agent_screen_model::autonomy::Mode,
    cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<Admitted, Early> {
    if cancelled() {
        return Err(Ok(cancelled_outcome()));
    }
    let baseline = capture_baseline_and_admit(
        crate::mac::real_input::user_input_seq,
        untapped_hid_counter,
        crate::mac::real_input::observer_token,
        || may_borrow(keys.len(), mode),
    )
    .map_err(Err)?;
    let clock = Instant::now();
    if cancelled() {
        return Err(Ok(cancelled_outcome()));
    }
    // Respect Stop / YOLO revocation before touching focus or arming a hold.
    still_allowed(mode)?;
    // Validate the requested input source before arming the hold or changing
    // focus.
    let wanted = match source {
        Some(id) => match on_main(|| find_source(id)) {
            Some(found) => Some(found),
            None => return Err(Err(format!("no enabled input source {id}"))),
        },
        None => None,
    };
    if cancelled() {
        return Err(Ok(cancelled_outcome()));
    }
    // Re-check Stop and Autonomy Mode after source lookup (which hopped to
    // the main thread) so a mode downgrade during lookup never arms a hold.
    still_allowed(mode)?;
    Ok(Admitted {
        baseline,
        clock,
        wanted,
    })
}

/// Type `keys` into `target` through the input method, `source` if named,
/// else the user's current one. Blocking. An error says why nothing was
/// typed.
pub(crate) fn type_keys(
    target: WindowTarget,
    keys: &[KeyChord],
    source: Option<&str>,
    wake: impl FnOnce(std::sync::Arc<dyn Fn() -> bool + Send + Sync>),
    mode: agent_screen_model::autonomy::Mode,
    cancelled: impl Fn() -> bool + Send + Sync + 'static,
) -> Result<BorrowOutcome, String> {
    let cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync> = std::sync::Arc::new(cancelled);
    if cancelled() {
        return Ok(cancelled_outcome());
    }
    let _session = crate::mac::real_input::SESSION_INPUT
        .try_lock()
        .map_err(|_| {
            "an operation is using the session's keyboard or pointer; try again after it ends"
                .to_string()
        })?;
    let admitted = match admit(keys, source, mode, &*cancelled) {
        Ok(admitted) => admitted,
        Err(done) => return done,
    };
    // In Auto and YOLO an armed hold is required (ADR 0025): without it the
    // borrow refuses before touching focus.
    let hold_id = start_hold_for_borrow(mode, crate::mac::armed_hold::start_borrow_id)?;
    let yolo = hold_id.is_some() && mode == agent_screen_model::autonomy::Mode::Yolo;
    let mut borrow = Borrow {
        target,
        hold_id,
        enforced_mode: mode.acts().then_some(mode),
        cancelled,
        clock: admitted.clock,
        saved: save_front(),
        watch: Watch {
            yolo,
            hold_id,
            started_token: admitted.baseline.token,
            started_seq: admitted.baseline.seq,
            started_untapped: admitted.baseline.untapped,
        },
        switched_to: None,
    };
    if let Err(done) = borrow.prepare(admitted.wanted.as_ref(), wake) {
        return done;
    }
    Ok(borrow.type_and_hand_back(keys))
}

/// One `type_keys` call from the hold to the hand-back: what it must give
/// back, and how it learns that it must stop.
struct Borrow {
    target: WindowTarget,
    hold_id: Option<u64>,
    enforced_mode: Option<agent_screen_model::autonomy::Mode>,
    cancelled: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    clock: Instant,
    /// The user's front app and windows, to give back.
    saved: SavedFront,
    watch: Watch,
    /// The input source the borrow switched to, with the one to restore.
    switched_to: Option<(Source, String)>,
}

impl Borrow {
    fn mac(&self, source: Option<CFRetained<CGEventSource>>) -> Mac {
        Mac {
            clock: self.clock,
            target: self.target,
            hold_id: self.hold_id,
            enforced_mode: self.enforced_mode,
            cancelled: std::sync::Arc::clone(&self.cancelled),
            source,
        }
    }

    fn setup_stop(&self) -> Option<SetupStop> {
        if (self.cancelled)() {
            return Some(SetupStop::Cancelled);
        }
        check_setup_stop(&mut self.mac(None), self.watch).map(SetupStop::Reason)
    }

    /// The stop check the target's wake click runs with.
    fn wake_stop(&self) -> std::sync::Arc<dyn Fn() -> bool + Send + Sync> {
        let (clock, target, hold_id) = (self.clock, self.target, self.hold_id);
        let (enforced_mode, watch) = (self.enforced_mode, self.watch);
        let cancelled = std::sync::Arc::clone(&self.cancelled);
        std::sync::Arc::new(move || {
            if cancelled() {
                return true;
            }
            let mut mac = Mac {
                clock,
                target,
                hold_id,
                enforced_mode,
                cancelled: std::sync::Arc::clone(&cancelled),
                source: None,
            };
            check_setup_stop(&mut mac, watch).is_some()
        })
    }

    fn source_ref(&self) -> Option<(&Source, &str)> {
        self.switched_to.as_ref().map(|(b, id)| (b, id.as_str()))
    }

    fn restore_source(&self) {
        if let Some((before, wanted_id)) = self.source_ref() {
            restore_source_if_still(before, wanted_id);
        }
    }

    /// Give back the user's front app and windows, and the source.
    fn give_back(&self) -> bool {
        give_back(
            self.saved,
            self.target,
            self.source_ref(),
            self.hold_id,
            &self.cancelled,
        )
    }

    /// The borrow ends with `typed` after the hand-back.
    fn ended(&self, typed: Typed) -> BorrowOutcome {
        BorrowOutcome {
            typed,
            restored: self.give_back(),
        }
    }

    /// Release the hold, and the front if it is confirmed back, before
    /// anything of the user's moved.
    fn release_early(&self, is_cancelled: bool) -> bool {
        if is_cancelled {
            if let Some(id) = self.hold_id {
                crate::mac::armed_hold::finish_id(id, None, false);
            }
            return false;
        }
        let confirmed = handback_confirmed_now(self.saved, self.target);
        if let Some(id) = self.hold_id {
            finish_borrow_hold(id, confirmed, self.saved, self.target)
        } else {
            confirmed
        }
    }

    /// The borrow ends at `why` before anything of the user's moved.
    fn stopped_early(&self, why: SetupStop) -> BorrowOutcome {
        let confirmed = self.release_early(matches!(why, SetupStop::Cancelled));
        BorrowOutcome {
            typed: why.into_typed(),
            restored: confirmed,
        }
    }

    /// Switch the source, bring the target's window forward and key, and wait
    /// until it, and the source, have taken the keys. `Err` ends the borrow.
    fn prepare(
        &mut self,
        wanted: Option<&Source>,
        wake: impl FnOnce(std::sync::Arc<dyn Fn() -> bool + Send + Sync>),
    ) -> Result<(), Early> {
        if let Some(why) = self.setup_stop() {
            return Err(Ok(self.stopped_early(why)));
        }
        self.switch_source(wanted)?;
        if let Some(why) = self.setup_stop() {
            self.restore_source();
            return Err(Ok(self.stopped_early(why)));
        }
        self.front_target()?;
        self.wait_for_focus(wake)?;
        self.wait_for_source()?;
        if let Some(why) = sleep_watching(Duration::from_millis(100), || self.setup_stop()) {
            return Err(Ok(self.ended(why.into_typed())));
        }
        Ok(())
    }

    /// The source first: switching in the agent's app would commit what its
    /// input method still holds from the last call.
    fn switch_source(&mut self, wanted: Option<&Source>) -> Result<(), Early> {
        let Some(wanted) = wanted else {
            return Ok(());
        };
        self.switched_to = match switch_source_if(wanted, &|| self.setup_stop().is_none()) {
            SourceSwitch::Cancelled => {
                let why = self.setup_stop().unwrap_or(SetupStop::Cancelled);
                return Err(Ok(self.stopped_early(why)));
            }
            SourceSwitch::Failed(reason) => {
                let confirmed = self.release_early(false);
                let suffix = unconfirmed_handback_suffix(confirmed);
                return Err(Err(format!("{reason}, so nothing was typed{suffix}")));
            }
            SourceSwitch::Unchanged => None,
            SourceSwitch::Switched { before, wanted_id } => Some((before, wanted_id)),
        };
        Ok(())
    }

    /// The agent's app comes to the front, its window key, the pointer
    /// where it is.
    fn front_target(&self) -> Result<(), Early> {
        let target = self.target;
        let application = ax::application(target.pid);
        HOLDING.store(target.pid, Ordering::Relaxed);
        crate::mac::catch::note_ours(target.pid);
        if ax::set_attribute_if(&application, "AXFrontmost", CFBoolean::new(true), || {
            self.setup_stop().is_none()
        })
        .is_none()
            && let Some(why) = self.setup_stop()
        {
            HOLDING.store(0, Ordering::Relaxed);
            self.restore_source();
            return Err(Ok(self.stopped_early(why)));
        }
        if !ax::make_main_if(target, || self.setup_stop().is_none())
            && let Some(why) = self.setup_stop()
        {
            return Err(Ok(self.ended(why.into_typed())));
        }
        Ok(())
    }

    /// Keys go to whichever app and window have keyboard focus. Wait for the
    /// app to take global focus first, run `wake()` (with live stop/hold
    /// cancellation) so windows that need a titlebar click to become key (file
    /// panels, background windows, windows returning from a prior hand-back)
    /// can become key, then require the exact target window (both PID and
    /// window) to own focus before sending any key.
    fn wait_for_focus(
        &self,
        wake: impl FnOnce(std::sync::Arc<dyn Fn() -> bool + Send + Sync>),
    ) -> Result<(), Early> {
        let target = self.target;
        let wake_stop = self.wake_stop();
        let asked = Instant::now();
        match acquire_target_focus_with(
            || ax::focused_app_pid() == Some(target.pid),
            || wake(std::sync::Arc::clone(&wake_stop)),
            || {
                target_focused_with(
                    ax::focused_app_pid,
                    || ax::focused_window_id(target.pid),
                    target.pid,
                    target.window_id,
                )
            },
            || {
                if self.setup_stop().is_none() && ax::focused_app_pid() == Some(target.pid) {
                    let _ = ax::make_main_if(target, || self.setup_stop().is_none());
                }
            },
            || self.setup_stop(),
            thread::sleep,
            || asked.elapsed(),
        ) {
            FocusWait::Focused => Ok(()),
            FocusWait::Cancelled => Err(Ok(self.ended(Typed::Cancelled(0)))),
            FocusWait::Stopped(why) => Err(Ok(self.ended(Typed::stopped(why, 0)))),
            FocusWait::TimedOut => {
                let holder = ax::focused_app_pid();
                let restored = self.give_back();
                if (self.cancelled)() {
                    return Err(Ok(BorrowOutcome {
                        typed: Typed::Cancelled(0),
                        restored,
                    }));
                }
                let suffix = unconfirmed_handback_suffix(restored);
                let why_holder = if holder == Some(target.pid) {
                    "another window of the same app keeps keyboard focus".to_string()
                } else {
                    format!(
                        "{} keeps it",
                        holder
                            .and_then(app::name)
                            .unwrap_or_else(|| "another app".into())
                    )
                };
                Err(Err(format!(
                    "the window couldn't take keyboard focus: {why_holder}, so nothing was typed{suffix}"
                )))
            }
        }
    }

    /// A source just selected takes the app's keys only once the input
    /// method has set up there: until then, a first letter goes in raw.
    fn wait_for_source(&self) -> Result<(), Early> {
        let Some((_, id)) = self.switched_to.as_ref() else {
            return Ok(());
        };
        let asked = Instant::now();
        match wait_for_source_with(
            || current_source_id().as_deref() == Some(id.as_str()),
            || self.setup_stop(),
            thread::sleep,
            || asked.elapsed(),
        ) {
            SourceWait::Ready => {}
            SourceWait::Cancelled => return Err(Ok(self.ended(Typed::Cancelled(0)))),
            SourceWait::Stopped(why) => return Err(Ok(self.ended(Typed::stopped(why, 0)))),
            SourceWait::TimedOut => {
                let restored = self.give_back();
                if (self.cancelled)() {
                    return Err(Ok(BorrowOutcome {
                        typed: Typed::Cancelled(0),
                        restored,
                    }));
                }
                let suffix = unconfirmed_handback_suffix(restored);
                return Err(Err(format!(
                    "macOS didn't switch to input source {id} within 1 s, so nothing was typed{suffix}"
                )));
            }
        }
        match sleep_watching(Duration::from_millis(250), || self.setup_stop()) {
            Some(why) => Err(Ok(self.ended(why.into_typed()))),
            None => Ok(()),
        }
    }

    /// Send the keys, then give the user's front app and windows back.
    fn type_and_hand_back(&self, keys: &[KeyChord]) -> BorrowOutcome {
        let typed = send_keys(
            &mut self.mac(CGEventSource::new(CGEventSourceStateID::Private)),
            keys,
            self.watch,
        );
        if typed == Typed::All && !(self.cancelled)() {
            let _ = sleep_watching(Duration::from_millis(100), || {
                (self.cancelled)().then_some(SetupStop::Cancelled)
            });
        }
        let restored = self.give_back();
        log::info!(
            "typed {} of {} keys through the input method into pid {} window {} ({typed:?}); front app back to {:?} (confirmed={restored})",
            typed.sent(keys.len()),
            keys.len(),
            self.target.pid,
            self.target.window_id,
            self.saved.pid
        );
        BorrowOutcome { typed, restored }
    }
}
