//! The Autonomy Mode on this Mac (ADR 0025): the user's setting, kept in
//! the instance's store (`state`, ADR 0035), so the e2e instance never
//! changes the developer's mode; the Kept Windows; and the apps the
//! connected sessions' clients run in, which are Protected Apps.
//!
//! Only the user changes the mode, in Settings or the menu bar. No tool
//! and no relayed `user_instruction` reaches these functions.
//!
//! The setting is sealed (ADR 0036): a record whose seal doesn't check,
//! edited by hand, put back from before, or from a version before seals,
//! loads as Ask with both switches off, is saved sealed again, and
//! Settings says so once this launch.

use crate::i18n::t;
use agent_screen_model::autonomy::{self, Kept, Mode, Setting};
use agent_screen_store::{Check, Sealed};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The mode now, for threads that can't read `Core`: the event taps, the
/// monitor, diagnostics.
static MODE: AtomicU8 = AtomicU8::new(0);
/// Whether agents may attach to the user's physical screens (`use_display`).
static USER_DISPLAYS: AtomicBool = AtomicBool::new(false);
/// Whether Agent Screen's blocks on Protected Apps, System Prompts, Secure
/// Input and Kept Windows are disabled.
static UNRESTRICTED: AtomicBool = AtomicBool::new(false);

/// What `get_diagnostics` reports, off the main thread.
static SNAPSHOT: Mutex<Option<Snapshot>> = Mutex::new(None);

/// The bundle id of the app each pipe's client runs in, by the pipe's
/// connection.
static CLIENTS: Mutex<BTreeMap<u64, String>> = Mutex::new(BTreeMap::new());

/// The apps the user added to the Protected Apps, for threads that can't
/// read `Core`.
static ADDED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Kept Windows mirrored for off-thread pre-move authorization checks (#414).
static KEPT: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

#[derive(Clone)]
struct Snapshot {
    mode: Mode,
    user_displays: bool,
    unrestricted: bool,
    since: Instant,
}

/// What the seal said at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SealStatus {
    Good,
    Missing,
    Rejected(Check),
}

impl SealStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Missing => "missing",
            Self::Rejected(why) => why.as_str(),
        }
    }
}

/// The line Settings shows when launch reset the setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SealNotice {
    /// The record was from before seals.
    Updated,
    /// The record's seal didn't check, or the key couldn't be read.
    Unverified,
}

impl SealNotice {
    pub(crate) fn line(self) -> &'static str {
        match self {
            Self::Updated => t(
                "Autonomy settings were reset to Ask after this update.",
                "本次更新后，自主模式已重置为「询问」",
            ),
            Self::Unverified => t(
                "Autonomy settings couldn't be verified and were reset to Ask.",
                "无法校验自主模式设置，已重置为「询问」",
            ),
        }
    }
}

static SEAL: Mutex<Option<SealStatus>> = Mutex::new(None);
static NOTICE: Mutex<Option<SealNotice>> = Mutex::new(None);
/// `debugShow setup-pane-autonomy-seal-reset`'s notice, over the real one.
static NOTICE_PREVIEW: Mutex<Option<SealNotice>> = Mutex::new(None);

/// What the seal said at launch, for `debugAutonomy`.
pub(crate) fn seal_status() -> SealStatus {
    SEAL.lock().unwrap_or(SealStatus::Missing)
}

/// The notice Settings shows this launch, if any.
pub(crate) fn seal_notice() -> Option<SealNotice> {
    let preview = *NOTICE_PREVIEW.lock();
    preview.or_else(|| *NOTICE.lock())
}

/// Show `notice` in Settings in place of the real one, for a preview.
pub(crate) fn preview_seal_notice(notice: Option<SealNotice>) {
    *NOTICE_PREVIEW.lock() = notice;
}

