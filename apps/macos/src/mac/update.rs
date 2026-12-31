//! Agent Screen updates itself through Sparkle (ADR 0012).
//!
//! Release builds carry Sparkle.framework. Sparkle checks the feed of the
//! user's channel (Stable: the latest GitHub release; Nightly: the rolling
//! `nightly` pre-release) at launch and every few hours
//! (`agent_screen_model::update::CHECK_EVERY_SECS`) and downloads a new
//! version in the background, checked against the `EdDSA` key in Info.plist.
//! Installing replaces the app and restarts it, which ends every Agent
//! Display, so it waits: Sparkle hands Agent Screen the install, the ready
//! card tells the user, and Agent Screen runs it once no display is in use
//! (`Shell::watch_updates`), or when the user picks Restart to Update.
//! Quitting installs it too.
//!
//! Sparkle checks nothing while an update waits, so Agent Screen reads the
//! feed itself (`peek`) and replaces the update once a newer one is out
//! (`supersede`).
//!
//! An update the user asked for shows on the Update card all the way
//! (`follow`); Sparkle's own windows never open (`user_driver`).
//!
//! The framework loads at run time, so a build without it, such as the
//! development bundle, runs without updates.

mod channels;
mod fetch;
pub(crate) mod follow;
mod installer;
mod job;
mod peek;
mod quit;
#[cfg(test)]
mod tests;
mod user_driver;

pub(crate) use channels::{channel, set_channel};
pub(crate) use follow::check;
pub(crate) use quit::begin_quit;

use super::native::{self, MenuAction, Native};
use agent_screen_model::update::{Agents, By, Channel, Follow, Next, Peeked, Refresh};
use block2::{DynBlock, RcBlock};
use fetch::FETCH;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{
    NSBundle, NSDictionary, NSError, NSLocalizedDescriptionKey, NSProcessInfo, NSSet, NSString,
    NSUserDefaults,
};
use parking_lot::Mutex;
use quit::quitting;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use user_driver::UserDriver;

/// How long a read of the feed may take, and how long Restart to Update
/// waits for one before it installs what is staged.
const PEEK_TIMEOUT: Duration = Duration::from_secs(10);
const RESTART_PEEK_TIMEOUT: Duration = Duration::from_secs(2);

/// Between Sparkle checks while a cancelled `Autoupdate` exits.
const DISARM_RETRY: Duration = Duration::from_millis(300);

/// The displays agents use now, kept current by the Shell on every change
/// of the model, for Sparkle's callbacks.
static AGENTS_LOSE: Mutex<Agents> = Mutex::new(Agents::new());

/// Installs a script's made-up update ran instead of restarting.
static DEBUG_INSTALLS: AtomicUsize = AtomicUsize::new(0);

/// A downloaded update: its version, and what installs it and restarts
/// the app.
type Pending = (String, Box<dyn Fn()>);

