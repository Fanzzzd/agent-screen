//! Keys through the user's input method, the one exception to typing in the
//! background (ADR 0008). An input method composes only for the frontmost
//! app, so for one call the agent's app becomes frontmost, the keys go in
//! as the keyboard's would, and the user's app comes back to the front.
//!
//! While it lasts the user's keyboard belongs to the agent: keys the user
//! types reach the agent's app. So it runs only after the user has left
//! the keyboard and pointer alone for a moment, stops the moment they touch
//! either, and lasts at most `LONGEST`.

use super::{app, ax};
use crate::keychord::KeyChord;
use crate::model::WindowTarget;
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString};
use objc2_core_graphics::{CGEvent, CGEventSource, CGEventSourceStateID, CGEventTapLocation};
use std::thread;
use std::time::{Duration, Instant};

/// The user must have left the keyboard and pointer alone this long.
pub const QUIET: Duration = Duration::from_secs(2);
/// The longest an agent holds the keyboard in one call.
pub const LONGEST: Duration = Duration::from_secs(10);
/// Per key: down, up, and time for the input method to update.
const PER_KEY: Duration = Duration::from_millis(40);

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
/// user's idle time runs from before it.
pub fn user_idle() -> f64 {
    let raw =
        unsafe { CGEventSourceSecondsSinceLastEventType(CGEventSourceStateID::HIDSystemState, !0) };
    match *POSTED.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((at, before)) if raw + 0.05 >= at.elapsed().as_secs_f64() => {
            before + at.elapsed().as_secs_f64()
        }
        _ => raw,
    }
}