/// The setting at launch, what its seal said, and whether a rejected
/// record granted more than its reset keeps. A record whose seal doesn't
/// check loads as `Setting::unsealed`.
fn load_setting() -> (Setting, SealStatus, bool) {
    let sealer = crate::state::sealer();
    match crate::state::store().get_sealed::<Setting>(sealer) {
        Sealed::Good(setting) => (setting, SealStatus::Good, false),
        Sealed::Missing => (Setting::default(), SealStatus::Missing, false),
        Sealed::Rejected { why, raw } => {
            tracing::warn!("autonomy: the stored setting's seal is {}", why.as_str());
            let asked = Setting::from_json(&raw);
            let granted = asked.mode() != Mode::Ask || asked.user_displays || asked.unrestricted;
            (
                Setting::unsealed(Some(&raw)),
                SealStatus::Rejected(why),
                granted,
            )
        }
    }
}

/// The notice for a record rejected for `why`: only when the record asked
/// for more than Ask with both switches off, which the reset took away.
fn notice_for(why: Check, raw_granted: bool) -> Option<SealNotice> {
    if !raw_granted {
        return None;
    }
    Some(match why {
        Check::Unsealed => SealNotice::Updated,
        _ => SealNotice::Unverified,
    })
}

/// The setting's changes, counted: a save of one that isn't the latest is
/// dropped, so a save that waited never writes back an older setting.
static CHANGE: AtomicU64 = AtomicU64::new(0);
/// Held while a save writes, so saves land in the order of their changes.
static SAVING: Mutex<()> = Mutex::new(());
/// Saves still running off the main thread, for `flush`.
static PENDING: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// How long Stop waits for its save before the main thread goes on; the
/// save finishes off it.
const STOP_SAVE_WAIT: Duration = Duration::from_millis(100);

/// The latest change not known to be saved: a save that failed, such as
/// Stop's after the store waited seconds for another process, is saved
/// again as the app quits, so the next launch never reads the mode Stop
/// took away.
static UNSAVED: Mutex<Unsaved> = Mutex::new(Unsaved(None));

/// The change still to save, and its setting.
struct Unsaved(Option<(u64, Setting)>);

impl Unsaved {
    /// `change` is the latest; nothing earlier needs saving after it.
    fn mark(&mut self, change: u64, setting: Setting) {
        self.0 = Some((change, setting));
    }

    /// `change` is on disk.
    fn saved(&mut self, change: u64) {
        if self.0.as_ref().is_some_and(|(c, _)| *c == change) {
            self.0 = None;
        }
    }

    /// What still needs saving, when it is change `latest`.
    fn pending(&self, latest: u64) -> Option<(u64, Setting)> {
        self.0.clone().filter(|(c, _)| *c == latest)
    }
}

fn unsaved() -> parking_lot::MutexGuard<'static, Unsaved> {
    UNSAVED.lock()
}

/// Save `setting`, change `change`, unless a later change came since,
/// which saves itself. False when the store couldn't write it.
///
/// A save to Ask that can't be written, as Stop's when another process
/// holds the database's write lock, voids the stored record's seal (still
/// under `SAVING`, and only while it is the latest change), so the YOLO or
/// Auto still on disk loads as Ask even if the app ends before the save
/// lands. The save stays queued for `drain_saves`, which writes Ask, or
/// voids again when it still can't.
fn save(setting: &Setting, change: u64) -> bool {
    let _turn = SAVING.lock();
    if CHANGE.load(Ordering::Acquire) != change {
        return true;
    }
    let (store, sealer) = (crate::state::store(), crate::state::sealer());
    if store.put_sealed(setting, sealer) {
        unsaved().saved(change);
        return true;
    }
    tracing::warn!("autonomy: couldn't save the setting; it is saved again on quit");
    if setting.mode() == Mode::Ask && CHANGE.load(Ordering::Acquire) == change {
        if store.void_seal::<Setting>(sealer) {
            tracing::info!("autonomy: voided the stored setting's seal, so it loads as ask");
        } else {
            tracing::warn!(
                "autonomy: couldn't void the stored setting's seal; tried again on quit"
            );
        }
    }
    false
}

/// Save off the calling thread, waiting at most `STOP_SAVE_WAIT` for it:
/// the store may wait seconds for another process's lock, and Stop must
/// never wait that long. The save goes on after the wait.
fn save_soon(setting: Setting, change: u64) {
    let (done, finished) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("autonomy-save".into())
        .spawn(move || {
            save(&setting, change);
            done.send(()).ok();
        });
    match spawned {
        Ok(handle) => {
            if finished.recv_timeout(STOP_SAVE_WAIT).is_err() {
                tracing::warn!("autonomy: the save is still waiting for the store");
            }
            let mut pending = PENDING.lock();
            pending.retain(|h| !h.is_finished());
            pending.push(handle);
        }
        Err(error) => tracing::warn!("autonomy: couldn't start the save: {error}"),
    }
}