thread_local! {
    static UPDATER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static USER_DRIVER: RefCell<Option<Retained<UserDriver>>> = const { RefCell::new(None) };
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// A downloaded update waiting to be installed.
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static REFRESH: RefCell<Refresh> = RefCell::new(Refresh::default());
    /// The read of the feed in flight: its number, and who waits for it.
    static PEEK: RefCell<Option<(u64, By)>> = const { RefCell::new(None) };
    /// Numbers reads of the feed and pending checks, so a late one is told
    /// from the latest.
    static TURN: Cell<u64> = const { Cell::new(0) };
    /// The latest check waiting for Sparkle to be free.
    static NEXT_CHECK: Cell<u64> = const { Cell::new(0) };
    /// The channel Sparkle last asked the feed of.
    static CHECKED: Cell<Channel> = const { Cell::new(Channel::Stable) };
    /// Sparkle installs and opens the new version once this app quits.
    static RELAUNCHES: Cell<bool> = const { Cell::new(false) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "AgentScreenUpdaterDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    impl Delegate {
        /// The user's channel's feed, or a script's test feed. Sparkle
        /// asks before every check (including configuration validation
        /// before branching to `resumeInstallingUpdate`), so a new channel
        /// holds from the next check.
        #[unsafe(method_id(feedURLStringForUpdater:))]
        fn feed(&self, _updater: &AnyObject) -> Option<Retained<NSString>> {
            CHECKED.set(channel());
            Some(NSString::from_str(&feed()))
        }

        /// Asked before every check, as the feed's URL is.
        #[unsafe(method_id(allowedChannelsForUpdater:))]
        fn allowed_channels(&self, _updater: &AnyObject) -> Retained<NSSet<NSString>> {
            let names = channel().sparkle_channels().iter();
            NSSet::from_retained_slice(&names.map(|name| NSString::from_str(name)).collect::<Vec<_>>())
        }

        /// Sparkle loads a feed only when it finds no staged installer
        /// (`resumeInstallingUpdate` skips it).
        #[unsafe(method(updater:didFinishLoadingAppcast:))]
        fn did_finish_loading_appcast(&self, _updater: &AnyObject, _appcast: &AnyObject) {
            let running = disarming() && installer::may_run();
            refresh(|r| r.feed_loaded(running));
        }

        /// Sparkle asks before every install. NO ends the update driver
        /// that holds the staged installer and changes nothing on disk.
        /// Dropping `SPUUpdater` doesn't end it: its driver's completion
        /// block retains the updater, and `Autoupdate` refuses a second
        /// connection while the driver keeps the first (Sparkle 2.10.1).
        #[unsafe(method(updaterShouldRelaunchApplication:))]
        fn should_relaunch(&self, _updater: &AnyObject) -> Bool {
            Bool::new(!disarming() && !quitting())
        }

        /// Sparkle asks this app to quit next, and opens the new version.
        #[unsafe(method(updaterWillRelaunchApplication:))]
        fn will_relaunch(&self, _updater: &AnyObject) {
            RELAUNCHES.set(true);
        }

        /// Reject a Nightly update before downloading if the user switched
        /// back to Stable while the appcast fetch was in flight.
        #[unsafe(method(updater:shouldProceedWithUpdate:updateCheck:error:))]
        fn should_proceed(
            &self,
            _updater: &AnyObject,
            item: &AnyObject,
            _update_check: isize,
            error: *mut *mut NSError,
        ) -> Bool {
            if quitting() {
                return refuse(error, "Agent Screen quits.");
            }
            if item_allowed(item) {
                return Bool::YES;
            }
            let version = display_version(item);
            tracing::info!(
                "update: declining {version} because channel is {}",
                channel().as_str()
            );
            refuse(error, "Skipped a Nightly build after switching to Stable.")
        }

        /// Asked before every check, Sparkle's own too.
        #[unsafe(method(updater:mayPerformUpdateCheck:error:))]
        fn may_check(
            &self,
            _updater: &AnyObject,
            _update_check: isize,
            error: *mut *mut NSError,
        ) -> Bool {
            if refresh(|r| r.may_check()) {
                return Bool::YES;
            }
            refuse(error, "Agent Screen quits.")
        }

        /// The Update card links to what's new, so Sparkle needn't get it.
        #[unsafe(method(updater:shouldDownloadReleaseNotesForUpdate:))]
        fn wants_release_notes(&self, _updater: &AnyObject, _item: &AnyObject) -> Bool {
            Bool::NO
        }

        /// The Update card may offer a version from before the channel
        /// changed. Sparkle starts the download after this returns, so one
        /// the channel refuses ends in the main thread's next turn.
        #[unsafe(method(updater:willDownloadUpdate:withRequest:))]
        fn will_download(&self, _updater: &AnyObject, item: &AnyObject, _request: &AnyObject) {
            let version = channel_version(item);
            tracing::info!("update: downloading {version}");
            follow::change(|follow| follow.downloads(version.clone()));
            FETCH.lock().downloads(version);
            fetch::end_refused_soon();
        }

        /// Sparkle starts the installer right after this, which extracts.
        #[unsafe(method(updater:willExtractUpdate:))]
        fn will_extract(&self, _updater: &AnyObject, item: &AnyObject) {
            let version = channel_version(item);
            follow::change(|follow| follow.prepares(version.clone()));
            fetch::launches(version);
        }

        /// Sparkle calls this once launchd has taken the installer's job, in
        /// place of the one before, and not when that failed.
        #[unsafe(method(updater:didExtractUpdate:))]
        fn did_extract(&self, _updater: &AnyObject, item: &AnyObject) {
            FETCH.lock().replaced(&channel_version(item));
        }

        /// Sparkle downloaded an update and would install it when the app
        /// quits: Agent Screen takes the install, to run it once no Agent
        /// Display is open. One the channel no longer allows is cancelled
        /// once this driver ends, which the refusal does.
        #[unsafe(method(updater:willInstallUpdateOnQuit:immediateInstallationBlock:))]
        fn will_install_on_quit(
            &self,
            _updater: &AnyObject,
            item: &AnyObject,
            install: &DynBlock<dyn Fn()>,
        ) -> Bool {
            if !item_allowed(item) {
                let version = display_version(item);
                tracing::info!(
                    "update: rejecting downloaded {version} because channel is {}",
                    channel().as_str()
                );
                refresh(Refresh::disarm);
                return Bool::NO;
            }
            ready(display_version(item), sparkle_install(install));
            Bool::YES
        }

        /// Sparkle writes `SUSkippedVersion` after the reply that cancels an
        /// installer, and hides every version up to it from then on. The
        /// key goes here, before the next check reads it.
        #[unsafe(method(updater:didFinishUpdateCycleForUpdateCheck:error:))]
        fn did_finish_cycle(
            &self,
            _updater: &AnyObject,
            _update_check: isize,
            _error: Option<&NSError>,
        ) {
            FETCH.lock().session_over();
            RELAUNCHES.set(false);
            user_driver::forget_offer();
            // The channel changed during the check, so the new one's is due.
            if CHECKED.get() != channel() {
                refresh(Refresh::disarm);
            }
            if disarming() || quitting() {
                clear_skipped_version();
            }
            let running = disarming() && installer::may_run();
            match refresh(|r| r.cycle_done(running)) {
                Next::Nothing => {
                    if running {
                        tracing::warn!("update: the cancelled installer still runs");
                    }
                    follow::session_over(running);
                }
                next => check_soon(next),
            }
        }

        /// Sparkle is about to install what the user agreed to. While agents
        /// use displays the user hasn't agreed to end, the ready card warns
        /// first.
        #[unsafe(method(updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:))]
        fn postpone_relaunch(
            &self,
            _updater: &AnyObject,
            item: &AnyObject,
            install: &DynBlock<dyn Fn()>,
        ) -> Bool {
            if !item_allowed(item) {
                let version = display_version(item);
                tracing::info!(
                    "update: ignoring relaunch for {version} because channel is {}",
                    channel().as_str()
                );
                return Bool::YES;
            }
            if !refresh(|r| r.warns(&AGENTS_LOSE.lock())) {
                return Bool::NO;
            }
            refresh(Refresh::reset);
            follow::change(Follow::ends);
            let version = display_version(item);
            let install = sparkle_install(install);
            PENDING.with(|p| *p.borrow_mut() = Some((version, install)));
            native::main_async(|| {
                native::send(Native::Menu(MenuAction::InstallUpdate));
            });
            Bool::YES
        }
    }
);

