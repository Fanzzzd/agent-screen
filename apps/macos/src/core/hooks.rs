//! Downward-registered hooks so `core` notifies `control` and `ui` without
//! depending on higher layers (`ARCHITECTURE.md`).

use super::Core;
use crate::mac::windows::LeftWhen;
use crate::model::{DisplayId, GivenBack, Rect, WindowId, WindowTarget};
use gpui::{App, AsyncApp, Context, Entity, Task};
use std::sync::OnceLock;

/// Callbacks owned by `control` that `core` invokes on display lifecycle and
/// repark events.
#[derive(Clone, Copy)]
pub(crate) struct ControlHooks {
    pub(crate) release_hold: fn(DisplayId),
    pub(crate) forget_display: fn(DisplayId),
    pub(crate) catch_again: fn(&mut Core, DisplayId, Vec<i32>, &mut Context<Core>),
    pub(crate) display_ended_turn: fn(&mut Core, DisplayId) -> Vec<WindowId>,
    pub(crate) kick_turn: fn(&Entity<Core>, &mut AsyncApp),
    pub(crate) reconcile_ended_handovers: fn(&mut Core, &mut Context<Core>),
    pub(crate) forget_reopened: fn(WindowId),
    pub(crate) reopened_token: fn(WindowTarget) -> Option<u64>,
    pub(crate) reopened_can_return: fn(WindowTarget, u64) -> bool,
    pub(crate) reopened_user_took_for: fn(WindowTarget, Option<u64>) -> bool,
}

pub(crate) type SendHomeHook =
    fn(WindowTarget, DisplayId, Option<GivenBack>, &mut AsyncApp) -> Option<Task<bool>>;
pub(crate) type SendHomeIfThereHook =
    fn(WindowTarget, DisplayId, Option<GivenBack>, LeftWhen, &mut AsyncApp) -> Option<Task<bool>>;
pub(crate) type HandOverHook =
    fn(WindowTarget, Option<Rect>, DisplayId, bool, Option<u64>, &mut App);

/// Callbacks owned by `ui` that `core` invokes for handover return, a panel
/// that stayed on an ended display and Takeover recovery.
#[derive(Clone, Copy)]
pub(crate) struct UiHooks {
    pub(crate) is_ready: fn() -> bool,
    pub(crate) send_home: SendHomeHook,
    pub(crate) send_home_if_there: SendHomeIfThereHook,
    pub(crate) put_back_stranded: fn(DisplayId, &mut App),
    pub(crate) hand_over_with_seq: HandOverHook,
    pub(crate) open_review_viewer: fn(DisplayId, &mut AsyncApp),
}

static CONTROL: OnceLock<ControlHooks> = OnceLock::new();
static UI: OnceLock<UiHooks> = OnceLock::new();

pub(crate) fn set_control_hooks(hooks: ControlHooks) {
    CONTROL.get_or_init(|| hooks);
}

pub(crate) fn set_ui_hooks(hooks: UiHooks) {
    UI.get_or_init(|| hooks);
}

pub(super) fn release_hold(id: DisplayId) {
    if let Some(h) = CONTROL.get() {
        (h.release_hold)(id);
    }
}

pub(super) fn forget_display(id: DisplayId) {
    if let Some(h) = CONTROL.get() {
        (h.forget_display)(id);
    }
}

pub(super) fn catch_again(core: &mut Core, to: DisplayId, pids: Vec<i32>, cx: &mut Context<Core>) {
    if let Some(h) = CONTROL.get() {
        (h.catch_again)(core, to, pids, cx);
    }
}

pub(super) fn display_ended_turn(core: &mut Core, id: DisplayId) -> Vec<WindowId> {
    CONTROL
        .get()
        .map_or_else(Vec::new, |h| (h.display_ended_turn)(core, id))
}

pub(super) fn kick_turn(core: &Entity<Core>, cx: &mut AsyncApp) {
    if let Some(h) = CONTROL.get() {
        (h.kick_turn)(core, cx);
    }
}

pub(super) fn reconcile_ended_handovers(core: &mut Core, cx: &mut Context<Core>) {
    if let Some(h) = CONTROL.get() {
        (h.reconcile_ended_handovers)(core, cx);
    }
}

pub(super) fn forget_reopened(window: WindowId) {
    if let Some(h) = CONTROL.get() {
        (h.forget_reopened)(window);
    }
}

pub(super) fn reopened_token(target: WindowTarget) -> Option<u64> {
    CONTROL.get().and_then(|h| (h.reopened_token)(target))
}

pub(super) fn reopened_can_return(target: WindowTarget, token: u64) -> bool {
    CONTROL
        .get()
        .is_none_or(|h| (h.reopened_can_return)(target, token))
}

pub(super) fn reopened_user_took_for(target: WindowTarget, expected_token: Option<u64>) -> bool {
    CONTROL
        .get()
        .is_some_and(|h| (h.reopened_user_took_for)(target, expected_token))
}

pub(super) fn ui_ready() -> bool {
    UI.get().is_some_and(|h| (h.is_ready)())
}

pub(super) fn send_home(
    target: WindowTarget,
    id: DisplayId,
    given: Option<GivenBack>,
    cx: &mut AsyncApp,
) -> Option<Task<bool>> {
    UI.get().and_then(|h| (h.send_home)(target, id, given, cx))
}

pub(super) fn send_home_if_there(
    target: WindowTarget,
    id: DisplayId,
    given: Option<GivenBack>,
    when: LeftWhen,
    cx: &mut AsyncApp,
) -> Option<Task<bool>> {
    UI.get()
        .and_then(|h| (h.send_home_if_there)(target, id, given, when, cx))
}

pub(super) fn put_back_stranded(display: DisplayId, cx: &mut App) {
    if let Some(h) = UI.get() {
        (h.put_back_stranded)(display, cx);
    }
}

pub(super) fn hand_over_with_seq(
    target: WindowTarget,
    frame: Option<Rect>,
    display: DisplayId,
    gave: bool,
    request_seq: Option<u64>,
    cx: &mut App,
) {
    if let Some(h) = UI.get() {
        (h.hand_over_with_seq)(target, frame, display, gave, request_seq, cx);
    }
}

/// Show Review Display `id` in the Viewer, unless a Viewer is open.
pub(super) fn open_review_viewer(id: DisplayId, cx: &mut AsyncApp) {
    if let Some(h) = UI.get() {
        (h.open_review_viewer)(id, cx);
    }
}