/// Wait for the saves still running, as the app quits, then save again
/// the latest change none of them saved, so a Stop just before the quit is
/// what the next launch reads.
pub(crate) fn drain_saves() {
    let pending = std::mem::take(&mut *PENDING.lock());
    for handle in pending {
        handle.join().ok();
    }
    let Some((change, setting)) = unsaved().pending(CHANGE.load(Ordering::Acquire)) else {
        return;
    };
    tracing::info!("autonomy: saving the setting again before quitting");
    for _ in 0..2 {
        if save(&setting, change) {
            return;
        }
    }
    tracing::warn!("autonomy: the setting couldn't be saved before quitting");
}

fn encode(mode: Mode) -> u8 {
    match mode {
        Mode::Ask => 0,
        Mode::Auto => 1,
        Mode::Yolo => 2,
    }
}

/// The mode now, from any thread.
pub(crate) fn mode() -> Mode {
    match MODE.load(Ordering::Acquire) {
        1 => Mode::Auto,
        2 => Mode::Yolo,
        _ => Mode::Ask,
    }
}

/// Whether agents may attach to the user's physical screens, from any thread.
pub(crate) fn user_displays() -> bool {
    USER_DISPLAYS.load(Ordering::Acquire)
}

/// Whether Agent Screen's safety blocks are disabled, from any thread.
pub(crate) fn unrestricted() -> bool {
    UNRESTRICTED.load(Ordering::Acquire)
}

/// Whether `bundle` is on the Protected App list (ignoring `unrestricted`),
/// callable from any thread.
pub(crate) fn is_protected_raw(bundle: Option<&str>) -> bool {
    let added = ADDED.lock().clone();
    autonomy::protected(bundle, &clients(), &added)
}

/// Whether `window` is currently Kept, callable from any thread.
pub(crate) fn is_kept_now(window: u32) -> bool {
    KEPT.lock().contains(&window)
}

/// Live off-thread check that an automatic Review Display transfer is still
/// authorized right before native window placement (#414).
/// Reads raw protection/kept status and lets `autonomy::decide` evaluate
/// `hands.unrestricted` once consistently against them.
pub(crate) fn review_window_allowed_now(window: u32, bundle: Option<&str>) -> bool {
    let mut hands = crate::mac::activity::hands();
    let mode = mode();
    hands.unrestricted = unrestricted();
    let subject = autonomy::Subject {
        protected: is_protected_raw(bundle),
        kept: is_kept_now(window),
        ..autonomy::Subject::default()
    };
    autonomy::decide(mode, autonomy::Crossing::ReviewWindow, subject, &hands)
        == autonomy::Decision::Go
}

/// Live off-thread check that an automatic User Window placement is still
/// authorized right before native window placement inside the move lane (#414).
/// Reads activity first and samples mode, `unrestricted`, `protected`, and
/// `kept` last immediately before `decide`.
pub(crate) fn user_window_allowed_now(window: u32, bundle: Option<&str>, in_transit: bool) -> bool {
    let in_use = if in_transit {
        crate::transit::viewer_in_use_now()
    } else {
        crate::mac::activity::in_use(window)
    };
    let pressed = crate::mac::activity::pressed_on(window);
    let mut hands = crate::mac::activity::hands();
    let mode = mode();
    hands.unrestricted = unrestricted();
    let subject = autonomy::Subject {
        protected: is_protected_raw(bundle),
        kept: is_kept_now(window),
        in_use,
        pressed,
    };
    autonomy::decide(mode, autonomy::Crossing::UserWindow, subject, &hands)
        == autonomy::Decision::Go
}

