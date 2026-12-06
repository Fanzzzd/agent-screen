//! Keys through the user's input method, the one exception to typing in the
//! background (ADR 0008). An input method composes only for the frontmost
//! app, so for one call the agent's app becomes frontmost, the keys go in
//! as the keyboard's would, and the user's app comes back to the front.
//!
//! While it lasts the user's keyboard belongs to the agent: keys the user
//! types reach the agent's app. So it runs only after the user has left
//! the keyboard and pointer alone for a moment, stops the moment they touch
//! either, and gives up at `BORROW_DEADLINE`. Its rules are
//! `agent_screen_model::ime`.

use super::{app, ax};
use crate::keychord::KeyChord;
use crate::model::WindowTarget;
use agent_screen_model::ime::{
    BorrowCheck, BorrowStop, KEY_HELD, TouchSigns, fits_one_borrow, key_up_wait, resolve_user_idle,
    user_touched,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString};
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation};
use std::thread;
use std::time::{Duration, Instant};

/// The user must have left the keyboard and pointer alone this long.
pub const QUIET: Duration = Duration::from_secs(2);

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: CGEventSourceStateID, kind: u32) -> f64;
    fn TISCopyCurrentKeyboardInputSource() -> *mut std::ffi::c_void;
    fn TISCreateInputSourceList(
        properties: *const std::ffi::c_void,
        include_all: bool,
    ) -> *mut CFArray;
    fn TISSelectInputSource(source: *mut std::ffi::c_void) -> i32;
    fn TISGetInputSourceProperty(
        source: *mut std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;
    static kTISPropertyInputSourceID: *const std::ffi::c_void;
    static kTISPropertyBundleID: *const std::ffi::c_void;
    static kTISPropertyInputSourceType: *const std::ffi::c_void;
    static kTISTypeKeyboardLayout: *const std::ffi::c_void;
    fn CFArrayGetCount(array: &CFArray) -> isize;
    fn CFArrayGetValueAtIndex(array: &CFArray, index: isize) -> *const std::ffi::c_void;
    fn CFRelease(object: *const std::ffi::c_void);
    fn CFRetain(object: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn IsSecureEventInputEnabled() -> bool;
}

/// The agent's app this module brought to the front, 0 for none. The guard
/// that gives the front back to the user's app leaves it alone (issue #67).
static HOLDING: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Whether a call here holds the front for `pid` now.
pub fn holding(pid: i32) -> bool {
    HOLDING.load(std::sync::atomic::Ordering::Relaxed) == pid
}

/// When Agent Screen last posted an event, and how long the user had been
/// idle just before.
static POSTED: std::sync::Mutex<Option<(Instant, f64)>> = std::sync::Mutex::new(None);

/// Note an event Agent Screen is about to post. Posted events reset the HID
/// idle timer as the user's do (ADR 0007), so `user_idle` tells them apart.
pub fn note_posted() {
    let idle = user_idle();
    *POSTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), idle));
}

/// Seconds since the user last touched the keyboard, pointer or trackpad.
/// When the idle timer was last reset by an event Agent Screen posted, the
/// user's idle time runs from before it; what the input observer saw of
/// the user counts whatever Agent Screen posted (`resolve_user_idle`).
pub fn user_idle() -> f64 {
    let raw =
        unsafe { CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, !0) };
    let posted = *POSTED.lock().unwrap_or_else(|e| e.into_inner());
    resolve_user_idle(
        raw,
        super::real_input::observer_user_idle(),
        posted.map(|(at, before)| (at.elapsed().as_secs_f64(), before)),
    )
}

/// How a borrow ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Typed {
    All,
    /// The user pressed Stop on the Input Bar after this many keys.
    Halted(usize),
    /// The user touched the keyboard or pointer after this many keys.
    Stopped(usize),
    /// `BORROW_DEADLINE` passed after this many keys.
    TimeLimit(usize),
    /// Another app took keyboard focus after this many keys.
    FocusLost(usize),
    /// Secure input came on after this many keys.
    SecureInput(usize),
}

impl Typed {
    /// How many of `total` keys went.
    fn sent(self, total: usize) -> usize {
        match self {
            Self::All => total,
            Self::Halted(sent)
            | Self::Stopped(sent)
            | Self::TimeLimit(sent)
            | Self::FocusLost(sent)
            | Self::SecureInput(sent) => sent,
        }
    }