/// Whether the quit under way is an update's, with the new version opening
/// right after it.
pub(crate) fn relaunches() -> bool {
    RELAUNCHES.get()
}

/// NO to a question Sparkle takes `error` with.
fn refuse(error: *mut *mut NSError, why: &str) -> Bool {
    if !error.is_null() {
        let domain = NSString::from_str("com.fanzzzd.AgentScreen.update");
        let message = NSString::from_str(why);
        // SAFETY: `NSLocalizedDescriptionKey` is a Foundation constant string, valid for the process; `error`
        // is non-null (checked) and is Sparkle's NSError out-parameter, which its callback may write once.
        unsafe {
            let info: Retained<NSDictionary<NSString, AnyObject>> =
                NSDictionary::from_slices(&[NSLocalizedDescriptionKey], &[&*message as &AnyObject]);
            let err = NSError::errorWithDomain_code_userInfo(&domain, 1, Some(&info));
            *error = Retained::autorelease_ptr(err);
        }
    }
    Bool::NO
}

/// Sparkle's block that installs and restarts, kept for later.
fn sparkle_install(install: &DynBlock<dyn Fn()>) -> Box<dyn Fn()> {
    let block: RcBlock<dyn Fn()> = install.copy();
    Box::new(move || block.call(()))
}

/// `version` is downloaded and waits for `install`: the Shell shows the
/// ready card and watches for a moment no display is in use.
fn ready(version: String, install: Box<dyn Fn()>) {
    let active = channel();
    if !agent_screen_model::update::channel_allows(active, &version) {
        tracing::info!(
            "update: ignoring {version} because channel is {}",
            active.as_str()
        );
        return;
    }
    tracing::info!("update: {version} is downloaded and waits to be installed");
    // Sparkle ends the installer before when it launches this one's.
    refresh(Refresh::reset);
    PENDING.with(|p| *p.borrow_mut() = Some((version, install)));
    let followed = follow::change(Follow::ready);
    native::send(Native::UpdateReady { followed });
}

