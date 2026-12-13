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
//! The framework loads at run time, so a build without it, such as the
//! development bundle, runs without updates.

use super::native::{self, MenuAction, Native};
use agent_screen_model::update::Channel;
use block2::{DynBlock, RcBlock};
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol, Sel};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_foundation::{
    NSBundle, NSDictionary, NSError, NSLocalizedDescriptionKey, NSString, NSUserDefaults,
};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// `SPUUserUpdateChoiceSkip` in Sparkle's `SPUUserUpdateState.h`. Replying
/// with this during `SPUUserUpdateStageInstalling` calls `cancelUpdate`,
/// sending `SPUCancelInstallation` to `Autoupdate` so it exits without
/// installing on quit.
const SPU_USER_UPDATE_CHOICE_SKIP: isize = 0;

/// Agent Displays an agent uses now, kept current by the Shell on every
/// change of the model, for Sparkle's callbacks.
static AGENTS_USING: AtomicUsize = AtomicUsize::new(0);

/// The update channel, read from its file on first use. The control
/// socket's diagnostics read it off the main thread.
static CHANNEL: Mutex<Option<Channel>> = Mutex::new(None);

/// Installs a script's made-up update ran instead of restarting.
static DEBUG_INSTALLS: AtomicUsize = AtomicUsize::new(0);

/// True while Stable mode is disarming a potentially prepared Nightly
/// `Autoupdate` installer before the app may terminate.
static DISARMING_NIGHTLY: AtomicBool = AtomicBool::new(false);

/// A downloaded update: its version, and what installs it and restarts
/// the app.
type Pending = (String, Box<dyn Fn()>);