/// `get_diagnostics`' `autonomy`: the mode, the switches, and how long
/// since the last change.
pub(crate) fn diagnostics() -> Value {
    let snapshot = SNAPSHOT.lock().clone();
    match snapshot {
        Some(s) => json!({
            "mode": s.mode.as_str(),
            "allowUserDisplays": s.user_displays,
            "unrestricted": s.unrestricted,
            "sinceS": s.since.elapsed().as_secs(),
        }),
        None => json!({
            "mode": "ask",
            "allowUserDisplays": false,
            "unrestricted": false,
            "sinceS": null,
        }),
    }
}

/// A pipe connected for a session whose client started it from
/// `parent_pid`: the nearest ancestor that is an app with a bundle id is
/// the client's app, protected while the pipe lives. Reads processes, so
/// call it off the main thread.
pub(crate) fn client_connected(connection: u64, parent_pid: i32) {
    let mut pid = parent_pid;
    let mut bundle = None;
    for _ in 0..16 {
        if pid <= 1 {
            break;
        }
        if let Some(id) = crate::mac::app::bundle_id(pid) {
            bundle = Some(id);
            break;
        }
        match crate::mac::app::parent_pid(pid) {
            Some(parent) if parent != pid => pid = parent,
            _ => break,
        }
    }
    if let Some(bundle) = bundle {
        tracing::info!(
            "autonomy: the client of pipe connection {connection} runs in {bundle}, which no mode acts on"
        );
        CLIENTS.lock().insert(connection, bundle);
    } else {
        tracing::info!(
            "autonomy: the client of pipe connection {connection} runs in no app with a bundle id"
        );
    }
}

pub(crate) fn client_closed(connection: u64) {
    CLIENTS.lock().remove(&connection);
}

/// The apps the connected sessions' clients run in.
pub(crate) fn clients() -> BTreeSet<String> {
    CLIENTS.lock().values().cloned().collect()
}

/// Whether the app of process `pid` is on the Protected Apps list, ignoring
/// the `unrestricted` override. Any thread.
pub(crate) fn is_protected_pid_raw(pid: i32) -> bool {
    let bundle = crate::mac::app::bundle_id(pid);
    let added = ADDED.lock().clone();
    autonomy::protected(bundle.as_deref(), &clients(), &added)
}

/// Whether the app of process `pid` is a Protected App now (false when
/// `unrestricted` is enabled). Any thread.
pub(crate) fn protected_pid(pid: i32) -> bool {
    !unrestricted() && is_protected_pid_raw(pid)
}

fn mono_ms() -> u64 {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    u64::try_from(START.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What the Input Queue reads: this Mac's mode, Protected Apps, and clocks.
pub(crate) fn gate() -> agent_screen_model::input_queue::Gate {
    agent_screen_model::input_queue::Gate {
        mode,
        protected: protected_pid,
        mono_ms,
        wall_ms,
    }
}

/// The activity monitor runs while the mode is Auto, and only then.
pub(crate) fn sync_monitor(mode: Mode) {
    crate::mac::hotkey::sync(mode);
    if mode == Mode::Auto {
        crate::mac::activity::start();
    } else {
        crate::mac::activity::stop();
    }
}

/// A Window Request waiting in Auto for a window In Use: a line on the
/// display's tile and in the Viewer header, with no card (ADR 0025).
pub(crate) struct WindowWait {
    pub serial: u64,
    pub window: agent_screen_model::request::NamedWindow,
    pub since: Instant,
    answer: Option<futures::channel::oneshot::Sender<WaitAnswer>>,
}

/// The user's answer on the waiting line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitAnswer {
    /// Hand Over: the user's own Handover.
    HandOver,
    /// Keep: the window becomes a Kept Window.
    Keep,
}

impl WindowWait {
    pub(crate) fn new(
        serial: u64,
        window: agent_screen_model::request::NamedWindow,
    ) -> (Self, futures::channel::oneshot::Receiver<WaitAnswer>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (
            Self {
                serial,
                window,
                since: Instant::now(),
                answer: Some(tx),
            },
            rx,
        )
    }

    /// The user answered. False when it was answered already.
    pub(crate) fn answer(&mut self, answer: WaitAnswer) -> bool {
        self.answer.take().is_some_and(|tx| tx.send(answer).is_ok())
    }

    pub(crate) fn answered(&self) -> bool {
        self.answer.is_none()
    }
}

/// Why the mode left a Window Request to the user, for its card's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardNote {
    Kept,
    Protected(String),
    ReviewInAuto,
    ScreenLocked,
}

