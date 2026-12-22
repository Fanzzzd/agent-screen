//! What Sparkle fetches now, and how a quit ends a download.

use super::{UPDATER, channel, session_in_progress};
use crate::mac::native;
use agent_screen_model::update::Fetch;
use objc2::runtime::AnyObject;
use objc2::{msg_send, sel};
use objc2_foundation::{NSError, NSString};
use parking_lot::Mutex;
use std::sync::LazyLock;

/// Written by Sparkle's callbacks, and read by the thread a quit waits on.
pub(super) static FETCH: LazyLock<Mutex<Fetch>> = LazyLock::new(Mutex::default);

/// Sparkle is about to ask launchd for the installer of `version`. It does
/// that in a block it puts on the main queue next. One put there from a
/// block that is ahead of Sparkle's runs after it, and Sparkle's request is
/// done by then, also when its session was ended meanwhile.
pub(super) fn launches(version: String) {
    let launch = FETCH.lock().launches(version);
    native::main_async(move || {
        native::main_async(move || FETCH.lock().submitted(launch));
    });
}

/// End a download that the channel refuses, if one runs, in the main
/// queue's next turn. A download the user agreed to a moment ago starts in a
/// turn before that.
pub(super) fn end_refused_soon() {
    native::main_async(end_refused);
}

fn end_refused() {
    let refused = FETCH.lock().downloads_refused(channel());
    if refused && !session_in_progress() {
        FETCH.lock().session_over();
    } else if refused {
        tracing::info!("update: ending a download that the channel refuses");
        abort_session();
    }
}

/// `SUInstallationCanceledError` in Sparkle's `SUErrors.h`, which it neither
/// shows nor follows with another check.
const CANCELED: isize = 4007;

/// Have Sparkle drop its session and the download in it. `SPUUpdater` offers
/// no way to end a background check, so this asks the driver it keeps
/// (2.10.1). Without that driver nothing happens, and the session goes on.
/// `didFinishUpdateCycleForUpdateCheck` tells when it is over.
fn abort_session() {
    let Some(updater) = UPDATER.with(|u| u.borrow().clone()) else {
        return;
    };
    let Some(ivar) = updater.class().instance_variable(c"_driver") else {
        tracing::warn!("update: Sparkle has no driver to end the download with");
        return;
    };
    // SAFETY: `_driver` is an object pointer, strong or nil, of the live `updater`, read on the main thread as
    // Sparkle writes it.
    let driver = unsafe { ivar.load_ptr::<*mut AnyObject>(&updater).read() };
    // SAFETY: nil or the live driver just read, which this keeps while it aborts.
    let Some(driver) = (unsafe { objc2::rc::Retained::retain(driver) }) else {
        return;
    };
    // SAFETY: `-respondsToSelector:` takes a SEL and returns BOOL, on any NSObject.
    let aborts: bool =
        unsafe { msg_send![&*driver, respondsToSelector: sel!(abortUpdateWithError:)] };
    if !aborts {
        tracing::warn!("update: Sparkle's driver can't end the download");
        return;
    }
    let domain = NSString::from_str("SUSparkleErrorDomain");
    // SAFETY: no user info, so nothing whose type could be wrong.
    let error = unsafe { NSError::errorWithDomain_code_userInfo(&domain, CANCELED, None) };
    // SAFETY: `-abortUpdateWithError:` of `SPUUpdateDriver` takes an NSError and returns void, on the main thread.
    let () = unsafe { msg_send![&*driver, abortUpdateWithError: &*error] };
}
