//! Sparkle's user interface, which Agent Screen shows on the Update card
//! itself (`follow`). Sparkle's own windows are ordinary windows of an app
//! that is never in front and has no Dock icon: any window can cover them, and
//! nothing leads back to one. An update that waits in such a window is also
//! unknown to the menu, the card and the install watch.

use super::follow::{self, set_cancel, shows};
use super::{FETCH, channel, channel_version, disarming, item_allowed, ready, refresh};
use agent_screen_model::update::{Follow, Found, Stage, channel_allows};
use block2::{DynBlock, RcBlock};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::NSError;
use std::cell::RefCell;

/// `SPUUserUpdateChoice` in Sparkle's `SPUUserUpdateState.h`. In reply to an
/// update that is staged, Skip has `Autoupdate` exit without installing.
/// Dismiss would leave it to install on quit.
pub(super) const CHOICE_SKIP: isize = 0;
pub(super) const CHOICE_INSTALL: isize = 1;
pub(super) const CHOICE_DISMISS: isize = 2;
/// `SPUUserUpdateStageNotDownloaded` and `SPUUserUpdateStageInstalling` in
/// the same header.
const STAGE_NOT_DOWNLOADED: isize = 0;
const STAGE_INSTALLING: isize = 2;

thread_local! {
    /// The version Sparkle last found.
    static FOUND: RefCell<String> = const { RefCell::new(String::new()) };
    /// What the card asks the user.
    static OFFER: RefCell<Option<Offer>> = const { RefCell::new(None) };
}

/// An update the user hasn't answered.
struct Offer {
    version: String,
    downloaded: bool,
    reply: RcBlock<dyn Fn(isize)>,
}

impl Offer {
    fn allowed(&self) -> bool {
        channel_allows(channel(), &self.version)
    }

    /// Pass the user's `choice` on, as far as it still holds: the channel may
    /// have changed since the card asked, or a quit begun.
    fn answer(self, choice: isize) {
        let choice = match refresh(|r| r.found(self.allowed())) {
            Found::Cancel => CHOICE_SKIP,
            Found::Dismiss if choice == CHOICE_INSTALL => CHOICE_DISMISS,
            _ => choice,
        };
        if choice == CHOICE_INSTALL {
            follow::change(|follow| follow.downloads(self.version.clone()));
            if !self.downloaded {
                // Sparkle starts the download in a later turn of the main queue.
                FETCH.lock().downloads(self.version);
            }
        } else {
            follow::change(Follow::ends);
        }
        self.reply.call((choice,));
    }
}

/// Ask the user on the card about `version`, and keep `reply` for the answer.
pub(super) fn ask(version: String, downloaded: bool, reply: RcBlock<dyn Fn(isize)>) {
    OFFER.replace(Some(Offer {
        version: version.clone(),
        downloaded,
        reply,
    }));
    shows(Stage::Available { version });
}

/// The user's answer to the update the card asks about. False when it asks
/// about none any more.
pub(super) fn answer_offer(choice: isize) -> bool {
    let offer = OFFER.take();
    let asked = offer.is_some();
    if let Some(offer) = offer {
        offer.answer(choice);
    }
    asked
}

/// Answer an open question for the user when the channel refuses its update.
pub(super) fn drop_refused_offer() {
    let offer = OFFER.with_borrow_mut(|offer| offer.take_if(|offer| !offer.allowed()));
    if let Some(offer) = offer {
        tracing::info!("update: withdrawing the offer of {}", offer.version);
        offer.answer(CHOICE_DISMISS);
    }
}

/// Sparkle's session is over, and with it what it asked.
pub(super) fn forget_offer() {
    OFFER.take();
    set_cancel(None);
}

/// Hold an update that is downloaded and staged, as one Sparkle got by
/// itself: `reply` installs it, or cancels it when the refresh is disarming.
fn hold(version: String, reply: &DynBlock<dyn Fn(isize)>) {
    let reply = reply.copy();
    ready(
        version,
        Box::new(move || {
            let choice = if disarming() {
                CHOICE_SKIP
            } else {
                CHOICE_INSTALL
            };
            reply.call((choice,));
        }),
    );
}

/// Answer an update in the user's place. False: the user answers.
fn answered(allowed: bool, reply: &DynBlock<dyn Fn(isize)>) -> bool {
    match refresh(|r| r.found(allowed)) {
        Found::Show => return false,
        Found::Cancel => {
            tracing::info!("update: canceling the staged installer");
            reply.call((CHOICE_SKIP,));
        }
        Found::Dismiss => reply.call((CHOICE_DISMISS,)),
        Found::Install => {
            let version = FOUND.with_borrow(String::clone);
            follow::change(|follow| follow.restarts(version));
            reply.call((CHOICE_INSTALL,));
        }
    }
    true
}

