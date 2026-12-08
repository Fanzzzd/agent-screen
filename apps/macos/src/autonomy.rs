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
//!
//! YOLO stays in memory and ends when the app restarts, except across the
//! app's own update restart (ADR 0037): just before it, a sealed ticket
//! is written, and the next launch takes it once and turns YOLO back on
//! only when `yolo_resume::admit` says so. Whenever YOLO ends, any ticket
//! is removed and its seal retired.

use crate::i18n::t;
use agent_screen_model::autonomy::{self, Kept, Mode, Setting, YoloEnd};
use agent_screen_model::yolo_resume::{self, Reason, Ticket};
use agent_screen_store::{Check, Sealed};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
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
    stored: Mode,
    yolo_ended: Option<YoloEnd>,
    user_displays: bool,
    unrestricted: bool,
    since: Instant,
}

/// What the seal said at launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SealStatus {
    Good,
    Missing,
    Rejected(Check),
}

impl SealStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SealStatus::Good => "good",
            SealStatus::Missing => "missing",
            SealStatus::Rejected(why) => why.as_str(),
        }
    }
}

/// The line Settings shows when launch reset the setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SealNotice {
    /// The record was from before seals.
    Updated,
    /// The record's seal didn't check, or the key couldn't be read.
    Unverified,
}