/// A made-up downloaded update for scripts, as Sparkle hands one over.
/// Its install only counts (`debug_installs`); nothing restarts. An app that
/// updates itself takes none, so its real update stays.
pub(crate) fn debug_ready(version: String) {
    if available() {
        return;
    }
    ready(
        version,
        Box::new(|| {
            if !disarming() {
                DEBUG_INSTALLS.fetch_add(1, Ordering::Relaxed);
                follow::change(Follow::ends);
            }
        }),
    );
}

/// Installs of `debug_ready`'s updates so far.
pub(crate) fn debug_installs() -> usize {
    DEBUG_INSTALLS.load(Ordering::Relaxed)
}

fn display_version(item: &AnyObject) -> String {
    // SAFETY: `-displayVersionString` returns an NSString or nil.
    let version: Option<Retained<NSString>> = unsafe { msg_send![item, displayVersionString] };
    version.map(|v| v.to_string()).unwrap_or_default()
}

fn bundle_version(item: &AnyObject) -> String {
    // SAFETY: `-versionString` returns an NSString or nil.
    let version: Option<Retained<NSString>> = unsafe { msg_send![item, versionString] };
    version.map(|v| v.to_string()).unwrap_or_default()
}

/// The one of `item`'s versions that tells its channel.
fn channel_version(item: &AnyObject) -> String {
    let display = display_version(item);
    if agent_screen_model::update::is_nightly_version(&display) {
        display
    } else {
        bundle_version(item)
    }
}

fn item_allowed(item: &AnyObject) -> bool {
    agent_screen_model::update::channel_allows(channel(), &channel_version(item))
}

/// A feed for tests: `AGENTSCREEN_UPDATE_FEED`, honored only where the test
/// control methods are.
fn test_feed() -> Option<String> {
    let debug =
        cfg!(debug_assertions) || std::env::var_os("AGENTSCREEN_DEBUG").is_some_and(|v| v == "1");
    debug
        .then(|| std::env::var("AGENTSCREEN_UPDATE_FEED").ok())
        .flatten()
        .filter(|f| !f.is_empty())
}

/// The feed Sparkle reads: a script's test feed first, then the channel's.
pub(crate) fn feed() -> String {
    test_feed().unwrap_or_else(|| channel().feed_url(agent_screen_model::update::REPO))
}

/// Start Sparkle, when this build carries it. Only the user's own Agent
/// Screen updates itself; a test or development instance doesn't, unless
/// a script gives it a test feed.
pub(crate) fn start() {
    if agent_screen_mcp::endpoint::instance().is_some() && test_feed().is_none() {
        return;
    }
    if AnyClass::get(c"SPUUpdater").is_none() {
        let Some(frameworks) = NSBundle::mainBundle().privateFrameworksPath() else {
            return;
        };
        let path = format!("{frameworks}/Sparkle.framework");
        let Some(bundle) = NSBundle::bundleWithPath(&NSString::from_str(&path)) else {
            return;
        };
        // Sparkle, signed with the app, from its own Frameworks folder.
        // SAFETY: loads Sparkle from this app's own signed Frameworks folder, on the main thread; its initialisers have no preconditions of ours.
        if !unsafe { bundle.load() } {
            tracing::warn!("update: couldn't load {path}");
            return;
        }
    }
    if start_updater() {
        check_in_background();
    }
}

