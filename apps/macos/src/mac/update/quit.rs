//! What a quit does about updates. Displays are dismissed for good while the
//! app quits, so nothing may call the quit off once that begins: `begin_quit`
//! first stops every update from moving on, then settles a cancellation
//! under way, and only then lets the quit go ahead. From there on Sparkle
//! starts no check, and what it still fetches is a version the channel takes.

use super::fetch::{self, FETCH};
use super::installer::{self, Clock, Presence, Process};
use super::{PEEK, channel, check_soon, disarming, follow, refresh, user_driver};
use crate::mac::native;
use agent_screen_model::update::{Follow, Next, Refresh};
use std::cell::RefCell;
use std::time::Instant;

type Decided = Box<dyn FnOnce(bool)>;

thread_local! {
    /// The quit that waits, told whether it goes ahead.
    static WAITING: RefCell<Option<Decided>> = const { RefCell::new(None) };
}

/// Whether the app quits, and updates stay as they are.
pub(super) fn quitting() -> bool {
    refresh(|r| r.quitting())
}

/// The app begins to quit, and updates stay as they are from here on. False
/// when the quit goes ahead at once. True when it waits for an installer
/// that is being cancelled, or that may yet start for a download the channel
/// refuses: `decided` then learns on the main thread whether it goes ahead,
/// which it does once the download is over, launchd has no job for the
/// installer and its process is gone. An installer that may still run or
/// start would install what was cancelled, so that calls the quit off, and
/// updates go on.
///
/// True too, without `decided`, for a second quit while the first one waits
/// or tidies up.
pub(crate) fn begin_quit(decided: impl FnOnce(bool) + 'static) -> bool {
    match begin(decided) {
        Begun::Goes => return false,
        Begun::Already => {}
        Begun::Settles => {
            fetch::end_refused_soon();
            std::thread::spawn(|| {
                let goes = settled(
                    &Instant::now(),
                    installer::presence,
                    installer::end,
                    installer::job_is_gone,
                );
                native::main_runloop(move || decide(goes));
            });
        }
    }
    true
}

/// What a quit comes to at first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Begun {
    /// At once.
    Goes,
    /// Another one is under way.
    Already,
    /// Once `settled` says so, which `decide` then takes.
    Settles,
}

pub(super) fn begin(decided: impl FnOnce(bool) + 'static) -> Begun {
    if quitting() {
        return Begun::Already;
    }
    user_driver::drop_refused_offer();
    let refused = FETCH.lock().may_stage_refused(channel());
    if refused && !disarming() {
        refresh(Refresh::disarm);
    }
    refresh(Refresh::quit_begins);
    PEEK.with(|peek| peek.borrow_mut().take());
    if !disarming() {
        refresh(Refresh::quit_goes);
        return Begun::Goes;
    }
    WAITING.with(|waiting| *waiting.borrow_mut() = Some(Box::new(decided)));
    Begun::Settles
}

/// Wait until nothing that was cancelled can install any more. `look` finds
/// the installer's process, `end` ends it, and `job_is_gone` says whether
/// launchd has no job left that starts one.
pub(super) fn settled(
    clock: &impl Clock,
    look: impl Fn() -> Presence,
    end: impl Fn(&[Process]),
    job_is_gone: impl Fn() -> bool,
) -> bool {
    installer::wait_until_gone(
        clock,
        || {
            // Read before the processes are: an installer that starts in
            // between is then among them.
            let may_start = FETCH.lock().may_stage_refused(channel());
            let presence = look();
            if presence != Presence::Absent || !may_start {
                return presence;
            }
            let submitted = FETCH.lock().submitted_refused(channel());
            if let Some(launch) = submitted
                && job_is_gone()
            {
                FETCH.lock().gone(launch);
            }
            // launchd may have started it since the look, so look again.
            Presence::Unknown
        },
        end,
    )
}

pub(super) fn decide(goes: bool) {
    let decided = WAITING.with(|waiting| waiting.borrow_mut().take());
    if goes {
        refresh(Refresh::quit_goes);
    } else {
        refresh(Refresh::quit_called_off);
        follow::change(Follow::ends);
        check_soon(Next::CheckSilently);
    }
    if let Some(decided) = decided {
        decided(goes);
    }
}
