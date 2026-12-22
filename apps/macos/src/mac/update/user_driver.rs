//! Sparkle's standard windows, with the answers Agent Screen gives in the
//! user's place while it moves on to a newer version.

use super::{item_allowed, item_is_nightly, refresh};
use agent_screen_model::update::{Channel, Found};
use block2::DynBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, Sel};
use objc2::{AnyThread, define_class, msg_send, sel};
use objc2_foundation::NSError;
use std::cell::{Cell, RefCell};

/// `SPUUserUpdateChoice` in Sparkle's `SPUUserUpdateState.h`. In reply to an
/// update that is staged, Skip has `Autoupdate` exit without installing.
/// Dismiss would leave it to install on quit.
const CHOICE_SKIP: isize = 0;
const CHOICE_INSTALL: isize = 1;
const CHOICE_DISMISS: isize = 2;

thread_local! {
    static STANDARD: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    /// Whether the update Sparkle last found is a Nightly.
    static FOUND_NIGHTLY: Cell<bool> = const { Cell::new(false) };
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
            FOUND_NIGHTLY.set(item_is_nightly(item));
            if answered(item_allowed(item), reply) {
                return;
            }
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us with the same arguments, to the standard driver that
                // implements `-showUpdateFoundWithAppcastItem:state:reply:` and returns void.
                unsafe {
                    let () = msg_send![
                        inner,
                        showUpdateFoundWithAppcastItem: item,
                        state: state,
                        reply: reply
                    ];
                }
            });
        }

        #[unsafe(method(showReadyToInstallAndRelaunch:))]
        fn show_ready_to_install(&self, reply: &DynBlock<dyn Fn(isize)>) {
            super::FETCH.lock().launched(super::fetch::now());
            let allowed = super::channel() == Channel::Nightly || !FOUND_NIGHTLY.get();
            if answered(allowed, reply) {
                return;
            }
            standard(|inner| {
                // SAFETY: forwards the call Sparkle made to us, with the same reply block, to the standard driver,
                // which implements `-showReadyToInstallAndRelaunch:` and returns void.
                unsafe {
                    let () = msg_send![inner, showReadyToInstallAndRelaunch: reply];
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