/// Cancel the update that waits, then have Sparkle check as `next`. The
/// refresh is disarming, so its install ends in `should_relaunch`'s NO,
/// which lets go of `Autoupdate`; the next checks resume that and
/// `UserDriver` cancels it.
fn cancel_staged(next: Next) {
    let staged = PENDING.with(|p| p.borrow_mut().take());
    if available() {
        if let Some((_, refused)) = &staged {
            refused();
        }
        check_soon(next);
    } else {
        refresh(Refresh::reset);
    }
    if let Some((version, _)) = staged {
        tracing::info!("update: dropped {version}, which waited to be installed");
        native::send(Native::UpdateChanged);
    }
}

/// Check as `next` says once Sparkle is free: it ignores a check while a
/// session is in progress, which its own probe after each cycle is too.
fn check_soon(next: Next) {
    let turn = next_turn();
    NEXT_CHECK.set(turn);
    after(DISARM_RETRY, move || {
        if NEXT_CHECK.get() != turn || !disarming() {
            return;
        }
        if session_in_progress() {
            check_soon(next);
        } else if next == Next::CheckVisibly {
            check_with_sparkle();
        } else {
            check_in_background();
        }
    });
}

fn refresh<R>(f: impl FnOnce(&mut Refresh) -> R) -> R {
    REFRESH.with(|r| f(&mut r.borrow_mut()))
}

fn next_turn() -> u64 {
    TURN.set(TURN.get() + 1);
    TURN.get()
}

/// Run `f` on the main thread after `wait`.
fn after(wait: Duration, f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(wait);
        native::main_runloop(f);
    });
}

/// True while a staged `Autoupdate` installer is being cancelled.
pub(crate) fn disarming() -> bool {
    refresh(|r| r.disarming())
}

fn start_updater() -> bool {
    let Some(updater_class) = AnyClass::get(c"SPUUpdater") else {
        tracing::warn!("update: Sparkle has no SPUUpdater");
        return false;
    };
    let host = NSBundle::mainBundle();
    // SAFETY: `UserDriver` is defined in this file and inherits `NSObject`, whose `-init` takes no arguments.
    let user_driver: Retained<UserDriver> = unsafe { msg_send![UserDriver::alloc(), init] };
    // SAFETY: as for `UserDriver`, with `Delegate`.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    // SAFETY: `+alloc` gives an uninitialised SPUUpdater, which
    // `-initWithHostBundle:applicationBundle:userDriver:delegate:` consumes with two NSBundles, an SPUUserDriver and an
    // SPUUpdaterDelegate object, and returns initialised, or nil.
    let updater: Option<Retained<AnyObject>> = unsafe {
        let allocated: Allocated<AnyObject> = msg_send![updater_class, alloc];
        msg_send![
            allocated,
            initWithHostBundle: &*host,
            applicationBundle: &*host,
            userDriver: &*user_driver,
            delegate: &*delegate
        ]
    };
    let Some(updater) = updater else {
        return false;
    };
    // SAFETY: `-startUpdater:` takes an optional NSError** (null here) and returns BOOL.
    let started: Bool =
        unsafe { msg_send![&*updater, startUpdater: std::ptr::null_mut::<*mut NSError>()] };
    if !started.as_bool() {
        tracing::warn!("update: Sparkle failed to start");
        return false;
    }
    tracing::info!(
        "update: Sparkle started, channel {}, feed {}",
        channel().as_str(),
        feed()
    );
    // Every few hours while the app runs, and once now: a Mac that sleeps
    // through the scheduled check still hears of a release at launch.
    let every =
        f64::from(u32::try_from(agent_screen_model::update::CHECK_EVERY_SECS).unwrap_or(u32::MAX));
    // SAFETY: `-setUpdateCheckInterval:` takes an NSTimeInterval (double) and returns void.
    let () = unsafe { msg_send![&*updater, setUpdateCheckInterval: every] };
    UPDATER.with(|u| *u.borrow_mut() = Some(updater));
    USER_DRIVER.with(|u| *u.borrow_mut() = Some(user_driver));
    DELEGATE.with(|d| *d.borrow_mut() = Some(delegate));
    true
}