/// How a borrow ended.
pub enum Typed {
    All,
    /// The user touched the keyboard or pointer after this many keys.
    Stopped(usize),
    /// The user pressed Stop on the Input Bar after this many keys.
    Halted(usize),
    /// The display entered Takeover or ended after this many keys.
    Cancelled(usize),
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

enum SourceSwitch {
    Cancelled,
    Unchanged,
    Switched { before: Source, wanted_id: String },
}

/// Snapshot the current input source, check `allowed()`, and switch to `wanted`
/// in ONE main-queue turn so the user selecting `wanted` between snapshot and
/// switch is treated as a no-op (`Unchanged`) and a non-zero
/// `TISSelectInputSource` status is never recorded as a switch.
fn switch_source_if(wanted: &Source, allowed: &(impl Fn() -> bool + Sync)) -> SourceSwitch {
    on_main(|| {
        if !allowed() {
            return SourceSwitch::Cancelled;
        }
        let now = unsafe { TISCopyCurrentKeyboardInputSource() };
        if now.is_null() {
            return SourceSwitch::Unchanged;
        }
        let before = Source(now);
        let wanted_id = source_id(wanted.0);
        if source_id(before.0) == wanted_id {
            return SourceSwitch::Unchanged;
        }
        if unsafe { TISSelectInputSource(wanted.0) } != 0 {
            return SourceSwitch::Unchanged;
        }
        SourceSwitch::Switched { before, wanted_id }
    })
}

/// Restore `before` on the main queue ONLY if our temporary `wanted_id` is
/// still the active input source, so Takeover never leaves the agent's
/// temporary IME active in the user's app AND never overwrites a source the
/// user chose themselves.
fn restore_source_if_still(before: &Source, wanted_id: &str) {
    on_main(|| {
        let now = unsafe { TISCopyCurrentKeyboardInputSource() };
        if now.is_null() {
            return;
        }
        let now = Source(now);
        if source_id(now.0) == wanted_id {
            unsafe { TISSelectInputSource(before.0) };
        }
    });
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
    if PER_KEY * count as u32 > LONGEST {
        return Err(format!(
            "at most {} keys go through the input method in one call; split the text",
            LONGEST.as_millis() / PER_KEY.as_millis()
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
    cancelled: impl Fn() -> bool + Sync,
) -> Result<Typed, String> {
    if cancelled() {
        return Ok(Typed::Cancelled(0));
    }
    let _session = super::real_input::SESSION_INPUT.try_lock().map_err(|_| {
        "an operation is using the session's keyboard or pointer; try again after it ends"
            .to_string()
    })?;
    if cancelled() {
        return Ok(Typed::Cancelled(0));
    }
    may_borrow(keys.len(), mode)?;
    // In Auto and YOLO an armed hold keeps the user's keys from the agent's
    // app; in Auto their first key stops the borrow, in YOLO it runs on
    // for `HELD_GRACE_MS` (ADR 0025). Not after a Stop, nor once the mode
    // the call was decided in has changed: the tap isn't armed then.
    if mode.acts() {
        if cancelled() {
            return Ok(Typed::Cancelled(0));
        }
        if STOP.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(Typed::Halted(0));
        }
        if crate::autonomy::mode() != mode {
            return Err(
                "the user changed the Autonomy Mode before the keys went, so nothing was typed; try again".into(),
            );
        }
    }
    if cancelled() {
        return Ok(Typed::Cancelled(0));
    }
    let held = mode.acts() && super::armed_hold::start(mode);
    let yolo = held && mode == agent_screen_model::autonomy::Mode::Yolo;
    let release = |front: Option<i32>, allow_confirm: bool| {
        if held {
            let confirmed = allow_confirm && front.is_none_or(|f| app::frontmost_pid() == Some(f));
            super::armed_hold::finish(None, confirmed);
        }
    };
    let wanted = match source {
        Some(id) => match on_main(|| find_source(id)) {
            Some(found) => Some(found),
            None => {
                release(None, true);
                return Err(format!("no enabled input source {id}"));
            }
        },
        None => None,
    };
    if cancelled() {
        release(None, false);
        return Ok(Typed::Cancelled(0));
    }
    let front = app::frontmost_pid();

    // The source first: switching in the agent's app would commit what its
    // input method still holds from the last call.
    let switched_to = if let Some(wanted) = &wanted {
        match switch_source_if(wanted, &|| !cancelled()) {
            SourceSwitch::Cancelled => {
                release(None, false);
                return Ok(Typed::Cancelled(0));
            }
            SourceSwitch::Unchanged => None,
            SourceSwitch::Switched { before, wanted_id } => Some((before, wanted_id)),
        }
    } else {
        None
    };
    let restore_source = || {
        if let Some((before, wanted_id)) = switched_to.as_ref() {
            restore_source_if_still(before, wanted_id);
        }
    };
    // The agent's app comes to the front, its window key, the pointer
    // where it is.
    let application = ax::application(target.pid);
    if cancelled() {
        restore_source();
        release(None, false);
        return Ok(Typed::Cancelled(0));
    }
    HOLDING.store(target.pid, std::sync::atomic::Ordering::Relaxed);
    super::catch::note_ours(target.pid);
    if ax::set_attribute_if(&application, "AXFrontmost", CFBoolean::new(true), || {
        !cancelled()
    })
    .is_none()
        && cancelled()
    {
        HOLDING.store(0, std::sync::atomic::Ordering::Relaxed);
        restore_source();
        release(None, false);
        return Ok(Typed::Cancelled(0));
    }
    let allow_cleanup = || !cancelled();
    if !ax::make_main_if(target, || !cancelled()) && cancelled() {
        give_back_if(
            front,
            target.pid,
            switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
            &allow_cleanup,
        );
        release(front, false);
        return Ok(Typed::Cancelled(0));
    }
    // Keys go to whichever app has keyboard focus. Unless it is the agent's,
    // send none: they would land in the user's app.
    let asked = Instant::now();
    while ax::focused_app_pid() != Some(target.pid) {
        if cancelled() {
            give_back_if(
                front,
                target.pid,
                switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
                &allow_cleanup,
            );
            release(front, false);
            return Ok(Typed::Cancelled(0));
        }
        if asked.elapsed() > Duration::from_secs(1) {
            let holder = ax::focused_app_pid();
            give_back_if(
                front,
                target.pid,
                switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
                &allow_cleanup,
            );
            release(front, !cancelled());
            return Err(format!(
                "the app couldn't take keyboard focus: {} keeps it, so nothing was typed",
                holder
                    .and_then(app::name)
                    .unwrap_or_else(|| "another app".into())
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
    if cancelled() {
        give_back_if(
            front,
            target.pid,
            switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
            &allow_cleanup,
        );
        release(front, false);
        return Ok(Typed::Cancelled(0));
    }
    // The window lost key status when the user's app came back after an
    // earlier call, and keys reach it again only after a click.
    wake();
    // A source just selected takes the app's keys only once the input
    // method has set up there: until then, a first letter goes in raw.
    if let Some((before, id)) = switched_to.as_ref() {
        let asked = Instant::now();
        while id_of(&current_source()) != *id && asked.elapsed() < Duration::from_secs(1) {
            if cancelled() {
                give_back_if(
                    front,
                    target.pid,
                    Some((before, id.as_str())),
                    &allow_cleanup,
                );
                release(front, false);
                return Ok(Typed::Cancelled(0));
            }
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(250));
    }
    if cancelled() {
        give_back_if(
            front,
            target.pid,
            switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
            &allow_cleanup,
        );
        release(front, false);
        return Ok(Typed::Cancelled(0));
    }
    thread::sleep(Duration::from_millis(100));
    let started = Instant::now();
    let source_state = CGEventSource::new(CGEventSourceStateID::Private);
    let mut sent = 0;
    let mut stopped = false;
    let mut halted = false;
    let mut cancelled_out = false;
    for chord in keys {
        if cancelled() {
            cancelled_out = true;
            break;
        }
        if STOP.load(std::sync::atomic::Ordering::SeqCst) {
            halted = true;
            break;
        }
        // The user came back: their keys must not reach the agent's app.
        // In YOLO a touch doesn't stop it; the grace after their first
        // held key does.
        let touched = if yolo {
            super::armed_hold::grace_over()
        } else {
            user_idle() < started.elapsed().as_secs_f64() || (held && super::armed_hold::holding())
        };
        if touched
            || started.elapsed() > LONGEST
            || ax::focused_app_pid() != Some(target.pid)
            || (!crate::autonomy::unrestricted() && secure_input())
        {
            stopped = true;
            break;
        }
        if cancelled() {
            cancelled_out = true;
            break;
        }
        for down in [true, false] {
            let Some(event): Option<CFRetained<CGEvent>> =
                CGEvent::new_keyboard_event(source_state.as_deref(), chord.code, down)
            else {
                continue;
            };
            CGEvent::set_flags(Some(&event), super::input::flags(chord.modifiers));
            // Agent Screen's own: an armed hold lets it pass.
            CGEvent::set_integer_value_field(
                Some(&event),
                objc2_core_graphics::CGEventField::EventSourceUserData,
                super::real_input::TAG,
            );
            note_posted();
            if down && cancelled() {
                cancelled_out = true;
                break;
            }
            CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
            thread::sleep(Duration::from_millis(10));
        }
        if cancelled_out {
            break;
        }
        sent += 1;
        thread::sleep(PER_KEY - Duration::from_millis(20));
    }
    if !cancelled_out && !cancelled() {
        thread::sleep(Duration::from_millis(100));
    }

    give_back_if(
        front,
        target.pid,
        switched_to.as_ref().map(|(b, id)| (b, id.as_str())),
        &allow_cleanup,
    );
    release(front, !cancelled_out && !cancelled());
    log::info!(
        "typed {sent} of {} keys through the input method into pid {}; front app back to {front:?}",
        keys.len(),
        target.pid
    );
    let cancelled_any = cancelled_out || cancelled();
    Ok(if cancelled_any {
        Typed::Cancelled(sent)
    } else if halted {
        Typed::Halted(sent)
    } else if stopped {
        Typed::Stopped(sent)
    } else {
        Typed::All
    })
}

/// Restore the user's front app ONLY while `allow()` remains true, and restore
/// their saved input source whenever our temporary source is still active (so
/// Takeover never leaves our temporary IME selected AND never overwrites a
/// source the user switched to themselves).
fn give_back_if(
    front: Option<i32>,
    agent: i32,
    source: Option<(&Source, &str)>,
    allow: &(impl Fn() -> bool + Sync),
) {
    if allow()
        && let Some(front) = front.filter(|&p| p != agent)
    {
        return_front_unless(front, || !allow());
    }
    HOLDING.store(0, std::sync::atomic::Ordering::Relaxed);
    if let Some((before, wanted_id)) = source {
        restore_source_if_still(before, wanted_id);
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
    if stop() {
        return;
    }
    super::catch::note_ours(front);
    if ax::set_attribute_if(
        &ax::application(front),
        "AXFrontmost",
        CFBoolean::new(true),
        || !stop(),
    )
    .is_none()
        && stop()
    {
        return;
    }
    let asked = Instant::now();
    let mut fallback = false;
    while app::frontmost_pid() != Some(front) && asked.elapsed() < Duration::from_secs(1) {
        if stop() {
            return;
        }
        if !fallback && asked.elapsed() > Duration::from_millis(200) {
            fallback = true;
            log::debug!("front: pid {front} ignored AXFrontmost; activating it");
            if stop() || !app::activate(front) {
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