impl CardNote {
    pub(crate) fn from_ask_reason(reason: Option<autonomy::AskReason>, app: &str) -> Option<Self> {
        match reason? {
            autonomy::AskReason::KeptWindow => Some(Self::Kept),
            autonomy::AskReason::ProtectedApp => Some(Self::Protected(app.to_string())),
            autonomy::AskReason::ReviewWindowInAuto => Some(Self::ReviewInAuto),
            autonomy::AskReason::ScreenLocked => Some(Self::ScreenLocked),
            autonomy::AskReason::AskMode => None,
        }
    }
}

/// Who changed the mode, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Settings,
    Menu,
    InputBar,
    /// The Stop chord, ⌃⌥⌘..
    Chord,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Menu => "menu",
            Self::InputBar => "input bar",
            Self::Chord => "stop chord",
        }
    }
}

/// When `commit` saves.
#[derive(Clone, Copy)]
enum Save {
    Now,
    Soon,
}

/// The setting, in `Core`, and the Kept Windows of every session.
pub(crate) struct Autonomy {
    pub setting: Setting,
    pub kept: Kept,
    since: Instant,
}

impl Autonomy {
    pub(crate) fn load() -> Self {
        let (setting, seal, granted) = load_setting();
        *SEAL.lock() = Some(seal);
        let mut autonomy = Self {
            setting,
            kept: Kept::default(),
            since: Instant::now(),
        };
        autonomy.publish();
        tracing::info!(
            "autonomy: {} at launch (seal {})",
            autonomy.setting.mode().as_str(),
            seal.as_str()
        );
        if let SealStatus::Rejected(why) = seal {
            *NOTICE.lock() = notice_for(why, granted);
            // Without the key nothing can be sealed: the next change tries.
            if why != Check::NoKey {
                autonomy.commit(
                    &format!("autonomy: reset to ask (seal {})", why.as_str()),
                    Save::Now,
                );
            }
        }
        autonomy
    }

    pub(crate) fn mode(&self) -> Mode {
        self.setting.mode()
    }

    fn publish(&self) {
        MODE.store(encode(self.mode()), Ordering::Release);
        USER_DISPLAYS.store(self.setting.user_displays, Ordering::Release);
        UNRESTRICTED.store(self.setting.unrestricted, Ordering::Release);
        ADDED.lock().clone_from(&self.setting.protected);
        *SNAPSHOT.lock() = Some(Snapshot {
            mode: self.mode(),
            user_displays: self.setting.user_displays,
            unrestricted: self.setting.unrestricted,
            since: self.since,
        });
    }

    /// The one place a changed setting goes: published to other threads
    /// first, so it takes effect at once, logged with `line`, then saved.
    /// `Save::Soon` saves off the main thread, for what takes power away
    /// (Stop), which must never wait on the store.
    fn commit(&mut self, line: &str, when: Save) {
        self.since = Instant::now();
        self.publish();
        tracing::info!("{line}");
        crate::lifecycle::line(line);
        let change = CHANGE.fetch_add(1, Ordering::AcqRel) + 1;
        unsaved().mark(change, self.setting.clone());
        match when {
            Save::Now => {
                save(&self.setting, change);
            }
            Save::Soon => save_soon(self.setting.clone(), change),
        }
    }

    fn mode_line(&self, before: Mode, source: Source) -> String {
        format!(
            "autonomy: {} -> {} ({})",
            before.as_str(),
            self.mode().as_str(),
            source.as_str()
        )
    }

    /// The user picked `mode`. True when it changed anything.
    pub(crate) fn choose(&mut self, mode: Mode, source: Source) -> bool {
        let before = self.mode();
        let old = self.setting.clone();
        self.setting.choose(mode);
        if self.setting == old {
            return false;
        }
        self.commit(&self.mode_line(before, source), Save::Now);
        true
    }

    /// Stop: always Ask. True when the mode was Auto or YOLO.
    pub(crate) fn stop(&mut self, source: Source) -> bool {
        let before = self.mode();
        if before == Mode::Ask {
            return false;
        }
        self.setting.stop();
        self.commit(&self.mode_line(before, source), Save::Soon);
        true
    }