thread_local! {
    static UPDATER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static USER_DRIVER: RefCell<Option<Retained<UserDriver>>> = const { RefCell::new(None) };
    static STANDARD_DRIVER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// A downloaded update waiting to be installed.
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    /// Set when `will_install_on_quit` sees a disallowed update finish in
    /// flight so `did_finish_cycle` immediately probes and cancels `Autoupdate`.
    static CANCEL_PREPARED: Cell<bool> = const { Cell::new(false) };
    /// Whether the update currently shown by Sparkle's UI driver is a Nightly.
    static ACTIVE_ITEM_NIGHTLY: Cell<bool> = const { Cell::new(false) };
    /// Deferred termination callback waiting for `DISARMING_NIGHTLY` to clear.
    static ON_DISARMED: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

define_class!(
    /// Thin proxy around `SPUStandardUserDriver` so Agent Screen can cancel a
    /// prepared Nightly `Autoupdate` installer (via `SPUUserUpdateChoiceSkip`)
    /// when the user leaves the Nightly channel while keeping Sparkle's
    /// standard UI for every allowed update.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "AgentScreenUserDriver"]
    struct UserDriver;

    unsafe impl NSObjectProtocol for UserDriver {}

    impl UserDriver {
        #[unsafe(method(respondsToSelector:))]
        fn responds_to_selector(&self, sel: Sel) -> Bool {
            if sel == sel!(showUpdateFoundWithAppcastItem:state:reply:)
                || sel == sel!(showReadyToInstallAndRelaunch:)
                || sel == sel!(forwardingTargetForSelector:)
                || sel == sel!(conformsToProtocol:)
            {
                return Bool::YES;
            }
            STANDARD_DRIVER.with(|d| {
                d.borrow()
                    .as_ref()
                    .map_or(Bool::NO, |inner| {
                        // SAFETY: `-respondsToSelector:` takes a SEL and
                        // returns BOOL; `inner` is Sparkle's live driver.
                        unsafe { msg_send![&**inner, respondsToSelector: sel] }
                    })
            })
        }

        #[unsafe(method(conformsToProtocol:))]
        fn conforms_to_protocol(&self, protocol: &AnyObject) -> Bool {
            STANDARD_DRIVER.with(|d| {
                d.borrow()
                    .as_ref()
                    .map_or(Bool::NO, |inner| {
                        // SAFETY: `-conformsToProtocol:` takes a Protocol
                        // object and returns BOOL; `inner` is Sparkle's live
                        // driver.
                        unsafe { msg_send![&**inner, conformsToProtocol: protocol] }
                    })
            })
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn forwarding_target(&self, _sel: Sel) -> *mut AnyObject {
            STANDARD_DRIVER.with(|d| {
                d.borrow()
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |inner| {
                        Retained::as_ptr(inner).cast_mut()
                    })
            })
        }

        #[unsafe(method(showUpdateFoundWithAppcastItem:state:reply:))]
        fn show_update_found(
            &self,
            item: &AnyObject,
            state: &AnyObject,
            reply: &DynBlock<dyn Fn(isize)>,
        ) {
            if !item_allowed(item) {
                let version = display_version(item);
                log::info!(
                    "update: canceling disallowed {version} installer because channel is {}",
                    channel().as_str()
                );
                ACTIVE_ITEM_NIGHTLY.with(|f| f.set(false));
                CANCEL_PREPARED.with(|c| c.set(false));
                reply.call((SPU_USER_UPDATE_CHOICE_SKIP,));
                return;
            }
            ACTIVE_ITEM_NIGHTLY.with(|f| f.set(item_is_nightly(item)));
            STANDARD_DRIVER.with(|d| {
                if let Some(inner) = d.borrow().as_ref() {
                    // SAFETY: forwards the call Sparkle made to us with the
                    // same arguments, to the standard driver that
                    // implements `-showUpdateFoundWithAppcastItem:state:reply:`
                    // and returns void.
                    unsafe {
                        let () = msg_send![
                            &**inner,
                            showUpdateFoundWithAppcastItem: item,
                            state: state,
                            reply: reply
                        ];
                    }
                }
            });
        }

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn show_ready_to_install(&self, reply: &DynBlock<dyn Fn(isize)>) {
            if channel() == Channel::Stable && ACTIVE_ITEM_NIGHTLY.with(Cell::get) {
                log::info!("update: canceling ready nightly install because channel is stable");
                ACTIVE_ITEM_NIGHTLY.with(|f| f.set(false));
                CANCEL_PREPARED.with(|c| c.set(false));
                reply.call((SPU_USER_UPDATE_CHOICE_SKIP,));
                return;
            }
            STANDARD_DRIVER.with(|d| {
                if let Some(inner) = d.borrow().as_ref() {
                    // SAFETY: forwards the call Sparkle made to us, with the
                    // same reply block, to the standard driver, which
                    // implements `-showReadyToInstallAndRelaunch:` and
                    // returns void.
                    unsafe {
                        let () = msg_send![&**inner, showReadyToInstallAndRelaunch: reply];
                    }
                }
            });
        }
    }
);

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
            Some(NSString::from_str(&feed()))
        }

        /// Sparkle only fetches and parses an appcast when no prepared
        /// `Autoupdate` installer was running (`resumeInstallingUpdate`
        /// skips appcast loading), so reaching this proves any disarm probe
        /// found no Nightly installer and termination need not wait for a
        /// Stable download to finish.
        #[unsafe(method(updater:didFinishLoadingAppcast:))]
        fn did_finish_loading_appcast(&self, _updater: &AnyObject, _appcast: &AnyObject) {
            if !CANCEL_PREPARED.with(Cell::get) {
                finish_disarming();
            }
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
            if item_allowed(item) {
                return Bool::YES;
            }
            let version = display_version(item);
            log::info!(
                "update: declining {version} because channel is {}",
                channel().as_str()
            );
            if !error.is_null() {
                let domain = NSString::from_str("com.fanzzzd.AgentScreen.update");
                let message =
                    NSString::from_str("Skipped a Nightly build after switching to Stable.");
                // SAFETY: `NSLocalizedDescriptionKey` is a Foundation constant
                // string, valid for the process; `error` is non-null (checked)
                // and is Sparkle's NSError out-parameter, which this callback
                // may write once.
                unsafe {
                    let info: Retained<NSDictionary<NSString, AnyObject>> =
                        NSDictionary::from_slices(
                            &[NSLocalizedDescriptionKey],
                            &[&*message as &AnyObject],
                        );
                    let err = NSError::errorWithDomain_code_userInfo(&domain, 1, Some(&info));
                    *error = Retained::autorelease_ptr(err);
                }
            }
            Bool::NO
        }

        /// Sparkle downloaded an update and would install it when the app
        /// quits: Agent Screen takes the install, to run it once no Agent
        /// Display is open. If the user left Nightly while a download was
        /// already in flight, refuse to queue it, hold termination, and
        /// cancel Sparkle's prepared `Autoupdate` installer as soon as this
        /// driver finishes aborting.
        #[unsafe(method(updater:willInstallUpdateOnQuit:immediateInstallationBlock:))]
        fn will_install_on_quit(
            &self,
            _updater: &AnyObject,
            item: &AnyObject,
            install: &DynBlock<dyn Fn()>,
        ) -> Bool {
            if !item_allowed(item) {
                let version = display_version(item);
                log::info!(
                    "update: rejecting downloaded {version} because channel is {}",
                    channel().as_str()
                );
                DISARMING_NIGHTLY.store(true, Ordering::Release);
                CANCEL_PREPARED.with(|c| c.set(true));
                // Sparkle skips `didFinishUpdateCycleForUpdateCheck` when it
                // starts a follow-up check immediately; schedule a fallback
                // tick so the cancellation probe always runs.
                native::main_async(|| {
                    if CANCEL_PREPARED.with(|c| c.replace(false)) {
                        check_in_background();
                    }
                });
                return Bool::NO;
            }
            ready(display_version(item), sparkle_install(install));
            Bool::YES
        }

        /// When an automatic cycle finishes after rejecting a disallowed
        /// download, immediately start the background probe so Sparkle
        /// resumes the prepared installer into `UserDriver`, which cancels
        /// it. When that cancellation cycle finishes, release any held quit.
        #[unsafe(method(updater:didFinishUpdateCycleForUpdateCheck:error:))]
        fn did_finish_cycle(
            &self,
            _updater: &AnyObject,
            _update_check: isize,
            _error: Option<&NSError>,
        ) {
            if CANCEL_PREPARED.with(|c| c.replace(false)) {
                check_in_background();
                return;
            }
            finish_disarming();
        }

        /// The user chose Install and Relaunch in Sparkle's own window.
        /// While agents use displays, the ready card warns first.
        #[unsafe(method(updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:))]
        fn postpone_relaunch(
            &self,
            _updater: &AnyObject,
            item: &AnyObject,
            install: &DynBlock<dyn Fn()>,
        ) -> Bool {
            if !item_allowed(item) {
                let version = display_version(item);
                log::info!(
                    "update: ignoring relaunch for {version} because channel is {}",
                    channel().as_str()
                );
                return Bool::YES;
            }
            if AGENTS_USING.load(Ordering::Relaxed) == 0 {
                return Bool::NO;
            }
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
        log::info!(
            "update: ignoring {version} because channel is {}",
            active.as_str()
        );
        return;
    }
    log::info!("update: {version} is downloaded and waits to be installed");
    PENDING.with(|p| *p.borrow_mut() = Some((version, install)));
    native::send(Native::UpdateReady);
}