    fn stopped(why: BorrowStop, sent: usize) -> Self {
        match why {
            BorrowStop::Halted => Self::Halted(sent),
            BorrowStop::UserTouched => Self::Stopped(sent),
            BorrowStop::TimeLimit => Self::TimeLimit(sent),
            BorrowStop::FocusLost => Self::FocusLost(sent),
            BorrowStop::SecureInput => Self::SecureInput(sent),
        }
    }
}

/// The Input Bar's Stop during a Keyboard Borrow: `type_keys` reads it
/// before each key.
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// No key goes after the one going now.
pub fn stop_typing() {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// A borrow begins, before the bar shows its Stop: a Stop from an earlier
/// one doesn't stop it.
pub fn clear_stop() {
    STOP.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Keyboard Borrows whose worker hasn't returned the keyboard yet, on any
/// display. Counted app-wide: a display can end while its worker types.
static BORROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One Keyboard Borrow, counted until dropped.
pub struct Borrow(());

impl Borrow {
    /// A borrow starts. Whether no other one was running.
    pub fn start() -> (Self, bool) {
        let before = BORROWS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (Self(()), before == 0)
    }
}

impl Drop for Borrow {
    fn drop(&mut self) {
        BORROWS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A Keyboard Borrow's worker still has the user's keyboard.
pub fn borrowing() -> bool {
    BORROWS.load(std::sync::atomic::Ordering::SeqCst) > 0
}

/// An input source, retained.
struct Source(*mut std::ffi::c_void);
unsafe impl Send for Source {}
// Only touched on the main thread, through `on_main`.
unsafe impl Sync for Source {}

/// Run `work` on the main thread and wait for it. HIToolbox aborts when an
/// input source call races the main thread's own, as GPUI's on a source
/// change. Never from a task the main thread waits on.
fn on_main<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    if unsafe { libc::pthread_main_np() } == 1 {
        return work();
    }
    let mut out = None;
    let slot = &mut out;
    dispatch2::DispatchQueue::main().exec_sync(move || *slot = Some(work()));
    out.expect("the main queue ran it")
}

/// Whether secure input is on, as a focused password field turns it on.
pub fn secure_input() -> bool {
    unsafe { IsSecureEventInputEnabled() }
}

/// Whether the user's current input source is a keyboard layout or an
/// input method, for keys typed in the Viewer. Main thread only, as the
/// Viewer's event monitor runs there.
pub fn current_kind() -> agent_screen_model::viewer_keys::Source {
    use agent_screen_model::viewer_keys::Source as Kind;
    let source = unsafe { TISCopyCurrentKeyboardInputSource() };
    if source.is_null() {
        return Kind::Layout;
    }
    let source = Source(source);
    let kind = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyInputSourceType) };
    if kind.is_null() {
        return Kind::Layout;
    }
    let kind = unsafe { &*(kind as *const CFString) };
    let layout = unsafe { &*(kTISTypeKeyboardLayout as *const CFString) };
    if kind == layout {
        Kind::Layout
    } else {
        Kind::InputMethod
    }
}

/// The bundle id of the current input source when it is an input method,
/// whose process draws its candidate window. Any thread.
pub fn input_method_bundle() -> Option<String> {
    on_main(|| {
        if current_kind() != agent_screen_model::viewer_keys::Source::InputMethod {
            return None;
        }
        let source = unsafe { TISCopyCurrentKeyboardInputSource() };
        if source.is_null() {
            return None;
        }
        let source = Source(source);
        let id = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyBundleID) };
        (!id.is_null()).then(|| unsafe { &*(id as *const CFString) }.to_string())
    })
}

fn current_source() -> Source {
    on_main(|| Source(unsafe { TISCopyCurrentKeyboardInputSource() }))
}

fn select(source: &Source) {
    on_main(|| unsafe { TISSelectInputSource(source.0) });
}

