//! What a quit does about updates. Displays are dismissed for good while the
//! app quits, so nothing may call the quit off once that begins: `begin_quit`
//! first stops every update from moving on, then settles a cancellation
//! under way, and only then lets the quit go ahead. From there on Sparkle
//! starts no check, and what it still fetches is a version the channel takes.

use super::fetch::{self, FETCH};
use super::installer::{self, Presence, Process};
use super::{PEEK, channel, check_soon, disarming, refresh};
use crate::mac::native;
use agent_screen_model::update::{Next, Refresh};
use std::cell::RefCell;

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
/// which it does once the download is over and the installer's process is
/// gone. An installer that may still run or start would install what was
/// cancelled, so that calls the quit off, and updates go on.
///
/// True too, without `decided`, for a second quit while the first one waits
/// or tidies up.
pub(crate) fn begin_quit(decided: impl FnOnce(bool) + 'static) -> bool {
    if quitting() {
        return true;
    }
    let refused = FETCH.lock().may_stage_refused(channel(), fetch::now());
    if refused && !disarming() {
        refresh(Refresh::disarm);
    }
    refresh(Refresh::quit_begins);
    PEEK.with(|peek| peek.borrow_mut().take());
    if !disarming() {
        refresh(Refresh::quit_goes);
        return false;
    }
    fetch::end_refused();
    WAITING.with(|waiting| *waiting.borrow_mut() = Some(Box::new(decided)));
    std::thread::spawn(|| {
        let goes = settled(installer::presence, installer::end);
        native::main_runloop(move || decide(goes));
    });
    true
}

/// Wait until nothing that was cancelled can install any more. `look` finds
/// the installer's process, and `end` ends it.
pub(super) fn settled(look: impl Fn() -> Presence, end: impl Fn(&[Process])) -> bool {
    installer::wait_until_gone(
        || {
            // Read before the processes are: an installer that starts in
            // between is then among them.
            let may_start = FETCH.lock().may_stage_refused(channel(), fetch::now());
            match look() {
                Presence::Absent if may_start => Presence::Unknown,
                Presence::Running(processes) => {
                    for process in &processes {
                        FETCH.lock().launched(fetch::at(process.start));
                    }
                    Presence::Running(processes)
                }
                presence => presence,
            }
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
        check_soon(Next::CheckSilently);
    }
    if let Some(decided) = decided {
        decided(goes);
    }
}