/// A made-up downloaded update for scripts, as Sparkle hands one over.
/// Its install only counts (`debug_installs`); nothing restarts.
pub(crate) fn debug_ready(version: String) {
    ready(
        version,
        Box::new(|| {
            DEBUG_INSTALLS.fetch_add(1, Ordering::Relaxed);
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

fn item_is_nightly(item: &AnyObject) -> bool {
    agent_screen_model::update::is_nightly_version(&display_version(item))
        || agent_screen_model::update::is_nightly_version(&bundle_version(item))
}

fn item_allowed(item: &AnyObject) -> bool {
    let active = channel();
    agent_screen_model::update::channel_allows(active, &display_version(item))
        && agent_screen_model::update::channel_allows(active, &bundle_version(item))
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

/// The update channel the user picked in Settings, Stable without one.
pub(crate) fn channel() -> Channel {
    let mut cached = CHANNEL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *cached.get_or_insert_with(load_channel)
}

/// Settings' Stable or Nightly: kept in the `update-channel` record,
/// and read by Sparkle's next check. Switching to Nightly checks at once,
/// so the latest nightly downloads without waiting hours. Switching back to
/// Stable drops any pending Nightly install block so the idle timer or
/// Restart to Update never installs a Nightly after leaving the channel.
/// False when `channel` was already the one.
pub(crate) fn set_channel(channel: Channel) -> bool {
    {
        let mut cached = CHANNEL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cached.get_or_insert_with(load_channel) == channel {
            return false;
        }
        *cached = Some(channel);
    }
    save_channel(channel);
    log::info!("update: channel is {}, feed {}", channel.as_str(), feed());
    if channel == Channel::Stable {
        let dropped = PENDING.with(|p| {
            let mut slot = p.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|(v, _)| agent_screen_model::update::is_nightly_version(v))
            {
                slot.take().map(|(v, _)| v)
            } else {
                None
            }
        });
        if let Some(version) = dropped {
            log::info!("update: dropped pending nightly {version} after switching to stable");
            native::send(Native::UpdateReady);
        }
        // Abort any in-flight Nightly download (via old SPUUpdater dealloc)
        // and immediately probe on a fresh SPUUpdater so any already-prepared
        // Nightly `Autoupdate` installer is resumed into `UserDriver` and
        // canceled with `SPUUserUpdateChoiceSkip` before the app can quit.
        if available() {
            restart_updater();
        }
    } else if channel == Channel::Nightly {
        clear_skipped_version();
        check_in_background();
    }
    true
}

/// The channel in the instance's store (ADR 0035), as Autonomy Mode keeps
/// its setting: the e2e instance never writes the user's. A value this
/// version doesn't know reads as Stable.
fn load_channel() -> Channel {
    crate::state::store().get::<Channel>().unwrap_or_default()
}

fn save_channel(channel: Channel) {
    if !crate::state::store().put(&channel) {
        log::warn!("update: couldn't save the channel");
    }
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
        // SAFETY: loads Sparkle from this app's own signed Frameworks folder,
        // on the main thread; its initialisers have no preconditions of ours.
        if !unsafe { bundle.load() } {
            log::warn!("update: couldn't load {path}");
            return;
        }
    }
    if start_updater() {
        check_in_background();
    }
}

/// Drop the current `SPUUpdater` (whose `dealloc` aborts any in-flight fetch
/// or download driver) and start a fresh one, then probe in the background so
/// any already-prepared `Autoupdate` installer is resumed and canceled.
fn restart_updater() {
    CANCEL_PREPARED.with(|c| c.set(false));
    ACTIVE_ITEM_NIGHTLY.with(|f| f.set(false));
    UPDATER.with(|u| *u.borrow_mut() = None);
    USER_DRIVER.with(|u| *u.borrow_mut() = None);
    STANDARD_DRIVER.with(|d| *d.borrow_mut() = None);
    DELEGATE.with(|d| *d.borrow_mut() = None);
    if start_updater() {
        // Set after `start_updater()` so its initial configuration check
        // doesn't clear the flag before `check_in_background()` probes
        // `SPUProbeInstallStatus`.
        DISARMING_NIGHTLY.store(true, Ordering::Release);
        check_in_background();
    } else {
        finish_disarming();
    }
}

/// True while a prepared Nightly `Autoupdate` installer is still being
/// canceled after leaving the Nightly channel.
pub(crate) fn disarming() -> bool {
    DISARMING_NIGHTLY.load(Ordering::Acquire)
}

/// Run `done` on the main thread once any in-progress Nightly installer
/// cancellation finishes, or immediately if none is active. Caps the wait at
/// 3 seconds so quitting can never hang.
pub(crate) fn when_disarmed(done: impl FnOnce() + 'static) {
    if !disarming() {
        done();
        return;
    }
    ON_DISARMED.with(|slot| *slot.borrow_mut() = Some(Box::new(done)));
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        native::main_runloop(finish_disarming);
    });
}

fn finish_disarming() {
    if DISARMING_NIGHTLY.swap(false, Ordering::AcqRel)
        && let Some(done) = ON_DISARMED.with(|slot| slot.borrow_mut().take())
    {
        done();
    }
}

fn start_updater() -> bool {
    let Some(updater_class) = AnyClass::get(c"SPUUpdater") else {
        log::warn!("update: Sparkle has no SPUUpdater");
        return false;
    };
    let Some(driver_class) = AnyClass::get(c"SPUStandardUserDriver") else {
        log::warn!("update: Sparkle has no SPUStandardUserDriver");
        return false;
    };
    let host = NSBundle::mainBundle();
    // SAFETY: `+alloc` gives an uninitialised SPUStandardUserDriver, which
    // `-initWithHostBundle:delegate:` consumes with an NSBundle and a nil
    // delegate and returns initialised, or nil.
    let standard: Option<Retained<AnyObject>> = unsafe {
        let allocated: Allocated<AnyObject> = msg_send![driver_class, alloc];
        msg_send![
            allocated,
            initWithHostBundle: &*host,
            delegate: std::ptr::null::<AnyObject>()
        ]
    };
    let Some(standard) = standard else {
        return false;
    };
    // SAFETY: `UserDriver` is defined in this file and inherits `NSObject`,
    // whose `-init` takes no arguments.
    let user_driver: Retained<UserDriver> = unsafe { msg_send![UserDriver::alloc(), init] };
    // SAFETY: as for `UserDriver`, with `Delegate`.
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    // Store the standard driver before initializing SPUUpdater so any
    // forwarded protocol checks during init see it.
    STANDARD_DRIVER.with(|d| *d.borrow_mut() = Some(standard));
    // SAFETY: `+alloc` gives an uninitialised SPUUpdater, which
    // `-initWithHostBundle:applicationBundle:userDriver:delegate:` consumes with
    // two NSBundles, an SPUUserDriver and an SPUUpdaterDelegate object, and
    // returns initialised, or nil.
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
        STANDARD_DRIVER.with(|d| *d.borrow_mut() = None);
        return false;
    };
    // SAFETY: `-startUpdater:` takes an optional NSError** (null here) and
    // returns BOOL.
    let started: Bool =
        unsafe { msg_send![&*updater, startUpdater: std::ptr::null_mut::<*mut NSError>()] };
    if !started.as_bool() {
        log::warn!("update: Sparkle failed to start");
        STANDARD_DRIVER.with(|d| *d.borrow_mut() = None);
        return false;
    }
    log::info!(
        "update: Sparkle started, channel {}, feed {}",
        channel().as_str(),
        feed()
    );
    // Every few hours while the app runs, and once now: a Mac that sleeps
    // through the scheduled check still hears of a release at launch.
    let every =
        f64::from(u32::try_from(agent_screen_model::update::CHECK_EVERY_SECS).unwrap_or(u32::MAX));
    // SAFETY: `-setUpdateCheckInterval:` takes an NSTimeInterval (double) and
    // returns void.
    let () = unsafe { msg_send![&*updater, setUpdateCheckInterval: every] };
    UPDATER.with(|u| *u.borrow_mut() = Some(updater));
    USER_DRIVER.with(|u| *u.borrow_mut() = Some(user_driver));
    DELEGATE.with(|d| *d.borrow_mut() = Some(delegate));
    true
}

