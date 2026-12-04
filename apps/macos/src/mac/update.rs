//! Agent Screen updates itself through Sparkle (ADR 0012).
//!
//! Release builds carry Sparkle.framework. Sparkle checks the feed of the
//! user's channel (Stable: the latest GitHub release; Nightly: the rolling
//! `nightly` pre-release) at launch and every few hours
//! (`agent_screen_model::update::CHECK_EVERY_SECS`) and downloads a new
//! version in the background, checked against the EdDSA key in Info.plist.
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
use std::sync::atomic::{AtomicUsize, Ordering};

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
    /// flight so the next idle tick cancels Sparkle's prepared `Autoupdate`.
    static CANCEL_PREPARED: Cell<bool> = const { Cell::new(false) };
    /// Whether the update currently shown by Sparkle's UI driver is a Nightly.
    static ACTIVE_ITEM_NIGHTLY: Cell<bool> = const { Cell::new(false) };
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
                    .map_or(Bool::NO, |inner| unsafe { msg_send![&**inner, respondsToSelector: sel] })
            })
        }

        #[unsafe(method(conformsToProtocol:))]
        fn conforms_to_protocol(&self, protocol: &AnyObject) -> Bool {
            STANDARD_DRIVER.with(|d| {
                d.borrow()
                    .as_ref()
                    .map_or(Bool::NO, |inner| unsafe { msg_send![&**inner, conformsToProtocol: protocol] })
            })
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn forwarding_target(&self, _sel: Sel) -> *mut AnyObject {
            STANDARD_DRIVER.with(|d| {
                d.borrow()
                    .as_ref()
                    .map_or(std::ptr::null_mut(), |inner| {
                        Retained::as_ptr(inner) as *mut AnyObject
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
                reply.call((SPU_USER_UPDATE_CHOICE_SKIP,));
                return;
            }
            ACTIVE_ITEM_NIGHTLY.with(|f| f.set(item_is_nightly(item)));
            STANDARD_DRIVER.with(|d| {
                if let Some(inner) = d.borrow().as_ref() {
                    let _: () = unsafe {
                        msg_send![
                            &**inner,
                            showUpdateFoundWithAppcastItem: item,
                            state: state,
                            reply: reply
                        ]
                    };
                }
            });
        }

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn show_ready_to_install(&self, reply: &DynBlock<dyn Fn(isize)>) {
            if channel() == Channel::Stable && ACTIVE_ITEM_NIGHTLY.with(|f| f.get()) {
                log::info!("update: canceling ready nightly install because channel is stable");
                ACTIVE_ITEM_NIGHTLY.with(|f| f.set(false));
                reply.call((SPU_USER_UPDATE_CHOICE_SKIP,));
                return;
            }
            STANDARD_DRIVER.with(|d| {
                if let Some(inner) = d.borrow().as_ref() {
                    let _: () = unsafe {
                        msg_send![&**inner, showReadyToInstallAndRelaunch: reply]
                    };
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
        /// asks before every check, so a new channel holds from the next.
        #[unsafe(method_id(feedURLStringForUpdater:))]
        fn feed(&self, _updater: &AnyObject) -> Option<Retained<NSString>> {
            Some(NSString::from_str(&feed()))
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
        /// already in flight, refuse to queue it and schedule cancellation
        /// of Sparkle's prepared `Autoupdate` installer once this cycle ends.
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
                CANCEL_PREPARED.with(|c| c.set(true));
                return Bool::NO;
            }
            ready(display_version(item), sparkle_install(install));
            Bool::YES
        }

        /// When an automatic cycle finishes after rejecting a disallowed
        /// download, trigger a background probe so Sparkle resumes the
        /// prepared installer into `UserDriver`, which cancels it.
        #[unsafe(method(updater:didFinishUpdateCycleForUpdateCheck:error:))]
        fn did_finish_cycle(
            &self,
            _updater: &AnyObject,
            _update_check: isize,
            _error: Option<&NSError>,
        ) {
            if CANCEL_PREPARED.with(|c| c.replace(false)) {
                native::main_async(check_in_background);
            }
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
pub fn debug_ready(version: String) {
    ready(
        version,
        Box::new(|| {
            DEBUG_INSTALLS.fetch_add(1, Ordering::Relaxed);
        }),
    );
}

/// Installs of `debug_ready`'s updates so far.
pub fn debug_installs() -> usize {
    DEBUG_INSTALLS.load(Ordering::Relaxed)
}

fn display_version(item: &AnyObject) -> String {
    let version: Option<Retained<NSString>> = unsafe { msg_send![item, displayVersionString] };
    version.map(|v| v.to_string()).unwrap_or_default()
}

fn bundle_version(item: &AnyObject) -> String {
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

/// A feed for tests: AGENTSCREEN_UPDATE_FEED, honored only where the test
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
pub fn feed() -> String {
    test_feed().unwrap_or_else(|| channel().feed_url(agent_screen_model::update::REPO))
}

/// The update channel the user picked in Settings, Stable without one.
pub fn channel() -> Channel {
    let mut cached = CHANNEL.lock().unwrap_or_else(|e| e.into_inner());
    *cached.get_or_insert_with(load_channel)
}

/// Settings' Stable or Nightly: kept in `update-channel-<instance>.json`,
/// and read by Sparkle's next check. Switching to Nightly checks at once,
/// so the latest nightly downloads without waiting hours. Switching back to
/// Stable drops any pending Nightly install block so the idle timer or
/// Restart to Update never installs a Nightly after leaving the channel.
/// False when `channel` was already the one.
pub fn set_channel(channel: Channel) -> bool {
    {
        let mut cached = CHANNEL.lock().unwrap_or_else(|e| e.into_inner());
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

/// `update-channel-<instance>.json` in the state folder, as the park side
/// and Autonomy Mode keep theirs: the e2e instance never writes the
/// user's. It holds `{"channel": "stable"}` or `{"channel": "nightly"}`;
/// a value this version doesn't know reads as Stable.
fn channel_path() -> std::path::PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("update-channel-{instance}.json"))
}

fn load_channel() -> Channel {
    std::fs::read_to_string(channel_path())
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|v| v.get("channel")?.as_str().and_then(Channel::parse))
        .unwrap_or_default()
}

fn save_channel(channel: Channel) {
    let path = channel_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = serde_json::json!({ "channel": channel.as_str() }).to_string();
    if let Err(error) = std::fs::write(&path, text) {
        log::warn!("update: {}: {error}", path.display());
    }
}

/// Start Sparkle, when this build carries it. Only the user's own Agent
/// Screen updates itself; a test or development instance doesn't, unless
/// a script gives it a test feed.
pub fn start() {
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
        check_in_background();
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
    let user_driver: Retained<UserDriver> = unsafe { msg_send![UserDriver::alloc(), init] };
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    // Store the standard driver before initializing SPUUpdater so any
    // forwarded protocol checks during init see it.
    STANDARD_DRIVER.with(|d| *d.borrow_mut() = Some(standard));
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
    let every = agent_screen_model::update::CHECK_EVERY_SECS as f64;
    let _: () = unsafe { msg_send![&*updater, setUpdateCheckInterval: every] };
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
pub fn available() -> bool {
    UPDATER.with(|u| u.borrow().is_some())
}

/// Check now, with Sparkle's window: Check for Updates… in the menu.
pub fn check() {
    UPDATER.with(|u| {
        if let Some(updater) = u.borrow().as_ref() {
            let _: () = unsafe { msg_send![&**updater, checkForUpdates] };
        }
    });
}

/// Check now without a window, as the scheduled check does: at launch,
/// and for scripts.
pub fn check_in_background() {
    UPDATER.with(|u| {
        if let Some(updater) = u.borrow().as_ref() {
            let _: () = unsafe { msg_send![&**updater, checkForUpdatesInBackground] };
        }
    });
}

/// The version of the update waiting to be installed.
pub fn pending() -> Option<String> {
    PENDING.with(|p| p.borrow().as_ref().map(|(v, _)| v.clone()))
}

/// Install the waiting update and restart Agent Screen. Ends every Agent
/// Display.
pub fn install() {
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

pub fn set_agents_using(count: usize) {
    if AGENTS_USING.swap(count, Ordering::Relaxed) != count {
        log::debug!("update: agents use {count} Agent Displays");
    }
}

/// The count Install and Relaunch reads, for scripts.
pub fn agents_using() -> usize {
    AGENTS_USING.load(Ordering::Relaxed)
}

/// The last version the Update card told the user about, in
/// `update-<instance>.json` in the state folder, so the card shows once
/// per version across restarts and the e2e instance keeps its own.
fn told_path() -> std::path::PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("update-{instance}.json"))
}

pub fn load_told() -> Option<String> {
    let text = std::fs::read_to_string(told_path()).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value.get("told")?.as_str().map(str::to_string)
}

pub fn save_told(version: &str) {
    let path = told_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = serde_json::json!({ "told": version }).to_string();
    if let Err(error) = std::fs::write(&path, text) {
        log::warn!("update: {}: {error}", path.display());
    }
}