/// Have background checks offer every version again.
fn clear_skipped_version() {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.removeObjectForKey(&NSString::from_str("SUSkippedVersion"));
}

/// Whether this build updates itself.
pub(crate) fn available() -> bool {
    UPDATER.with(|u| u.borrow().is_some())
}

/// Check now as the user's own check, which the Update card shows. Sparkle
/// ignores it while a session is in progress; `check` waits for its end.
fn check_with_sparkle() {
    UPDATER.with(|u| {
        if let Some(updater) = u.borrow().as_ref() {
            // SAFETY: `-checkForUpdates` takes no arguments and returns void.
            let () = unsafe { msg_send![&**updater, checkForUpdates] };
        }
    });
}

/// Check now without a window, as the scheduled check does: at launch,
/// and for scripts.
pub(crate) fn check_in_background() {
    UPDATER.with(|u| {
        if let Some(updater) = u.borrow().as_ref() {
            // SAFETY: `-checkForUpdatesInBackground` takes no arguments and returns void.
            let () = unsafe { msg_send![&**updater, checkForUpdatesInBackground] };
        }
    });
}

fn session_in_progress() -> bool {
    UPDATER.with(|u| {
        u.borrow().as_ref().is_some_and(|updater| {
            // SAFETY: `-sessionInProgress` takes no arguments and returns BOOL.
            let busy: Bool = unsafe { msg_send![&**updater, sessionInProgress] };
            busy.as_bool()
        })
    })
}

/// The version of the update waiting to be installed.
pub(crate) fn pending() -> Option<String> {
    PENDING.with(|p| p.borrow().as_ref().map(|(v, _)| v.clone()))
}

/// The user chose Restart to Update, told that it ends `agents`. The newest version installs, or the waiting one when the feed
/// names none, or doesn't answer in `RESTART_PEEK_TIMEOUT`.
pub(crate) fn restart(agents: Agents) {
    if quitting() {
        return;
    }
    let by = By::User { agents };
    let reading = PEEK.with(|peek| match &mut *peek.borrow_mut() {
        Some((_, waits @ By::User { .. })) => {
            *waits = by.clone();
            true
        }
        _ => false,
    });
    if let Some(version) = pending() {
        follow::change(|follow| follow.restarts(version));
    }
    if reading {
        return;
    }
    if pending().is_some() && peeks() && refresh(|r| r.due(now(), true)) {
        peek(by, RESTART_PEEK_TIMEOUT);
    } else {
        install(by);
    }
}

/// The install watch looks after the waiting update: `idle` when no
/// display has been in use for long enough to restart. An install wants a
/// recent read of the feed. Without one this call reads it and the next
/// installs, so a display made meanwhile still holds the restart.
pub(crate) fn poll(idle: bool) {
    if peeking() || quitting() {
        return;
    }
    if peeks() && refresh(|r| r.due(now(), idle)) {
        peek(By::Watch, PEEK_TIMEOUT);
    } else if idle {
        tracing::info!("update: no display is in use, so it installs");
        install(By::Watch);
    }
}

/// Check now for scripts, whether or not an update waits.
pub(crate) fn debug_check() {
    if quitting() {
        return;
    }
    if pending().is_none() {
        check_in_background();
    } else if !peeking() && peeks() {
        peek(By::Watch, PEEK_TIMEOUT);
    }
}

/// The refresh's phase and the version it last went for, for scripts.
pub(crate) fn debug_refresh() -> (&'static str, Option<String>) {
    refresh(|r| (r.phase().as_str(), r.target().map(ToString::to_string)))
}