    /// The user toggled whether agents may attach to physical screens.
    pub(crate) fn set_user_displays(&mut self, on: bool, source: Source) -> bool {
        if self.setting.user_displays == on {
            return false;
        }
        self.setting.set_user_displays(on);
        self.commit(
            &format!(
                "autonomy: allowUserDisplays -> {} ({})",
                if on { "on" } else { "off" },
                source.as_str()
            ),
            Save::Now,
        );
        true
    }

    /// The user toggled unrestricted mode (no blocks on Protected Apps,
    /// System Prompts, password fields, Secure Input or Kept Windows).
    /// Saved; only the user turns it off (ADR 0032).
    pub(crate) fn set_unrestricted(&mut self, on: bool, source: Source) -> bool {
        if self.setting.unrestricted == on {
            return false;
        }
        self.setting.set_unrestricted(on);
        self.commit(
            &format!(
                "autonomy: unrestricted -> {} ({})",
                if on { "on" } else { "off" },
                source.as_str()
            ),
            Save::Now,
        );
        true
    }

    /// Whether the app `bundle` is a Protected App now.
    pub(crate) fn protected(&self, bundle: Option<&str>) -> bool {
        if self.setting.unrestricted {
            return false;
        }
        autonomy::protected(bundle, &clients(), &self.setting.protected)
    }

    /// The resolved list, for `debugAutonomy`: exact ids, prefixes ending in
    /// a dot, the clients' apps and the user's additions.
    pub(crate) fn protected_list(&self) -> Vec<String> {
        let mut list: Vec<String> = autonomy::PROTECTED
            .iter()
            .chain(autonomy::PROTECTED_PREFIXES)
            .map(ToString::to_string)
            .collect();
        list.extend(clients());
        list.extend(self.setting.protected.iter().cloned());
        list.sort();
        list.dedup();
        list
    }

    /// The user took window `window` back, or answered Keep for it.
    pub(crate) fn keep(&mut self, window: u32) {
        if window != 0 {
            self.kept.keep(window);
            KEPT.lock().insert(window);
        }
    }

    /// The user handed it over themselves, or their words named it.
    pub(crate) fn release(&mut self, window: u32) {
        self.kept.release(window);
        KEPT.lock().remove(&window);
    }

    /// `get_diagnostics`' shape, from the main thread.
    pub(crate) fn json(&self) -> Value {
        json!({
            "mode": self.mode().as_str(),
            "allowUserDisplays": self.setting.user_displays,
            "unrestricted": self.setting.unrestricted,
            "sinceS": self.since.elapsed().as_secs(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Unsaved;
    use agent_screen_model::autonomy::{Mode, Setting};

    fn setting(mode: Mode) -> Setting {
        let mut setting = Setting::default();
        setting.choose(mode);
        setting
    }

    #[test]
    fn launch_tells_the_user_only_when_the_reset_took_something_away() {
        use super::{Check, SealNotice, notice_for};
        assert_eq!(notice_for(Check::Unsealed, true), Some(SealNotice::Updated));
        for why in [Check::Forged, Check::Stale, Check::NoKey] {
            assert_eq!(notice_for(why, true), Some(SealNotice::Unverified));
            assert_eq!(notice_for(why, false), None);
        }
        assert_eq!(notice_for(Check::Unsealed, false), None);
    }

    #[test]
    fn a_failed_save_stays_to_save_until_a_later_one_lands() {
        let mut unsaved = Unsaved(None);
        unsaved.mark(1, setting(Mode::Auto));
        unsaved.saved(1);
        assert!(unsaved.pending(1).is_none());

        // Stop's save failed: what Stop chose is still to save on quit.
        unsaved.mark(2, setting(Mode::Ask));
        assert_eq!(unsaved.pending(2).map(|(_, s)| s.mode()), Some(Mode::Ask));
        // An earlier save landing late doesn't clear it.
        unsaved.saved(1);
        assert!(unsaved.pending(2).is_some());

        // A later change supersedes it, and its save clears both.
        unsaved.mark(3, setting(Mode::Ask));
        assert!(unsaved.pending(2).is_none());
        unsaved.saved(3);
        assert!(unsaved.pending(3).is_none());
    }
}