/// Clear Sparkle's skipped version marker when opting back into Nightly so a
/// Nightly previously canceled on leaving the channel can be offered again.
fn clear_skipped_version() {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.removeObjectForKey(&NSString::from_str("SUSkippedVersion"));
}

/// Whether this build updates itself.
pub(crate) fn available() -> bool {
    UPDATER.with(|u| u.borrow().is_some())
}

/// Check now, with Sparkle's window: Check for Updates… in the menu.
pub(crate) fn check() {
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
            // SAFETY: `-checkForUpdatesInBackground` takes no arguments and
            // returns void.
            let () = unsafe { msg_send![&**updater, checkForUpdatesInBackground] };
        }
    });
}

/// The version of the update waiting to be installed.
pub(crate) fn pending() -> Option<String> {
    PENDING.with(|p| p.borrow().as_ref().map(|(v, _)| v.clone()))
}

/// Install the waiting update and restart Agent Screen. Ends every Agent
/// Display.
pub(crate) fn install() {
    let pending = PENDING.with(|p| p.borrow_mut().take());
    if let Some((version, block)) = pending {
        let active = channel();
        if !agent_screen_model::update::channel_allows(active, &version) {
            log::info!(
                "update: dropping pending {version} because channel is {}",
                active.as_str()
            );
            native::send(Native::UpdateReady);
            return;
        }
        log::info!("update: installing and restarting");
        block();
    }
}

pub(crate) fn set_agents_using(count: usize) {
    if AGENTS_USING.swap(count, Ordering::Relaxed) != count {
        log::debug!("update: agents use {count} Agent Displays");
    }
}

/// The count Install and Relaunch reads, for scripts.
pub(crate) fn agents_using() -> usize {
    AGENTS_USING.load(Ordering::Relaxed)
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
        log::warn!("update: couldn't save the version told");
    }
}
