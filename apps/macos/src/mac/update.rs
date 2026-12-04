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
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSBundle, NSDictionary, NSError, NSLocalizedDescriptionKey, NSString};
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    static CONTROLLER: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// A downloaded update waiting to be installed.
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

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
                    *error = Retained::autorelease_return(err);
                }
            }
            Bool::NO
        }

        /// Sparkle downloaded an update and would install it when the app
        /// quits: Agent Screen takes the install, to run it once no Agent
        /// Display is open. If the user left Nightly while a download was
        /// already in flight, refuse to queue it for automatic install.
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
                    "update: ignoring downloaded {version} because channel is {}",
                    channel().as_str()
                );
                return Bool::NO;
            }
            ready(display_version(item), sparkle_install(install));
            Bool::YES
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
        reset_update_cycle();
    } else if channel == Channel::Nightly {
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
    let Some(class) = AnyClass::get(c"SPUStandardUpdaterController") else {
        log::warn!("update: Sparkle has no SPUStandardUpdaterController");
        return;
    };
    let delegate: Retained<Delegate> = unsafe { msg_send![Delegate::alloc(), init] };
    let controller: Option<Retained<AnyObject>> = unsafe {
        let allocated: Allocated<AnyObject> = msg_send![class, alloc];
        msg_send![
            allocated,
            initWithStartingUpdater: true,
            updaterDelegate: &*delegate,
            userDriverDelegate: std::ptr::null::<AnyObject>()
        ]
    };
    let Some(controller) = controller else {
        return;
    };
    log::info!(
        "update: Sparkle started, channel {}, feed {}",
        channel().as_str(),
        feed()
    );
    // Every few hours while the app runs, and once now: a Mac that sleeps
    // through the scheduled check still hears of a release at launch.
    let updater: Retained<AnyObject> = unsafe { msg_send![&*controller, updater] };
    let every = agent_screen_model::update::CHECK_EVERY_SECS as f64;
    let _: () = unsafe { msg_send![&*updater, setUpdateCheckInterval: every] };
    CONTROLLER.with(|c| *c.borrow_mut() = Some(controller));
    DELEGATE.with(|d| *d.borrow_mut() = Some(delegate));
    check_in_background();
}

/// Whether this build updates itself.
pub fn available() -> bool {
    CONTROLLER.with(|c| c.borrow().is_some())
}

/// Check now, with Sparkle's window: Check for Updates… in the menu.
pub fn check() {
    CONTROLLER.with(|c| {
        if let Some(controller) = c.borrow().as_ref() {
            let _: () =
                unsafe { msg_send![&**controller, checkForUpdates: std::ptr::null::<AnyObject>()] };
        }
    });
}

/// Check now without a window, as the scheduled check does: at launch,
/// and for scripts.
pub fn check_in_background() {
    CONTROLLER.with(|c| {
        if let Some(controller) = c.borrow().as_ref() {
            let updater: Retained<AnyObject> = unsafe { msg_send![&**controller, updater] };
            let _: () = unsafe { msg_send![&*updater, checkForUpdatesInBackground] };
        }
    });
}

/// Re-schedule Sparkle's update cycle after switching feeds.
fn reset_update_cycle() {
    CONTROLLER.with(|c| {
        if let Some(controller) = c.borrow().as_ref() {
            let updater: Retained<AnyObject> = unsafe { msg_send![&**controller, updater] };
            let _: () = unsafe { msg_send![&*updater, resetUpdateCycle] };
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
