//! Sparkle's standard windows, with the answers Agent Screen gives in the
//! user's place while it moves on to a newer version.

use super::{FETCH, channel, channel_version, item_allowed, next_turn, refresh};
use agent_screen_model::update::{Found, channel_allows};
use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, Sel};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_foundation::NSError;
use std::cell::{Cell, RefCell};

/// `SPUUserUpdateChoice` in Sparkle's `SPUUserUpdateState.h`. In reply to an
/// update that is staged, Skip has `Autoupdate` exit without installing.
/// Dismiss would leave it to install on quit.
pub(super) const CHOICE_SKIP: isize = 0;
pub(super) const CHOICE_INSTALL: isize = 1;
pub(super) const CHOICE_DISMISS: isize = 2;
/// `SPUUserUpdateStageInstalling` in the same header.
const STAGE_INSTALLING: isize = 2;

thread_local! {
    /// The question `OFFER` is about.
    static ASKED: Cell<u64> = const { Cell::new(0) };
    static STANDARD: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    /// The version Sparkle last found.
    static FOUND: RefCell<String> = const { RefCell::new(String::new()) };
    /// What the user is being asked in Sparkle's window.
    static OFFER: RefCell<Option<Offer>> = const { RefCell::new(None) };
}

/// An update in Sparkle's window that the user hasn't answered.
struct Offer {
    version: String,
    /// Downloaded, with an installer that waits.
    staged: bool,
    reply: RcBlock<dyn Fn(isize)>,
}

impl Offer {
    fn allowed(&self) -> bool {
        channel_allows(channel(), &self.version)
    }

    /// Pass the user's `choice` on, as far as it still holds: the channel may
    /// have changed since the window opened, or a quit begun.
    fn answer(self, choice: isize) {
        let choice = match refresh(|r| r.found(self.allowed())) {
            Found::Cancel => CHOICE_SKIP,
            Found::Dismiss if choice == CHOICE_INSTALL => CHOICE_DISMISS,
            _ => choice,
        };
        if choice == CHOICE_INSTALL && !self.staged {
            // Sparkle starts the download in a later turn of the main queue.
            FETCH.lock().downloads(self.version);
        }
        self.reply.call((choice,));
    }
}

/// Keep `reply` for the user's answer. The block to give Sparkle's window in
/// its place answers once, and only the update asked about last.
pub(super) fn ask(
    version: String,
    staged: bool,
    reply: RcBlock<dyn Fn(isize)>,
) -> RcBlock<dyn Fn(isize)> {
    let turn = next_turn();
    ASKED.set(turn);
    OFFER.replace(Some(Offer {
        version,
        staged,
        reply,
    }));
    RcBlock::new(move |choice| {
        if ASKED.get() == turn
            && let Some(offer) = OFFER.take()
        {
            offer.answer(choice);
        }
    })
}

/// Answer an open window for the user when the channel refuses its update.
/// Sparkle then closes it.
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
}

/// The `SPUStandardUserDriver` that shows what Agent Screen doesn't answer.
pub(super) fn set_standard(driver: Option<Retained<AnyObject>>) {
    STANDARD.with(|d| *d.borrow_mut() = driver);
}

/// Call the standard driver, outside the borrow: it may call back.
fn standard<R>(f: impl FnOnce(&AnyObject) -> R) -> Option<R> {
    let driver = STANDARD.with(|d| d.borrow().clone());
    driver.map(|driver| f(&driver))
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
        Found::Install => reply.call((CHOICE_INSTALL,)),
    }
    true
}