impl SealNotice {
    pub fn line(self) -> &'static str {
        match self {
            SealNotice::Updated => t(
                "Autonomy settings were reset to Ask after this update.",
                "本次更新后，自主模式已重置为「询问」",
            ),
            SealNotice::Unverified => t(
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
pub fn seal_status() -> SealStatus {
    SEAL.lock()
        .unwrap_or_else(|e| e.into_inner())
        .unwrap_or(SealStatus::Missing)
}

/// The notice Settings shows this launch, if any.
pub fn seal_notice() -> Option<SealNotice> {
    let preview = *NOTICE_PREVIEW.lock().unwrap_or_else(|e| e.into_inner());
    preview.or(*NOTICE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Show `notice` in Settings in place of the real one, for a preview.
pub fn preview_seal_notice(notice: Option<SealNotice>) {
    *NOTICE_PREVIEW.lock().unwrap_or_else(|e| e.into_inner()) = notice;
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
            log::warn!("autonomy: the stored setting's seal is {}", why.as_str());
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

fn unsaved() -> std::sync::MutexGuard<'static, Unsaved> {
    UNSAVED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Save `setting`, change `change`, unless a later change came since,
/// which saves itself. False when the store couldn't write it.
fn save(setting: &Setting, change: u64) -> bool {
    let _turn = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    if CHANGE.load(Ordering::Acquire) != change {
        return true;
    }
    if crate::state::store().put_sealed(setting, crate::state::sealer()) {
        unsaved().saved(change);
        true
    } else {
        log::warn!("autonomy: couldn't save the setting; it is saved again on quit");
        false
    }
}

/// Save off the calling thread, waiting at most `STOP_SAVE_WAIT` for it:
/// the store may wait seconds for another process's lock, and Stop must
/// never wait that long. The save goes on after the wait. `retire` is the
/// ticket count `ask_retire` returned when YOLO ended here.
fn save_soon(setting: Setting, change: u64, retire: Option<u64>) {
    let (done, finished) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("autonomy-save".into())
        .spawn(move || {
            if let Some(issued) = retire {
                retire_ticket(issued);
            }
            save(&setting, change);
            let _ = done.send(());
        });
    match spawned {
        Ok(handle) => {
            if finished.recv_timeout(STOP_SAVE_WAIT).is_err() {
                log::warn!("autonomy: the save is still waiting for the store");
            }
            let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
            pending.retain(|h| !h.is_finished());
            pending.push(handle);
        }
        Err(error) => {
            log::warn!("autonomy: couldn't start the save: {error}");
            if let Some(issued) = retire {
                retire_ticket(issued);
            }
        }
    }
}

/// Tickets issued this launch. Changes only under `SAVING`, so a
/// retirement YOLO's end asked for before a ticket was issued, while
/// YOLO was on again, sees it and leaves that ticket alone.
static ISSUED: AtomicU64 = AtomicU64::new(0);
/// The retirement still to do, as the count of tickets issued when YOLO
/// ended: one that failed, or that a save thread hasn't reached, is done
/// again as the app quits.
static UNRETIRED: Mutex<Option<u64>> = Mutex::new(None);

fn unretired() -> std::sync::MutexGuard<'static, Option<u64>> {
    UNRETIRED.lock().unwrap_or_else(|e| e.into_inner())
}

/// YOLO ended: note a retirement to do, and return the ticket count it
/// covers, for `retire_ticket`.
fn ask_retire() -> u64 {
    let issued = ISSUED.load(Ordering::Acquire);
    *unretired() = Some(issued);
    issued
}

/// YOLO ended when `issued` tickets had been issued: remove any ticket to
/// resume it and retire its seal, so neither it nor a copy of it turns
/// YOLO back on at the next launch. Nothing when a ticket was issued
/// since, with YOLO on again: that one is the live ticket. False when the
/// store couldn't retire it.
fn retire_ticket(issued: u64) -> bool {
    let _turn = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    if ISSUED.load(Ordering::Acquire) != issued {
        log::info!("autonomy: kept the newer ticket to resume yolo");
        return true;
    }
    if crate::state::store().retire_sealed::<Ticket>(crate::state::sealer()) {
        let mut pending = unretired();
        if *pending == Some(issued) {
            *pending = None;
        }
        log::info!("autonomy: retired any ticket to resume yolo");
        true
    } else {
        log::warn!(
            "autonomy: couldn't retire the ticket to resume yolo; it is retired again on quit"
        );
        false
    }
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Write the ticket that turns YOLO back on after this restart (ADR
/// 0037), when YOLO is on now, the screen is unlocked and this login
/// session is on the console. False when it wrote nothing. Holds
/// `SAVING` throughout, and reads YOLO as published under it, so a Stop's
/// retirement waiting on a save thread lands wholly before or after it.
fn issue_ticket(reason: Reason) -> bool {
    use crate::mac::cg;
    let _turn = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let refused = if mode() != Mode::Yolo {
        Some("yolo is off")
    } else if cg::screen_locked() {
        Some("the screen is locked")
    } else if !cg::on_console_session() {
        Some("the session isn't on the console")
    } else {
        None
    };
    if let Some(why) = refused {
        log::info!("autonomy: no ticket to resume yolo ({why})");
        return false;
    }
    let (boot, session) = (cg::boot_session(), cg::session_uuid());
    if boot.is_empty() || session.is_empty() {
        log::warn!("autonomy: no ticket to resume yolo (no boot or session id)");
        return false;
    }
    let ticket = Ticket {
        issued_ms: wall_ms(),
        boot,
        session,
        from_version: agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
        reason,
    };
    // YOLO is on now: a retirement asked for before this belongs to a
    // YOLO that already ended, and must not remove this ticket.
    ISSUED.fetch_add(1, Ordering::AcqRel);
    *unretired() = None;
    let written = crate::state::store().put_sealed(&ticket, crate::state::sealer());
    let line = if written {
        format!(
            "autonomy: wrote a ticket to resume yolo ({})",
            reason.as_str()
        )
    } else {
        format!(
            "autonomy: couldn't write a ticket to resume yolo ({})",
            reason.as_str()
        )
    };
    log::info!("{line}");
    crate::lifecycle::line(&line);
    written
}

/// `issue_ticket` from outside `Core`, as Sparkle relaunches the app: YOLO
/// as published to other threads.
pub fn issue_resume_now(reason: Reason) -> bool {
    issue_ticket(reason)
}

/// What launch did with a ticket to resume YOLO, for `debugAutonomy`.
#[derive(Clone, Debug, Default)]
pub struct Resume {
    /// YOLO came back on.
    pub resumed: bool,
    /// "resumed", "missing", why the seal was rejected ("stale",
    /// "forged", …) or why `admit` refused it ("expired", …).
    pub outcome: &'static str,
    /// The ticket, when one could be read.
    pub ticket: Option<Ticket>,
}

/// Take the ticket at launch, always, so a stale or orphaned one is
/// consumed at once, and admit it only with the setting's seal good and
/// the setting saying YOLO was on at the restart.
fn take_ticket(seal: SealStatus, yolo_ended: Option<YoloEnd>) -> Resume {
    use crate::mac::cg;
    match crate::state::store().take_sealed::<Ticket>(crate::state::sealer()) {
        Sealed::Missing => Resume {
            resumed: false,
            outcome: "missing",
            ticket: None,
        },
        Sealed::Rejected { why, raw } => Resume {
            resumed: false,
            outcome: why.as_str(),
            ticket: Ticket::from_json(&raw),
        },
        Sealed::Good(ticket) => {
            let (boot, session) = (cg::boot_session(), cg::session_uuid());
            let now = yolo_resume::Now {
                wall_ms: wall_ms(),
                boot: &boot,
                session: &session,
                on_console: cg::on_console_session(),
                locked: cg::screen_locked(),
            };
            let admitted = yolo_resume::admit(&ticket, &now, seal == SealStatus::Good, yolo_ended);
            Resume {
                resumed: admitted.is_ok(),
                outcome: admitted.err().map_or("resumed", |r| r.as_str()),
                ticket: Some(ticket),
            }
        }
    }
}

/// Wait for the saves still running, as the app quits, then do again the
/// ticket retirement and the latest save none of them finished, so a Stop
/// just before the quit is what the next launch reads.
pub fn drain_saves() {
    let pending = std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    for handle in pending {
        let _ = handle.join();
    }
    let retire = *unretired();
    if let Some(issued) = retire {
        log::info!("autonomy: retiring the ticket to resume yolo again before quitting");
        if !(0..2).any(|_| retire_ticket(issued)) {
            log::warn!("autonomy: the ticket to resume yolo couldn't be retired before quitting");
        }
    }
    let Some((change, setting)) = unsaved().pending(CHANGE.load(Ordering::Acquire)) else {
        return;
    };
    log::info!("autonomy: saving the setting again before quitting");
    for _ in 0..2 {
        if save(&setting, change) {
            return;
        }
    }
    log::warn!("autonomy: the setting couldn't be saved before quitting");
}

fn encode(mode: Mode) -> u8 {
    match mode {
        Mode::Ask => 0,
        Mode::Auto => 1,
        Mode::Yolo => 2,
    }
}

/// The mode now, from any thread.
pub fn mode() -> Mode {
    match MODE.load(Ordering::Acquire) {
        1 => Mode::Auto,
        2 => Mode::Yolo,
        _ => Mode::Ask,
    }
}

/// Whether agents may attach to the user's physical screens, from any thread.
pub fn user_displays() -> bool {
    USER_DISPLAYS.load(Ordering::Acquire)
}

/// Whether Agent Screen's safety blocks are disabled, from any thread.
pub fn unrestricted() -> bool {
    UNRESTRICTED.load(Ordering::Acquire)
}

/// Whether `bundle` is on the Protected App list (ignoring `unrestricted`),
/// callable from any thread.
pub fn is_protected_raw(bundle: Option<&str>) -> bool {
    let added = ADDED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    autonomy::protected(bundle, &clients(), &added)
}

/// Whether `window` is currently Kept, callable from any thread.
pub fn is_kept_now(window: u32) -> bool {
    KEPT.lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&window)
}

/// Live off-thread check that an automatic Review Display transfer is still
/// authorized right before native window placement (#414).
/// Reads raw protection/kept status and lets `autonomy::decide` evaluate
/// `hands.unrestricted` once consistently against them.
pub fn review_window_allowed_now(window: u32, bundle: Option<&str>) -> bool {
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
pub fn user_window_allowed_now(window: u32, bundle: Option<&str>, in_transit: bool) -> bool {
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

/// `get_diagnostics`' `autonomy`: the mode, the stored one, why YOLO last
/// ended, and how long since the last change.
pub fn diagnostics() -> Value {
    let snapshot = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match snapshot {
        Some(s) => json!({
            "mode": s.mode.as_str(),
            "stored": s.stored.as_str(),
            "yoloEnded": s.yolo_ended.map(YoloEnd::as_str),
            "allowUserDisplays": s.user_displays,
            "unrestricted": s.unrestricted,
            "sinceS": s.since.elapsed().as_secs(),
        }),
        None => json!({
            "mode": "ask",
            "stored": "ask",
            "yoloEnded": null,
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
pub fn client_connected(connection: u64, parent_pid: i32) {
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
    match bundle {
        Some(bundle) => {
            log::info!(
                "autonomy: the client of pipe connection {connection} runs in {bundle}, which no mode acts on"
            );
            CLIENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(connection, bundle);
        }
        None => log::info!(
            "autonomy: the client of pipe connection {connection} runs in no app with a bundle id"
        ),
    }
}

pub fn client_closed(connection: u64) {
    CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&connection);
}

/// The apps the connected sessions' clients run in.
pub fn clients() -> BTreeSet<String> {
    CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect()
}

/// Whether the app of process `pid` is on the Protected Apps list, ignoring
/// the `unrestricted` override. Any thread.
pub fn is_protected_pid_raw(pid: i32) -> bool {
    let bundle = crate::mac::app::bundle_id(pid);
    let added = ADDED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    autonomy::protected(bundle.as_deref(), &clients(), &added)
}

/// Whether the app of process `pid` is a Protected App now (false when
/// `unrestricted` is enabled). Any thread.
pub fn protected_pid(pid: i32) -> bool {
    !unrestricted() && is_protected_pid_raw(pid)
}

/// The activity monitor runs while the mode is Auto, and only then.
pub fn sync_monitor(mode: Mode) {
    crate::mac::hotkey::sync(mode);
    if mode == Mode::Auto {
        crate::mac::activity::start();
    } else {
        crate::mac::activity::stop();
    }
}

/// A Window Request waiting in Auto for a window In Use: a line on the
/// display's tile and in the Viewer header, with no card (ADR 0025).
pub struct WindowWait {
    pub serial: u64,
    pub window: agent_screen_model::request::NamedWindow,
    pub since: Instant,
    answer: Option<futures::channel::oneshot::Sender<WaitAnswer>>,
}

/// The user's answer on the waiting line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitAnswer {
    /// Hand Over: the user's own Handover.
    HandOver,
    /// Keep: the window becomes a Kept Window.
    Keep,
}

impl WindowWait {
    pub fn new(
        serial: u64,
        window: agent_screen_model::request::NamedWindow,
    ) -> (Self, futures::channel::oneshot::Receiver<WaitAnswer>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        (
            WindowWait {
                serial,
                window,
                since: Instant::now(),
                answer: Some(tx),
            },
            rx,
        )
    }

    /// The user answered. False when it was answered already.
    pub fn answer(&mut self, answer: WaitAnswer) -> bool {
        self.answer.take().is_some_and(|tx| tx.send(answer).is_ok())
    }

    pub fn answered(&self) -> bool {
        self.answer.is_none()
    }
}

/// Why the mode left a Window Request to the user, for its card's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardNote {
    Kept,
    Protected(String),
    ReviewInAuto,
    ScreenLocked,
}

impl CardNote {
    pub fn from_ask_reason(reason: Option<autonomy::AskReason>, app: &str) -> Option<Self> {
        match reason? {
            autonomy::AskReason::KeptWindow => Some(CardNote::Kept),
            autonomy::AskReason::ProtectedApp => Some(CardNote::Protected(app.to_string())),
            autonomy::AskReason::ReviewWindowInAuto => Some(CardNote::ReviewInAuto),
            autonomy::AskReason::ScreenLocked => Some(CardNote::ScreenLocked),
            autonomy::AskReason::AskMode => None,
        }
    }
}

/// Who changed the mode, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Settings,
    Menu,
    InputBar,
    /// The Stop chord, ⌃⌥⌘..
    Chord,
    /// The YOLO Resumed card's Stop (ADR 0037).
    Card,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Settings => "settings",
            Source::Menu => "menu",
            Source::InputBar => "input bar",
            Source::Chord => "stop chord",
            Source::Card => "yolo resumed card",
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
pub struct Autonomy {
    pub setting: Setting,
    pub kept: Kept,
    since: Instant,
    /// What launch did with a ticket to resume YOLO (ADR 0037).
    resume: Resume,
}

impl Autonomy {
    pub fn load() -> Self {
        let (setting, seal, granted) = load_setting();
        *SEAL.lock().unwrap_or_else(|e| e.into_inner()) = Some(seal);
        let resume = take_ticket(seal, setting.yolo_ended);
        let mut autonomy = Autonomy {
            setting,
            kept: Kept::default(),
            since: Instant::now(),
            resume,
        };
        if autonomy.resume.resumed {
            // As the user left it: the record already says what YOLO
            // writes, so nothing is saved, and the record never says YOLO.
            autonomy.setting.resume_yolo();
        }
        let line = format!(
            "autonomy: ticket to resume yolo at launch: {}{}",
            autonomy.resume.outcome,
            autonomy
                .resume
                .ticket
                .as_ref()
                .map(|t| format!(" ({} from {})", t.reason.as_str(), t.from_version))
                .unwrap_or_default()
        );
        log::info!("{line}");
        if autonomy.resume.outcome != "missing" {
            crate::lifecycle::line(&line);
        }
        autonomy.publish();
        log::info!(
            "autonomy: {} at launch (seal {})",
            autonomy.setting.mode().as_str(),
            seal.as_str()
        );
        if let SealStatus::Rejected(why) = seal {
            *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = notice_for(why, granted);
            // Without the key nothing can be sealed: the next change tries.
            if why != Check::NoKey {
                autonomy.commit(
                    format!("autonomy: reset to ask (seal {})", why.as_str()),
                    Save::Now,
                );
            }
        }
        autonomy
    }

    pub fn mode(&self) -> Mode {
        self.setting.mode()
    }

    /// Agent Screen is about to restart to update itself (ADR 0037):
    /// write the ticket that turns YOLO back on at the next launch. False,
    /// writing nothing, unless YOLO is on, the screen is unlocked and this
    /// session is on the console.
    pub fn issue_resume(&self, reason: Reason) -> bool {
        // `commit` publishes every change, so the published mode is this
        // setting's.
        debug_assert_eq!(self.setting.yolo, mode() == Mode::Yolo);
        issue_ticket(reason)
    }

    /// YOLO came back on at this launch, after an update restart.
    pub fn yolo_resumed(&self) -> bool {
        self.resume.resumed
    }

    /// What launch did with a ticket, for `debugAutonomy`.
    pub fn resume_json(&self) -> Value {
        json!({
            "resumed": self.resume.resumed,
            "resumeOutcome": self.resume.outcome,
            "resumeReason": self.resume.ticket.as_ref().map(|t| t.reason.as_str()),
            "resumeTicket": self.resume.ticket.as_ref().map(Ticket::to_json),
        })
    }

    fn publish(&self) {
        MODE.store(encode(self.mode()), Ordering::Release);
        USER_DISPLAYS.store(self.setting.user_displays, Ordering::Release);
        UNRESTRICTED.store(self.setting.unrestricted, Ordering::Release);
        ADDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone_from(&self.setting.protected);
        *SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Snapshot {
            mode: self.mode(),
            stored: self.setting.base.mode(),
            yolo_ended: self.setting.yolo_ended,
            user_displays: self.setting.user_displays,
            unrestricted: self.setting.unrestricted,
            since: self.since,
        });
    }

    /// The one place a changed setting goes: published to other threads
    /// first, so it takes effect at once, logged with `line`, then saved.
    /// `Save::Soon` saves off the main thread, for what takes power away
    /// (Stop, YOLO ending), which must never wait on the store.
    fn commit(&mut self, line: String, when: Save) {
        self.since = Instant::now();
        // YOLO as published before this change: when it ends here, any
        // ticket to resume it goes too.
        let retire = (MODE.load(Ordering::Acquire) == encode(Mode::Yolo) && !self.setting.yolo)
            .then(ask_retire);
        self.publish();
        log::info!("{line}");
        crate::lifecycle::line(&line);
        let change = CHANGE.fetch_add(1, Ordering::AcqRel) + 1;
        unsaved().mark(change, self.setting.clone());
        match when {
            Save::Now => {
                if let Some(issued) = retire {
                    retire_ticket(issued);
                }
                save(&self.setting, change);
            }
            Save::Soon => save_soon(self.setting.clone(), change, retire),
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
    pub fn choose(&mut self, mode: Mode, source: Source) -> bool {
        let before = self.mode();
        let old = self.setting.clone();
        self.setting.choose(mode);
        if self.setting == old {
            return false;
        }
        self.commit(self.mode_line(before, source), Save::Now);
        true
    }

    /// Stop: always Ask. True when the mode was Auto or YOLO.
    pub fn stop(&mut self, source: Source) -> bool {
        let before = self.mode();
        if before == Mode::Ask {
            return false;
        }
        self.setting.stop();
        self.commit(self.mode_line(before, source), Save::Soon);
        true
    }

    /// YOLO ended by itself. True when it was on.
    pub fn end_yolo(&mut self, why: YoloEnd) -> bool {
        if !self.setting.end_yolo(why) {
            return false;
        }
        let line = format!(
            "autonomy: yolo ended ({}) -> {}",
            why.as_str(),
            self.mode().as_str()
        );
        self.commit(line, Save::Soon);
        true
    }

    /// The user toggled whether agents may attach to physical screens.
    pub fn set_user_displays(&mut self, on: bool, source: Source) -> bool {
        if self.setting.user_displays == on {
            return false;
        }
        self.setting.set_user_displays(on);
        self.commit(
            format!(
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
    pub fn set_unrestricted(&mut self, on: bool, source: Source) -> bool {
        if self.setting.unrestricted == on {
            return false;
        }
        self.setting.set_unrestricted(on);
        self.commit(
            format!(
                "autonomy: unrestricted -> {} ({})",
                if on { "on" } else { "off" },
                source.as_str()
            ),
            Save::Now,
        );
        true
    }

    /// Whether the app `bundle` is a Protected App now.
    pub fn protected(&self, bundle: Option<&str>) -> bool {
        if self.setting.unrestricted {
            return false;
        }
        autonomy::protected(bundle, &clients(), &self.setting.protected)
    }

    /// The resolved list, for `debugAutonomy`: exact ids, prefixes ending in
    /// a dot, the clients' apps and the user's additions.
    pub fn protected_list(&self) -> Vec<String> {
        let mut list: Vec<String> = autonomy::PROTECTED
            .iter()
            .chain(autonomy::PROTECTED_PREFIXES)
            .map(|s| s.to_string())
            .collect();
        list.extend(clients());
        list.extend(self.setting.protected.iter().cloned());
        list.sort();
        list.dedup();
        list
    }

    /// The user took window `window` back, or answered Keep for it.
    pub fn keep(&mut self, window: u32) {
        if window != 0 {
            self.kept.keep(window);
            KEPT.lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(window);
        }
    }

    /// The user handed it over themselves, or their words named it.
    pub fn release(&mut self, window: u32) {
        self.kept.release(window);
        KEPT.lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&window);
    }

    /// `get_diagnostics`' shape, from the main thread.
    pub fn json(&self) -> Value {
        json!({
            "mode": self.mode().as_str(),
            "stored": self.setting.base.mode().as_str(),
            "yoloEnded": self.setting.yolo_ended.map(YoloEnd::as_str),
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
