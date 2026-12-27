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

mod borrow;
pub(crate) mod bounded;
mod desk;
pub(crate) mod handback;
mod idle;
pub(crate) mod source;
pub(crate) use borrow::{Cancel, may_borrow, type_keys};
pub(crate) use handback::return_front_unless;
pub(in crate::mac) use idle::{commit_posted, hid_count, prepare_post_idle};
pub(crate) use idle::{note_posted, tidy_user_idle, user_idle};
pub(crate) use source::{current_kind, input_method_bundle, secure_input};

#[cfg(test)]
mod tests;

use agent_screen_model::ime::BorrowStop;
use objc2_core_foundation::CFArray;
use objc2_core_graphics::CGEventSourceStateID;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::time::Duration;

/// The user must have left the keyboard and pointer alone this long.
pub(crate) const QUIET: Duration = Duration::from_secs(2);

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: CGEventSourceStateID, kind: u32) -> f64;
    fn CGEventSourceCounterForEventType(state: CGEventSourceStateID, kind: u32) -> u32;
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
fn set_holding(pid: i32) {
    use crate::mac::activation_hold::{Slot, set_slot};
    if pid != 0 {
        set_slot(Slot::Ime, true);
    }
    HOLDING.store(pid, Ordering::SeqCst);
    if pid == 0 {
        set_slot(Slot::Ime, false);
    }
}

static HOLDING: AtomicI32 = AtomicI32::new(0);

/// Whether a call here holds the front for `pid` now.
pub(crate) fn holding(pid: i32) -> bool {
    HOLDING.load(Ordering::Relaxed) == pid
}

/// How a borrow ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    All,
    /// The user pressed Stop on the Input Bar, menu, or Stop chord.
    Halted(usize),
    /// The screen locked, the Mac slept, or the session was switched out.
    Revoked(usize),
    /// The user changed the Autonomy Mode after this many keys.
    ModeChanged(usize),
    /// The user touched the keyboard, pointer, trackpad or tablet.
    Stopped(usize),
    /// The input observer stopped watching or restarted after this many keys.
    ObserverLost(usize),
    /// The armed hold stopped protecting the user's input after this many keys.
    HoldLost(usize),
    /// `BORROW_DEADLINE` passed after this many keys.
    TimeLimit(usize),
    /// Another app or window took keyboard focus after this many keys.
    FocusLost(usize),
    /// Secure input came on after this many keys.
    SecureInput(usize),
    /// The display entered Takeover or ended after this many keys.
    Cancelled(usize),
}

/// The result of one Keyboard Borrow: whether all keys went (or why it
/// stopped) and whether the user's previous app and window were confirmed
/// back in front afterward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BorrowOutcome {
    pub typed: Typed,
    pub restored: bool,
}

impl Typed {
    /// How many of `total` keys went.
    pub(crate) fn sent(self, total: usize) -> usize {
        match self {
            Self::All => total,
            Self::Halted(sent)
            | Self::Revoked(sent)
            | Self::ModeChanged(sent)
            | Self::Stopped(sent)
            | Self::ObserverLost(sent)
            | Self::HoldLost(sent)
            | Self::TimeLimit(sent)
            | Self::FocusLost(sent)
            | Self::SecureInput(sent)
            | Self::Cancelled(sent) => sent,
        }
    }

    fn stopped(why: BorrowStop, sent: usize) -> Self {
        match why {
            BorrowStop::Halted => Self::Halted(sent),
            BorrowStop::Revoked => Self::Revoked(sent),
            BorrowStop::ModeChanged => Self::ModeChanged(sent),
            BorrowStop::UserTouched => Self::Stopped(sent),
            BorrowStop::ObserverLost => Self::ObserverLost(sent),
            BorrowStop::HoldLost => Self::HoldLost(sent),
            BorrowStop::TimeLimit => Self::TimeLimit(sent),
            BorrowStop::FocusLost => Self::FocusLost(sent),
            BorrowStop::SecureInput => Self::SecureInput(sent),
        }
    }
}

const STOP_NONE: u8 = 0;

/// The user pressed Stop on the Input Bar, menu, or Stop chord.
const STOP_USER: u8 = 1;

/// The screen locked, the Mac is going to sleep, or the session was
/// switched out.
const STOP_REVOKED: u8 = 2;

/// Stop signal during a Keyboard Borrow: `type_keys` reads it during setup
/// and before each key.
static STOP: AtomicU8 = AtomicU8::new(STOP_NONE);

/// The user pressed Stop: no key goes after the one going now. Serializes
/// under `armed_hold::STATE` so Stop can never land between a key-down
/// authorization read and `CGEvent::post`.
pub(crate) fn stop_typing() {
    super::armed_hold::with_state_lock(|| {
        STOP.store(STOP_USER, Ordering::SeqCst);
    });
}

/// Called by `armed_hold` while already holding `armed_hold::STATE` during an
/// emergency unlock so an active Keyboard Borrow sees `STOP_USER` atomically
/// with lock teardown.
pub(in crate::mac) fn mark_emergency_stop() {
    if borrowing() {
        STOP.store(STOP_USER, Ordering::SeqCst);
    }
}

/// The screen locked, the Mac is going to sleep, or the session was
/// switched out: stop the borrow without blaming it on a user Stop press.
/// Never overwrites a user Stop press. `clear_stop` resets it for the next
/// borrow.
pub(crate) fn stop_typing_revoked() {
    super::armed_hold::with_state_lock(|| {
        // A user's Stop already there stays: the exchange then fails on purpose.
        STOP.compare_exchange(STOP_NONE, STOP_REVOKED, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
    });
}

/// A borrow begins, before the bar shows its Stop: a Stop from an earlier
/// one doesn't stop it.
pub(crate) fn clear_stop() {
    super::armed_hold::with_state_lock(|| {
        STOP.store(STOP_NONE, Ordering::SeqCst);
    });
}

fn stop_signal() -> Option<BorrowStop> {
    match STOP.load(Ordering::SeqCst) {
        STOP_USER => Some(BorrowStop::Halted),
        STOP_REVOKED => Some(BorrowStop::Revoked),
        _ => None,
    }
}

/// Keyboard Borrows whose worker hasn't returned the keyboard yet, on any
/// display. Counted app-wide: a display can end while its worker types.
static BORROWS: AtomicUsize = AtomicUsize::new(0);

/// One Keyboard Borrow, counted until dropped.
pub(crate) struct Borrow(());

impl Borrow {
    /// A borrow starts. Whether no other one was running.
    pub(crate) fn start() -> (Self, bool) {
        let before = BORROWS.fetch_add(1, Ordering::SeqCst);
        (Self(()), before == 0)
    }
}

impl Drop for Borrow {
    fn drop(&mut self) {
        BORROWS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A Keyboard Borrow's worker still has the user's keyboard.
pub(crate) fn borrowing() -> bool {
    BORROWS.load(Ordering::SeqCst) > 0
}