fn id_of(source: &Source) -> String {
    on_main(|| source_id(source.0))
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

fn source_id(source: *mut std::ffi::c_void) -> String {
    let id = unsafe { TISGetInputSourceProperty(source, kTISPropertyInputSourceID) };
    if id.is_null() {
        return String::new();
    }
    unsafe { &*(id as *const CFString) }.to_string()
}

/// The input source with this id, if it is enabled.
fn find_source(id: &str) -> Option<Source> {
    let list = unsafe { TISCreateInputSourceList(std::ptr::null(), false) };
    if list.is_null() {
        return None;
    }
    let array = unsafe { &*list };
    let found = (0..unsafe { CFArrayGetCount(array) })
        .map(|i| unsafe { CFArrayGetValueAtIndex(array, i) } as *mut std::ffi::c_void)
        .find(|&s| source_id(s) == id)
        .map(|s| Source(unsafe { CFRetain(s) } as *mut _));
    unsafe { CFRelease(list as *const _) };
    found
}

/// Whether `count` keys may borrow the user's keyboard now: why not, else
/// Ok. Checked before the Red Glow shows, and again by `type_keys`.
/// `mode` is the one the borrow runs under: Ask for a Protected App.
pub fn may_borrow(count: usize, mode: agent_screen_model::autonomy::Mode) -> Result<(), String> {
    if !fits_one_borrow(count) {
        return Err(format!(
            "at most {} keys go through the input method in one call; split the text",
            agent_screen_model::ime::MAX_BORROW_KEYS
        ));
    }
    // A password field has the keyboard, and keys would land in it.
    if !crate::autonomy::unrestricted() && secure_input() {
        return Err(
            "a password field on the user's screen has the keyboard (secure input is on), so keys can't go through the input method now".into(),
        );
    }
    if super::real_input::armed() {
        return Err("an approved Input Queue drag may be using the user's pointer; try again when the approval ends".into());
    }
    // YOLO overrides ADR 0008's 2 s of quiet: the user's keys are held
    // meanwhile (ADR 0025).
    let idle = user_idle();
    let yolo = mode == agent_screen_model::autonomy::Mode::Yolo;
    if idle < QUIET.as_secs_f64() && !yolo {
        return Err(format!(
            "the user is using the keyboard or pointer (last input {idle:.1} s ago), and typing through the input method takes their keyboard; try again in a few seconds"
        ));
    }
    Ok(())
}

/// Type `keys` into `target` through the input method, `source` if named,
/// else the user's current one. Blocking. An error says why nothing was
/// typed.
pub fn type_keys(
    target: WindowTarget,
    keys: &[KeyChord],
    source: Option<&str>,
    wake: impl FnOnce(),
    mode: agent_screen_model::autonomy::Mode,
) -> Result<Typed, String> {
    let _session = super::real_input::SESSION_INPUT.try_lock().map_err(|_| {
        "an operation is using the session's keyboard or pointer; try again after it ends"
            .to_string()
    })?;
    may_borrow(keys.len(), mode)?;
    // From here any event of the user's the observer counts ends the
    // borrow, one that comes while the agent's app is still coming to the
    // front too. Nothing below reaches the observer: the wake goes to the
    // app's pid and the keys go in at the session level.
    let observer_live = super::real_input::watching();
    let started_seq = super::real_input::user_input_seq();
    // In Auto and YOLO an armed hold keeps the user's keys from the agent's
    // app; in Auto their first key stops the borrow, in YOLO it runs on
    // for `HELD_GRACE_MS` (ADR 0025). Not after a Stop, nor once the mode
    // the call was decided in has changed: the tap isn't armed then.
    if mode.acts() {
        if STOP.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Typed::Halted(0));
        }
        if crate::autonomy::mode() != mode {
            return Err(
                "the user changed the Autonomy Mode before the keys went, so nothing was typed; try again".into(),
            );
        }
    }
    let held = mode.acts() && super::armed_hold::start(mode);
    let yolo = held && mode == agent_screen_model::autonomy::Mode::Yolo;
    let release = |front: Option<i32>| {
        if held {
            let confirmed = front.is_none_or(|f| app::frontmost_pid() == Some(f));
            super::armed_hold::finish(None, confirmed);
        }
    };
    let wanted = match source {
        Some(id) => match on_main(|| find_source(id)) {
            Some(found) => Some(found),
            None => {
                release(None);
                return Err(format!("no enabled input source {id}"));
            }
        },
        None => None,
    };
    let front = app::frontmost_pid();
    let before = current_source();

    // The source first: switching in the agent's app would commit what its
    // input method still holds from the last call.
    if let Some(wanted) = &wanted {
        select(wanted);
    }
    // The agent's app comes to the front, its window key, the pointer
    // where it is.
    let application = ax::application(target.pid);
    HOLDING.store(target.pid, std::sync::atomic::Ordering::Relaxed);
    super::catch::note_ours(target.pid);
    ax::set_attribute(&application, "AXFrontmost", CFBoolean::new(true));
    ax::make_main(target);
    // Keys go to whichever app has keyboard focus. Unless it is the agent's,
    // send none: they would land in the user's app.
    let asked = Instant::now();
    while ax::focused_app_pid() != Some(target.pid) {
        if asked.elapsed() > Duration::from_secs(1) {
            let holder = ax::focused_app_pid();
            give_back(front, target.pid, wanted.is_some().then_some(&before));
            release(front);
            return Err(format!(
                "the app couldn't take keyboard focus: {} keeps it, so nothing was typed",
                holder
                    .and_then(app::name)
                    .unwrap_or_else(|| "another app".into())
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    // The window lost key status when the user's app came back after an
    // earlier call, and keys reach it again only after a click.
    wake();
    // A source just selected takes the app's keys only once the input
    // method has set up there: until then, a first letter goes in raw.
    if let Some(wanted) = &wanted {
        let id = id_of(wanted);
        let asked = Instant::now();
        while id_of(&current_source()) != id && asked.elapsed() < Duration::from_secs(1) {
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(250));
    }
    thread::sleep(Duration::from_millis(100));
    let typed = send_keys(
        &mut Mac {
            clock: Instant::now(),
            pid: target.pid,
            source: CGEventSource::new(CGEventSourceStateID::Private),
        },
        keys,
        Watch {
            yolo,
            held,
            observer_live,
            started_seq,
        },
    );
    thread::sleep(Duration::from_millis(100));

    give_back(front, target.pid, wanted.is_some().then_some(&before));
    release(front);
    log::info!(
        "typed {} of {} keys through the input method into pid {} ({typed:?}); front app back to {front:?}",
        typed.sent(keys.len()),
        keys.len(),
        target.pid
    );
    Ok(typed)
}

/// What a borrow's keys read and do: macOS in the app, a script in tests.
trait Desk {
    /// On a monotonic clock.
    fn now(&mut self) -> Duration;
    /// The user pressed the Input Bar's Stop.
    fn stop_pressed(&mut self) -> bool;
    /// YOLO's grace after the user's first held key is over.
    fn grace_over(&mut self) -> bool;
    /// The armed hold holds a key or press of the user's.
    fn holding(&mut self) -> bool;
    /// The input observer watches.
    fn watching(&mut self) -> bool;
    /// The observer's count of the user's events.
    fn user_input_seq(&mut self) -> u64;
    /// `user_idle`.
    fn user_idle(&mut self) -> f64;
    /// The agent's app has keyboard focus.
    fn focused(&mut self) -> bool;
    /// Secure input is on, and the Autonomy Mode doesn't type past it.
    fn secure_input(&mut self) -> bool;
    /// Send one key event to the front app.
    fn post(&mut self, chord: &KeyChord, down: bool);
    fn sleep(&mut self, time: Duration);
}

/// How a borrow watches for the user, fixed when it was allowed.
#[derive(Clone, Copy)]
struct Watch {
    /// YOLO with the hold armed: the user's keys are held and the grace
    /// ends the borrow.
    yolo: bool,
    /// Auto or YOLO armed the hold.
    held: bool,
    /// The input observer watched when the borrow was allowed.
    observer_live: bool,
    /// Its count of the user's events then.
    started_seq: u64,
}

/// Send `keys` one by one, each paced to `BORROW_PER_KEY`, and stop before
/// the next the moment `BorrowCheck` says why.
fn send_keys(desk: &mut impl Desk, keys: &[KeyChord], watch: Watch) -> Typed {
    let started = desk.now();
    for (sent, chord) in keys.iter().enumerate() {
        let key_start = desk.now();
        // The focus read is the slow one. The touch is read after it, so
        // one that came meanwhile stops this key too.
        let focused = desk.focused();
        let secure_input = desk.secure_input();
        // The user came back: their keys must not reach the agent's app.
        // In YOLO a touch doesn't stop it; the grace after their first
        // held key does. Agent Screen's own keys never read as a touch:
        // the observer counts the user's events alone.
        let touched = user_touched(TouchSigns {
            grace_over: watch.yolo.then(|| desk.grace_over()),
            holding: watch.held && desk.holding(),
            observed: (watch.observer_live && desk.watching())
                .then(|| (watch.started_seq, desk.user_input_seq())),
            // Without the observer, the idle timer since the first key:
            // the wake's own events reset it before then.
            idle_secs: desk.user_idle(),
            elapsed_secs: desk.now().saturating_sub(started).as_secs_f64(),
        });
        let check = BorrowCheck {
            stop_pressed: desk.stop_pressed(),
            touched,
            focused,
            secure_input,
            elapsed: desk.now().saturating_sub(started),
        };
        if let Some(why) = check.stop() {
            return Typed::stopped(why, sent);
        }
        desk.post(chord, true);
        desk.sleep(KEY_HELD);
        desk.post(chord, false);
        let into_key = desk.now().saturating_sub(key_start);
        desk.sleep(key_up_wait(into_key));
    }
    Typed::All
}

/// The user's Mac during a borrow.
struct Mac {
    clock: Instant,
    /// The agent's app.
    pid: i32,
    source: Option<CFRetained<CGEventSource>>,
}

impl Desk for Mac {
    fn now(&mut self) -> Duration {
        self.clock.elapsed()
    }

    fn stop_pressed(&mut self) -> bool {
        STOP.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn grace_over(&mut self) -> bool {
        super::armed_hold::grace_over()
    }

    fn holding(&mut self) -> bool {
        super::armed_hold::holding()
    }

    fn watching(&mut self) -> bool {
        super::real_input::watching()
    }

    fn user_input_seq(&mut self) -> u64 {
        super::real_input::user_input_seq()
    }

    fn user_idle(&mut self) -> f64 {
        user_idle()
    }

    fn focused(&mut self) -> bool {
        ax::focused_app_pid() == Some(self.pid)
    }

    fn secure_input(&mut self) -> bool {
        !crate::autonomy::unrestricted() && secure_input()
    }

    fn post(&mut self, chord: &KeyChord, down: bool) {
        let Some(event): Option<CFRetained<CGEvent>> =
            CGEvent::new_keyboard_event(self.source.as_deref(), chord.code, down)
        else {
            return;
        };
        CGEvent::set_flags(Some(&event), super::input::flags(chord.modifiers));
        // Agent Screen's own: an armed hold lets it pass.
        CGEvent::set_integer_value_field(
            Some(&event),
            objc2_core_graphics::CGEventField::EventSourceUserData,
            super::real_input::TAG,
        );
        note_posted();
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
    }

    fn sleep(&mut self, time: Duration) {
        thread::sleep(time);
    }
}

/// The user's front app, then their input source if the call changed it.
/// In that order: switching sources in the agent's app would commit what
/// its input method holds. Some apps, such as Electron ones, ignore
/// AXFrontmost; NSRunningApplication brings those.
fn give_back(front: Option<i32>, agent: i32, source: Option<&Source>) {
    if let Some(front) = front.filter(|&p| p != agent) {
        return_front(front);
    }
    HOLDING.store(0, std::sync::atomic::Ordering::Relaxed);
    if let Some(source) = source {
        select(source);
    }
}

/// Bring the user's app `front` back to the front, waiting up to 1 s.
pub fn return_front(front: i32) {
    return_front_unless(front, || false);
}

/// As `return_front`, but stop waiting once `stop` says so, as when the
/// user acts: then what they did stands. Some apps, Electron ones and
/// Dia, take AXFrontmost and stay behind; NSRunningApplication brings
/// those.
pub fn return_front_unless(front: i32, stop: impl Fn() -> bool) {
    super::catch::note_ours(front);
    ax::set_attribute(&ax::application(front), "AXFrontmost", CFBoolean::new(true));
    let asked = Instant::now();
    let mut fallback = false;
    while app::frontmost_pid() != Some(front) && asked.elapsed() < Duration::from_secs(1) {
        if stop() {
            return;
        }
        if !fallback && asked.elapsed() > Duration::from_millis(200) {
            fallback = true;
            log::debug!("front: pid {front} ignored AXFrontmost; activating it");
            if !app::activate(front) {
                // It quit, or macOS refused: waiting won't change that.
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    if app::frontmost_pid() != Some(front) && !stop() {
        log::warn!("front: pid {front} didn't come back to the front");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::ime::{
        BORROW_DEADLINE, BORROW_LONGEST, BORROW_PER_KEY, KEY_UP_SETTLE, MAX_BORROW_KEYS,
    };

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// How long the user had been idle when the script's clock started.
    const QUIET_BEFORE: f64 = 5.0;

    /// A scripted Mac. Its clock moves only when the borrow sleeps or reads
    /// the focus; the user's keys and other agents' posts come at set times
    /// on it. The idle timer and `POSTED` work as the real ones do.
    #[derive(Default)]
    struct Script {
        clock: Duration,
        /// What one focus read costs.
        focus_read: Duration,
        /// The idle timer's last reset.
        reset_at: Option<Duration>,
        /// `POSTED`: Agent Screen's last post, and the user's idle time
        /// just before.
        posted: Option<(Duration, f64)>,
        /// The input observer watches, until `observer_dies_at`.
        watching: bool,
        observer_dies_at: Option<Duration>,
        /// `real_input::user_input_seq` and when the last event was noted.
        seq: u64,
        seen_at: Option<Duration>,
        /// When the user presses or releases a key.
        user_keys: Vec<Duration>,
        /// Auto or YOLO armed the hold: it swallows the user's keys.
        hold: bool,
        held_since: Option<Duration>,
        /// Other agents post to their apps this often, noting each post.
        others_post_every: Option<Duration>,
        others_next: Duration,
        stop_at: Option<Duration>,
        focus_lost_at: Option<Duration>,
        secure_at: Option<Duration>,
        /// The borrow's own posts: when, and down or up.
        posts: Vec<(Duration, bool)>,
    }

    impl Script {
        fn observer_runs(&self) -> bool {
            self.watching && self.observer_dies_at.is_none_or(|at| self.clock < at)
        }

        /// `ime::user_idle` over the script's timer, observer and posts.
        fn idle(&self) -> f64 {
            let now = self.clock.as_secs_f64();
            let since = |at: Option<Duration>| match at {
                Some(at) => now - at.as_secs_f64(),
                None => QUIET_BEFORE + now,
            };
            resolve_user_idle(
                since(self.reset_at),
                self.observer_runs().then(|| since(self.seen_at)),
                self.posted
                    .map(|(at, before)| (now - at.as_secs_f64(), before)),
            )
        }

        /// `ime::note_posted`, then the post's reset of the idle timer.
        fn note_and_post(&mut self) {
            self.posted = Some((self.clock, self.idle()));
            self.reset_at = Some(self.clock);
        }

        /// One event of the user's, now.
        fn user_key(&mut self) {
            self.reset_at = Some(self.clock);
            if self.hold {
                // Swallowed: the observer never sees it, the hold notes it.
                self.held_since.get_or_insert(self.clock);
            } else if !self.observer_runs() {
                return;
            }
            self.seq += 1;
            self.seen_at = Some(self.clock);
        }

        /// Move the clock, with what happens meanwhile in its order.
        fn advance(&mut self, by: Duration) {
            let to = self.clock + by;
            loop {
                let user = self.user_keys.first().copied().filter(|at| *at <= to);
                let other = self
                    .others_post_every
                    .map(|_| self.others_next)
                    .filter(|at| *at <= to);
                if let Some(at) = user.filter(|at| other.is_none_or(|o| *at <= o)) {
                    self.clock = at;
                    self.user_keys.remove(0);
                    self.user_key();
                } else if let Some(at) = other {
                    self.clock = at;
                    self.note_and_post();
                    self.others_next = at + self.others_post_every.unwrap_or_default();
                } else {
                    break;
                }
            }
            self.clock = to;
        }

        /// The borrow's `Watch`, read as `type_keys` reads it.
        fn watch(&self, mode: agent_screen_model::autonomy::Mode) -> Watch {
            let held = mode.acts() && self.hold;
            Watch {
                yolo: held && mode == agent_screen_model::autonomy::Mode::Yolo,
                held,
                observer_live: self.observer_runs(),
                started_seq: self.seq,
            }
        }

        fn downs(&self) -> Vec<Duration> {
            let downs = self.posts.iter().filter(|(_, down)| *down);
            downs.map(|(at, _)| *at).collect()
        }
    }

    impl Desk for Script {
        fn now(&mut self) -> Duration {
            self.clock
        }

        fn stop_pressed(&mut self) -> bool {
            self.stop_at.is_some_and(|at| self.clock >= at)
        }

        fn grace_over(&mut self) -> bool {
            let grace = ms(agent_screen_model::user_activity::HELD_GRACE_MS);
            self.held_since
                .is_some_and(|since| self.clock >= since + grace)
        }

        fn holding(&mut self) -> bool {
            self.held_since.is_some()
        }

        fn watching(&mut self) -> bool {
            self.observer_runs()
        }

        fn user_input_seq(&mut self) -> u64 {
            self.seq
        }

        fn user_idle(&mut self) -> f64 {
            self.idle()
        }

        fn focused(&mut self) -> bool {
            self.advance(self.focus_read);
            self.focus_lost_at.is_none_or(|at| self.clock < at)
        }

        fn secure_input(&mut self) -> bool {
            self.secure_at.is_some_and(|at| self.clock >= at)
        }

        fn post(&mut self, _chord: &KeyChord, down: bool) {
            self.note_and_post();
            self.posts.push((self.clock, down));
        }

        fn sleep(&mut self, time: Duration) {
            self.advance(time);
        }
    }

    fn keys(count: usize) -> Vec<KeyChord> {
        let key = KeyChord {
            code: 0,
            modifiers: Default::default(),
        };
        vec![key; count]
    }

    use agent_screen_model::autonomy::Mode;

    fn run(script: &mut Script, count: usize, mode: Mode) -> Typed {
        let watch = script.watch(mode);
        send_keys(script, &keys(count), watch)
    }

    /// The observer watches, and other agents note a post every 10 ms.
    fn watched() -> Script {
        Script {
            watching: true,
            others_post_every: Some(ms(10)),
            ..Script::default()
        }
    }

    #[test]
    fn a_users_key_stops_an_ask_borrow_before_the_next_key() {
        // 2 ms after the sixth key went down, with a post noted every
        // 10 ms: where the idle timer alone read every reset as a post's.
        let mut script = watched();
        script.user_keys = vec![ms(202)];
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
        // The sixth key came up, and nothing went after it.
        assert_eq!(script.posts.len(), 12);
        assert_eq!(script.posts.last(), Some(&(ms(210), false)));
        assert_eq!(script.clock, ms(240));
    }

    #[test]
    fn a_users_pointer_move_stops_it_whenever_it_comes() {
        // Right after a post, at the instant of one, and during the wait.
        for at in [201, 210, 225, 239] {
            let mut script = watched();
            script.user_keys = vec![ms(at)];
            assert_eq!(
                run(&mut script, 250, Mode::Ask),
                Typed::Stopped(6),
                "at {at} ms"
            );
        }
    }

    #[test]
    fn a_touch_during_the_focus_read_stops_that_key() {
        let mut script = watched();
        script.focus_read = ms(3);
        // The seventh key's read runs from 240 to 243 ms.
        script.user_keys = vec![ms(241)];
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
        assert_eq!(script.posts.len(), 12);
    }

    #[test]
    fn a_touch_while_the_app_comes_forward_sends_no_key() {
        let mut script = watched();
        let watch = script.watch(Mode::Ask);
        // The borrow was allowed; the app takes 300 ms to come forward
        // and the user types meanwhile.
        script.user_keys = vec![ms(120)];
        script.advance(ms(300));
        assert_eq!(send_keys(&mut script, &keys(10), watch), Typed::Stopped(0));
        assert!(script.posts.is_empty());
    }

    #[test]
    fn without_the_observer_a_users_key_stops_it_through_the_idle_timer() {
        for others_post_every in [None, Some(ms(10))] {
            let mut script = Script {
                others_post_every,
                ..Script::default()
            };
            // 7 ms after the sixth key went down, 3 ms before it comes up.
            script.user_keys = vec![ms(207)];
            assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(6));
            assert_eq!(script.posts.len(), 12);
        }
    }

    #[test]
    fn without_the_observer_a_key_inside_the_slack_is_read_at_its_release() {
        // Down 2 ms after a post, which the timer can't tell from the
        // post's own reset; up 95 ms later.
        let mut script = Script {
            user_keys: vec![ms(202), ms(297)],
            ..Script::default()
        };
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(8));
    }

    #[test]
    fn its_own_keys_and_other_agents_posts_never_stop_a_borrow() {
        for watching in [false, true] {
            for others_post_every in [None, Some(ms(10)), Some(ms(7))] {
                let mut script = Script {
                    watching,
                    others_post_every,
                    focus_read: ms(3),
                    ..Script::default()
                };
                assert_eq!(
                    run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
                    Typed::All,
                    "observer {watching}, others every {others_post_every:?}"
                );
                assert_eq!(script.posts.len(), 2 * MAX_BORROW_KEYS);
                // The user's idle time ran on through 500 posts.
                assert!((script.idle() - (QUIET_BEFORE + 10.0)).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn a_full_borrow_with_slow_focus_reads_takes_10_s() {
        let mut script = watched();
        script.focus_read = ms(3);
        assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
        // Paced to 40 ms a key, the read included: inside the deadline,
        // where 43 ms a key ran past 10 s some 17 keys short.
        assert_eq!(script.clock, BORROW_LONGEST);
        assert!(script.clock < BORROW_DEADLINE);
    }

    #[test]
    fn a_key_goes_down_every_40_ms_and_stays_down_10() {
        let mut script = watched();
        script.focus_read = ms(3);
        assert_eq!(run(&mut script, 4, Mode::Ask), Typed::All);
        assert_eq!(
            script.posts,
            vec![
                (ms(3), true),
                (ms(13), false),
                (ms(43), true),
                (ms(53), false),
                (ms(83), true),
                (ms(93), false),
                (ms(123), true),
                (ms(133), false),
            ]
        );
        assert_eq!(script.clock, BORROW_PER_KEY * 4);
    }

    #[test]
    fn a_key_that_ran_late_still_leaves_the_input_method_its_settle() {
        let mut script = watched();
        script.focus_read = ms(35);
        assert_eq!(run(&mut script, 3, Mode::Ask), Typed::All);
        // Down at 35, up at 45, and 10 ms more before the next key's read.
        assert_eq!(script.downs(), vec![ms(35), ms(90), ms(145)]);
        assert_eq!(script.clock, (ms(45) + KEY_UP_SETTLE) * 3);
    }

    #[test]
    fn a_borrow_that_runs_past_the_deadline_reports_the_time_limit() {
        // A focus read of 60 ms makes each key take 80.
        let mut script = watched();
        script.focus_read = ms(60);
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::TimeLimit(150)
        );
        assert_eq!(script.posts.len(), 300);
        assert!(script.clock > BORROW_DEADLINE);
    }

    #[test]
    fn another_app_taking_focus_reports_focus_lost() {
        let mut script = watched();
        script.focus_lost_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::FocusLost(26));
        assert_eq!(script.posts.len(), 52);
    }

    #[test]
    fn a_password_field_reports_secure_input() {
        let mut script = watched();
        script.secure_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::SecureInput(26));
        assert_eq!(script.posts.len(), 52);
    }

    #[test]
    fn stop_reports_halted() {
        let mut script = watched();
        script.stop_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
        // Before the first key, too.
        let mut script = watched();
        script.stop_at = Some(Duration::ZERO);
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(0));
        assert!(script.posts.is_empty());
    }

    #[test]
    fn the_users_own_act_is_the_reason_when_several_hold() {
        let mut script = watched();
        script.user_keys = vec![ms(1_005)];
        script.focus_lost_at = Some(ms(1_010));
        script.secure_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Stopped(26));
        let mut script = watched();
        script.user_keys = vec![ms(1_005)];
        script.stop_at = Some(ms(1_010));
        assert_eq!(run(&mut script, 250, Mode::Ask), Typed::Halted(26));
    }

    #[test]
    fn in_auto_a_key_the_hold_swallowed_stops_it() {
        for watching in [true, false] {
            let mut script = Script {
                watching,
                hold: true,
                others_post_every: Some(ms(10)),
                ..Script::default()
            };
            script.user_keys = vec![ms(202)];
            assert_eq!(run(&mut script, 250, Mode::Auto), Typed::Stopped(6));
        }
    }

    #[test]
    fn in_yolo_it_runs_on_until_the_grace_is_over() {
        let mut script = watched();
        script.hold = true;
        script.user_keys = vec![ms(202), ms(260), ms(300)];
        // Held from 202 ms; the grace ends at 1702, before the key at 1720.
        assert_eq!(run(&mut script, 250, Mode::Yolo), Typed::Stopped(43));
        // Within the grace a borrow finishes.
        let mut script = watched();
        script.hold = true;
        script.user_keys = vec![ms(202)];
        assert_eq!(run(&mut script, 30, Mode::Yolo), Typed::All);
    }

    #[test]
    fn an_observer_that_dies_mid_borrow_hands_over_to_the_idle_timer() {
        let mut script = watched();
        script.observer_dies_at = Some(ms(500));
        assert_eq!(run(&mut script, MAX_BORROW_KEYS, Mode::Ask), Typed::All);
        let mut script = watched();
        script.observer_dies_at = Some(ms(500));
        script.user_keys = vec![ms(1_007)];
        assert_eq!(
            run(&mut script, MAX_BORROW_KEYS, Mode::Ask),
            Typed::Stopped(26)
        );
    }

    #[test]
    fn each_stop_keeps_its_count_of_keys_sent() {
        assert_eq!(Typed::All.sent(9), 9);
        for (why, typed) in [
            (BorrowStop::Halted, Typed::Halted(4)),
            (BorrowStop::UserTouched, Typed::Stopped(4)),
            (BorrowStop::TimeLimit, Typed::TimeLimit(4)),
            (BorrowStop::FocusLost, Typed::FocusLost(4)),
            (BorrowStop::SecureInput, Typed::SecureInput(4)),
        ] {
            assert_eq!(Typed::stopped(why, 4), typed);
            assert_eq!(typed.sent(9), 4);
        }
    }

    #[test]
    fn may_borrow_refuses_more_than_250_keys() {
        let refused = may_borrow(MAX_BORROW_KEYS + 1, Mode::Ask).unwrap_err();
        assert_eq!(
            refused,
            "at most 250 keys go through the input method in one call; split the text"
        );
    }
}