define_class!(
    /// Passes every call it doesn't implement on to `SPUStandardUserDriver`.
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "AgentScreenUserDriver"]
    pub(super) struct UserDriver;

    unsafe impl NSObjectProtocol for UserDriver {}

    impl UserDriver {
        #[unsafe(method(respondsToSelector:))]
        fn responds_to_selector(&self, sel: Sel) -> Bool {
            if sel == sel!(showUpdateFoundWithAppcastItem:state:reply:)
                || sel == sel!(showReadyToInstallAndRelaunch:)
                || sel == sel!(showUserInitiatedUpdateCheckWithCancellation:)
                || sel == sel!(showDownloadInitiatedWithCancellation:)
                || sel == sel!(showUpdaterError:acknowledgement:)
                || sel == sel!(forwardingTargetForSelector:)
                || sel == sel!(conformsToProtocol:)
            {
                return Bool::YES;
            }
            standard(|inner| {
                // SAFETY: `-respondsToSelector:` takes a SEL and returns BOOL; `inner` is Sparkle's live driver.
                unsafe { msg_send![inner, respondsToSelector: sel] }
            })
            .unwrap_or(Bool::NO)
        }

        #[unsafe(method(conformsToProtocol:))]
        fn conforms_to_protocol(&self, protocol: &AnyObject) -> Bool {
            standard(|inner| {
                // SAFETY: `-conformsToProtocol:` takes a Protocol object and returns BOOL; `inner` is Sparkle's live driver.
                unsafe { msg_send![inner, conformsToProtocol: protocol] }
            })
            .unwrap_or(Bool::NO)
        }

        #[unsafe(method(forwardingTargetForSelector:))]
        fn forwarding_target(&self, _sel: Sel) -> *mut AnyObject {
            STANDARD.with(|d| {
                d.borrow().as_ref().map_or(std::ptr::null_mut(), |inner| {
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
            let version = channel_version(item);
            FOUND.replace(version.clone());
            if answered(item_allowed(item), reply) {
                return;
            }
            // SAFETY: `-stage` of `SPUUserUpdateState` takes no arguments and returns an NSInteger enum.
            let stage: isize = unsafe { msg_send![state, stage] };
            let reply = ask(version, stage == STAGE_INSTALLING, reply.copy());
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us, with a reply block of the same type, to the standard driver that
                // implements `-showUpdateFoundWithAppcastItem:state:reply:` and returns void.
                unsafe {
                    let () = msg_send![
                        inner,
                        showUpdateFoundWithAppcastItem: item,
                        state: state,
                        reply: &*reply
                    ];
                }
            });
        }

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn show_ready_to_install(&self, reply: &DynBlock<dyn Fn(isize)>) {
            let version = FOUND.with_borrow(String::clone);
            if answered(channel_allows(channel(), &version), reply) {
                return;
            }
            let reply = ask(version, true, reply.copy());
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us, with a reply block of the same type, to the standard driver,
                // which implements `-showReadyToInstallAndRelaunch:` and returns void.
                unsafe {
                    let () = msg_send![inner, showReadyToInstallAndRelaunch: &*reply];
                }
            });
        }

        /// The standard driver closes its Checking… window when it shows
        /// the update found, which `answered` keeps from it.
        #[unsafe(method(showUserInitiatedUpdateCheckWithCancellation:))]
        fn show_checking(&self, cancel: &DynBlock<dyn Fn()>) {
            if refresh(|r| r.user_waits()) {
                return;
            }
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us, with the same block, to the standard driver, which
                // implements `-showUserInitiatedUpdateCheckWithCancellation:` and returns void.
                unsafe {
                    let () = msg_send![inner, showUserInitiatedUpdateCheckWithCancellation: cancel];
                }
            });
        }

        /// The standard driver comes forward with the window it shows first
        /// after the user asked, and this is the first here.
        #[unsafe(method(showDownloadInitiatedWithCancellation:))]
        fn show_download(&self, cancel: &DynBlock<dyn Fn()>) {
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us, with the same block, to the standard driver, which
                // implements `-showDownloadInitiatedWithCancellation:` and returns void.
                unsafe {
                    let () = msg_send![inner, showDownloadInitiatedWithCancellation: cancel];
                }
                if refresh(|r| r.user_waits()) {
                    // SAFETY: `-showUpdateInFocus` takes no arguments and returns void.
                    unsafe {
                        let () = msg_send![inner, showUpdateInFocus];
                    }
                }
            });
        }

        #[unsafe(method(showUpdaterError:acknowledgement:))]
        fn show_error(&self, error: &NSError, acknowledge: &DynBlock<dyn Fn()>) {
            if refresh(|r| r.hides_errors()) {
                acknowledge.call(());
                return;
            }
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us with the same arguments, to the standard driver, which
                // implements `-showUpdaterError:acknowledgement:` and returns void.
                unsafe {
                    let () = msg_send![inner, showUpdaterError: error, acknowledgement: acknowledge];
                }
            });
        }
    }
);
