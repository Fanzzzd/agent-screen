//! The update the user asked for, as the Update card shows it: Sparkle's
//! callbacks move it on, and the card's buttons answer Sparkle.

use super::{
    DISARM_RETRY, FETCH, NEXT_CHECK, after, available, check_with_sparkle, disarming, next_turn,
    pending, quitting, refresh, session_in_progress, user_driver,
};
use crate::i18n::t;
use crate::mac::native::{self, Native};
use agent_screen_model::update::{Follow, Stage};
use block2::{DynBlock, RcBlock};
use std::cell::{Cell, RefCell};

thread_local! {
    static FOLLOW: RefCell<Follow> = RefCell::new(Follow::default());
    /// Ends Sparkle's check or download that the user sees.
    static CANCEL: RefCell<Option<RcBlock<dyn Fn()>>> = const { RefCell::new(None) };
    /// The latest check that waits for Sparkle to be free, 0 for none.
    static WAITS: Cell<u64> = const { Cell::new(0) };
}

/// What the Update card shows of the update the user follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Followed {
    pub stage: Stage,
    /// Cancel ends it. A download that began by itself has no Cancel.
    pub cancels: bool,
}

/// Change what the user follows, and have the Shell show it.
pub(super) fn change<R>(f: impl FnOnce(&mut Follow) -> R) -> R {
    let answer = FOLLOW.with(|follow| f(&mut follow.borrow_mut()));
    native::send(Native::UpdateChanged);
    answer
}

pub(super) fn shows(stage: Stage) {
    change(|follow| follow.shows(stage));
}

/// `bytes` more arrived. The Shell hears of it only when the card changes.
pub(super) fn receives(bytes: u64) {
    if FOLLOW.with(|follow| follow.borrow_mut().receives(bytes)) {
        native::send(Native::UpdateChanged);
    }
}

pub(super) fn set_cancel(cancel: Option<&DynBlock<dyn Fn()>>) {
    CANCEL.replace(cancel.map(DynBlock::copy));
}

/// Sparkle's session is over with nothing to follow it, with the installer
/// of a cancelled update still `running` or not. A check that waits for
/// Sparkle to be free still answers the user.
pub(super) fn session_over(running: bool) {
    if WAITS.get() != 0 {
        return;
    }
    if running {
        let why = t(
            "The previous update is still being cancelled. Try again in a moment.",
            "上一个更新仍在取消，请稍后重试。",
        );
        change(|follow| follow.fails(why.into()));
    } else {
        change(Follow::ends);
    }
}

/// What the card shows, None while it is closed.
pub(crate) fn shown() -> Option<Followed> {
    let stage = FOLLOW.with_borrow(|follow| follow.shown().cloned())?;
    let cancels = match stage {
        Stage::Checking => true,
        Stage::Downloading { .. } => CANCEL.with_borrow(Option::is_some),
        _ => false,
    };
    Some(Followed { stage, cancels })
}

/// Whether the card still shows the step it had `painted`. A click that
/// comes after Sparkle moved it on is for buttons that are gone.
pub(crate) fn still_shows(painted: Option<&Stage>) -> bool {
    FOLLOW.with_borrow(|follow| follow.shown().map(Stage::as_str) == painted.map(Stage::as_str))
}

/// What the user follows, also while the card is closed.
pub(crate) fn stage() -> Option<Stage> {
    FOLLOW.with_borrow(|follow| follow.stage().cloned())
}

/// Check for Updates…: the Update card shows the check, or what is under
/// way, and stays until the user closes it.
pub(crate) fn check() {
    if quitting() {
        return;
    }
    if pending().is_some() {
        native::send(Native::UpdateReady { followed: true });
        return;
    }
    if !change(Follow::asks) {
        return;
    }
    let downloading = FETCH.lock().downloading().map(str::to_string);
    if let Some(version) = downloading {
        change(|follow| follow.downloads(version));
    }
    check_once_free();
}

/// Sparkle ignores a check while a session is in progress, such as its own
/// check or download. That one may bring the update by itself; if not, the
/// user's check follows it.
pub(super) fn check_once_free() {
    WAITS.set(0);
    let wanted = FOLLOW.with_borrow(Follow::wants_check);
    if !wanted || quitting() || pending().is_some() {
        return;
    }
    if !available() {
        change(Follow::ends);
        return;
    }
    if !session_in_progress() && !refresh(|r| r.retries()) {
        // It takes the place of one that is due.
        NEXT_CHECK.set(0);
        check_with_sparkle();
        return;
    }
    let turn = next_turn();
    WAITS.set(turn);
    after(DISARM_RETRY, move || {
        if WAITS.get() == turn {
            check_once_free();
        }
    });
}

/// The ready card is open and its update is gone. While a newer one takes
/// its place, the card shows that.
pub(crate) fn ready_card_lost_its_update() {
    if disarming() && !quitting() {
        change(Follow::superseded);
    }
}

/// Update on the card: download the version it offers.
pub(crate) fn accept() {
    user_driver::answer_offer(user_driver::CHOICE_INSTALL);
}

/// Cancel on the card: end the check or the download.
pub(crate) fn cancel() {
    let cancel = CANCEL.take();
    change(Follow::ends);
    if let Some(cancel) = cancel {
        tracing::info!("update: the user cancelled it on the card");
        cancel.call(());
    }
}

/// Hide, Later, OK or Close on the card. Hide leaves a download going.
pub(crate) fn close() {
    change(Follow::closes);
    user_driver::answer_offer(user_driver::CHOICE_DISMISS);
}

/// As if a check waits for Sparkle.
#[cfg(test)]
pub(super) fn wait_for_tests() {
    WAITS.set(next_turn());
}

/// A made-up stage for scripts. Nothing shows in an app that updates itself,
/// whose card and Cancel belong to its real update.
pub(crate) fn preview(stage: Stage) {
    if available() {
        return;
    }
    CANCEL.replace(Some(RcBlock::new(|| {})));
    shows(stage);
}