/// Whether this build reads the feed. One without Sparkle does only for a
/// script's test feed.
fn peeks() -> bool {
    available() || test_feed().is_some()
}

fn peeking() -> bool {
    PEEK.with(|peek| peek.borrow().is_some())
}

/// Read the feed for `by` while an update waits.
fn peek(by: By, timeout: Duration) {
    let turn = next_turn();
    PEEK.set(Some((turn, by)));
    let channel = channel();
    peek::fetch(&feed(), timeout, move |feed| {
        peeked(turn, channel, feed.as_deref());
    });
    after(timeout, move || peeked(turn, channel, None));
}

fn peeked(turn: u64, read_for: Channel, feed: Option<&str>) {
    let Some((_, by)) = PEEK.with(|p| p.borrow_mut().take_if(|(current, _)| *current == turn))
    else {
        return;
    };
    let Some(pending) = pending() else {
        return;
    };
    if read_for != channel() {
        if by != By::Watch {
            install(by);
        }
        return;
    }
    let offer =
        feed.and_then(|f| agent_screen_model::update::newest_offer(f, read_for, macos_version()));
    match refresh(|r| r.peeked(now(), &pending, offer, by.clone())) {
        Peeked::Supersede(newer) => {
            tracing::info!("update: {newer} is out, so it replaces {pending}");
            cancel_staged(by.check());
        }
        Peeked::Keep if by == By::Watch => {
            tracing::debug!("update: {pending} stays, the feed offers nothing newer");
        }
        Peeked::Keep => install(by),
    }
}

/// Seconds since 1970, which go on while the Mac sleeps.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn macos_version() -> (u32, u32, u32) {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    let part = |n| u32::try_from(n).unwrap_or(0);
    (
        part(v.majorVersion),
        part(v.minorVersion),
        part(v.patchVersion),
    )
}

/// Install the waiting update and restart Agent Screen. Agent Displays stay,
/// and agents lose a phone or one of the user's screens they use: those `by`
/// didn't agree to disconnect stop it here, as an agent's display stops an
/// automatic install.
/// Sparkle asks `postpone_relaunch` once per update, and not again when the
/// block it was given then runs.
fn install(by: By) {
    if quitting() {
        return;
    }
    let pending = PENDING.with(|p| p.borrow_mut().take());
    if let Some((version, block)) = pending {
        let active = channel();
        if !agent_screen_model::update::channel_allows(active, &version) {
            tracing::info!(
                "update: dropping pending {version} because channel is {}",
                active.as_str()
            );
            follow::change(Follow::ends);
            return;
        }
        let agents = agents_lose();
        let watch = by == By::Watch;
        if !refresh(|r| r.install(by, &agents)) {
            tracing::info!("update: {version} waits, agents use {agents:?} by now");
            PENDING.with(|p| *p.borrow_mut() = Some((version, block)));
            if !watch {
                follow::change(Follow::ends);
                native::send(Native::Menu(MenuAction::InstallUpdate));
            }
            return;
        }
        tracing::info!("update: installing {version} and restarting");
        block();
    }
}

pub(crate) fn set_agents_lose(agents: Agents) {
    let mut using = AGENTS_LOSE.lock();
    if *using != agents {
        tracing::debug!("update: agents use {agents:?}");
        *using = agents;
    }
}

/// What Sparkle's delegate reads before a relaunch, also for scripts.
pub(crate) fn agents_lose() -> Agents {
    AGENTS_LOSE.lock().clone()
}

/// The last version the Update card told the user about, in the
/// instance's store, so the card shows once per version across restarts
/// and the e2e instance keeps its own.
pub(crate) fn load_told() -> Option<String> {
    use agent_screen_store::records::UpdateTold;
    crate::state::store().get::<UpdateTold>().map(|told| told.0)
}

pub(crate) fn save_told(version: &str) {
    use agent_screen_store::records::UpdateTold;
    if !crate::state::store().put(&UpdateTold(version.into())) {
        tracing::warn!("update: couldn't save the version told");
    }
}