define_class!(
    /// Sparkle's `SPUUserDriver`. It leaves out
    /// `showUpdatePermissionRequest:reply:`, which Sparkle calls only without
    /// `SUEnableAutomaticChecks` in Info.plist.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "AgentScreenUserDriver"]
    pub(super) struct UserDriver;

    unsafe impl NSObjectProtocol for UserDriver {}

    impl UserDriver {
        #[unsafe(method(showUserInitiatedUpdateCheckWithCancellation:))]
        fn show_checking(&self, cancel: &DynBlock<dyn Fn()>) {
            set_cancel(Some(cancel));
            // After Restart to Update the card says that already.
            if !refresh(|r| r.user_waits()) {
                shows(Stage::Checking);
            }
        }

        #[unsafe(method(showUpdateFoundWithAppcastItem:state:reply:))]
        fn show_update_found(
            &self,
            item: &AnyObject,
            state: &AnyObject,
            reply: &DynBlock<dyn Fn(isize)>,
        ) {
            set_cancel(None);
            let version = channel_version(item);
            FOUND.replace(version.clone());
            if answered(item_allowed(item), reply) {
                return;
            }
            // SAFETY: `-stage` of `SPUUserUpdateState` takes no arguments and returns an NSInteger enum.
            let stage: isize = unsafe { msg_send![state, stage] };
            if stage == STAGE_INSTALLING {
                hold(version, reply);
            } else {
                ask(version, stage != STAGE_NOT_DOWNLOADED, reply.copy());
            }
        }

        /// The delegate declines release notes, which the card links to.
        #[unsafe(method(showUpdateReleaseNotesWithDownloadData:))]
        fn show_release_notes(&self, _data: &AnyObject) {}

        #[unsafe(method(showUpdateReleaseNotesFailedToDownloadWithError:))]
        fn show_no_release_notes(&self, _error: &NSError) {}

        #[unsafe(method(showUpdateNotFoundWithError:acknowledgement:))]
        fn show_not_found(&self, _error: &NSError, acknowledge: &DynBlock<dyn Fn()>) {
            if !refresh(|r| r.hides_errors()) {
                shows(Stage::UpToDate);
            }
            acknowledge.call(());
        }

        #[unsafe(method(showUpdaterError:acknowledgement:))]
        fn show_error(&self, error: &NSError, acknowledge: &DynBlock<dyn Fn()>) {
            if !refresh(|r| r.hides_errors()) {
                let why = error.localizedDescription().to_string();
                tracing::warn!("update: Sparkle failed: {why}");
                shows(Stage::Failed { why });
            }
            acknowledge.call(());
        }

        #[unsafe(method(showDownloadInitiatedWithCancellation:))]
        fn show_download(&self, cancel: &DynBlock<dyn Fn()>) {
            set_cancel(Some(cancel));
        }

        #[unsafe(method(showDownloadDidReceiveExpectedContentLength:))]
        fn show_download_length(&self, bytes: u64) {
            follow::change(|follow| follow.expects(bytes));
        }

        #[unsafe(method(showDownloadDidReceiveDataOfLength:))]
        fn show_download_progress(&self, bytes: u64) {
            follow::receives(bytes);
        }

        #[unsafe(method(showDownloadDidStartExtractingUpdate))]
        fn show_extracting(&self) {
            set_cancel(None);
        }

        #[unsafe(method(showExtractionReceivedProgress:))]
        fn show_extraction_progress(&self, _progress: f64) {}

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn show_ready_to_install(&self, reply: &DynBlock<dyn Fn(isize)>) {
            let version = FOUND.with_borrow(String::clone);
            if !answered(channel_allows(channel(), &version), reply) {
                hold(version, reply);
            }
        }

        #[unsafe(method(showInstallingUpdateWithApplicationTerminated:retryTerminatingApplication:))]
        fn show_installing(&self, _terminated: Bool, _retry: &DynBlock<dyn Fn()>) {}

        #[unsafe(method(showUpdateInstalledAndRelaunched:acknowledgement:))]
        fn show_installed(&self, _relaunched: Bool, acknowledge: &DynBlock<dyn Fn()>) {
            acknowledge.call(());
        }

        /// The card's stages end with Sparkle's cycle (`follow::session_over`).
        #[unsafe(method(dismissUpdateInstallation))]
        fn dismiss(&self) {}
    }
);
