//! Validates claims and keeps placed windows on the right Agent Display.

mod gesture;
mod guard;

pub(crate) use guard::guard_after_real_input;
pub(in crate::control::agent) use guard::guard_placed_with;

use super::super::access::request::same_lifetime_in;
use super::reopen::{
    keep_reopened_with_user, reopened_can_return, reopened_token, reopened_user_took_for,
};
use crate::control::off;
use crate::core::Core;
use crate::loan::GestureMark;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Origin, WindowTarget};
use agent_screen_model::held;
use agent_screen_model::new_window::Follow;
use agent_screen_model::placement::{STAYED, Watch};
use gpui::{AsyncApp, Entity};
use objc2::MainThreadMarker;
use std::time::Duration;

#[derive(Clone)]
pub(in crate::control::agent) enum MoveAuth {
    Grant(Option<String>),
    /// Automatic Review Display transfer under YOLO (#414).
    Review(Option<String>),
    /// Post-placement retry of a Review Display transfer: also refuses to pull
    /// a bounced window while the user is pressing on it (ADR 0025, #414).
    ReviewRetry(Option<String>),
    /// Automatic User Window placement under Auto/YOLO (#414).
    UserWindow {
        bundle: Option<String>,
        in_transit: bool,
    },
    /// Mover-driven Window Turn transfer to a waiting session (#414).
    TurnWaiter(Option<String>),
    /// Revocable launch authorization bound to a `LaunchCoordinator` ticket
    /// (checks revocation, original display lifetime, deadline, forwarder stop,
    /// live process identity, and optional user activity).
    Launch(crate::mac::catch::MoveGuard),
    /// Containment after real input.
    RealInput(crate::loan::Permit),
    /// The guard after a placement, with the placement's own authority. A
    /// real input gesture on the window takes over from it.
    Guard {
        auth: Option<Box<Self>>,
        gestures: GestureMark,
    },
}

impl MoveAuth {
    pub(in crate::control::agent) fn for_retry(self) -> Self {
        match self {
            Self::Review(b) | Self::ReviewRetry(b) => Self::ReviewRetry(b),
            other => other,
        }
    }

    pub(in crate::control::agent) fn allowed_now(&self, window: u32) -> bool {
        match self {
            Self::Grant(b) => !crate::autonomy::window_subject(window, b.as_deref())
                .requires_consent(crate::autonomy::unrestricted()),
            Self::Review(b) => crate::autonomy::review_window_allowed_now(window, b.as_deref()),
            Self::ReviewRetry(b) => {
                !crate::mac::activity::pressed_on(window)
                    && crate::autonomy::review_window_allowed_now(window, b.as_deref())
            }
            Self::UserWindow { bundle, in_transit } => {
                crate::autonomy::user_window_allowed_now(window, bundle.as_deref(), *in_transit)
            }
            Self::TurnWaiter(b) => {
                crate::autonomy::unrestricted() || !crate::autonomy::is_protected_raw(b.as_deref())
            }
            Self::Launch(guard) => guard(),
            Self::RealInput(permit) => permit.holds(),
            Self::Guard { auth, gestures } => {
                auth.as_ref().is_none_or(|auth| auth.allowed_now(window)) && !gestures.superseded()
            }
        }
    }

    const fn gestures(&self) -> Option<&GestureMark> {
        match self {
            Self::RealInput(permit) => Some(permit.gestures()),
            Self::Guard { gestures, .. } => Some(gestures),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::control::agent) enum ReopenCheck {
    None,
    /// Bound to a specific reopen token (`settle_following`, `guard_placed_with`,
    /// or a resolved stray placement). Never re-resolves to `None` if a newer
    /// Hand Over clears `REOPEN` (#413).
    Token(u64),
    /// Bound to a specific reopen token with a known source Agent Display
    /// `from`. `allow_from_source` lets the initial hop move off `from`;
    /// retries set `allow_from_source = false` while keeping `from` so
    /// rollback never marks a window still sitting on `from` as returned (#413).
    TokenFrom {
        token: u64,
        from: DisplayId,
        allow_from_source: bool,
    },
    /// Resolve once at the entry of a stray placement.
    IfReopened,
}

impl ReopenCheck {
    pub(super) fn resolve_initial(self, target: WindowTarget) -> Self {
        match self {
            Self::IfReopened => reopened_token(target)
                .map(ReopenCheck::Token)
                .unwrap_or(Self::None),
            other => other,
        }
    }

    fn for_retry(self) -> Self {
        match self {
            Self::TokenFrom { token, from, .. } => Self::TokenFrom {
                token,
                from,
                allow_from_source: false,
            },
            other => other,
        }
    }

    /// `(token, source_display, allow_moving_from_source)`
    fn spec(self) -> Option<(u64, Option<DisplayId>, bool)> {
        match self {
            Self::None | Self::IfReopened => None,
            Self::Token(tok) => Some((tok, None, false)),
            Self::TokenFrom {
                token,
                from,
                allow_from_source,
            } => Some((token, Some(from), allow_from_source)),
        }
    }
}

pub(in crate::control::agent) const REOPEN_USER_TAKEN_MSG: &str =
    "the user activated or used the app since its window was reopened; it stays with them";

#[expect(
    clippy::too_many_arguments,
    reason = "window placement threads core, display, session, target, and layout parameters"
)]
pub(in crate::control::agent) async fn place_once_for_lifetime(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    move_auth: Option<MoveAuth>,
    review_source: Option<(DisplayId, bool)>,
    request_seq: Option<u64>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    reopen_check: ReopenCheck,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let (forwarder, live_flag, seq_guard) = core.update(cx, |c, _| {
        let Some(live_flag) = initial.and_then(|(_, lt)| c.live_flag(id, lt)) else {
            return Err("the display ended".to_string());
        };
        if request_seq.is_some_and(|s| !c.is_current_window_request(id, s)) {
            return Err("your request was withdrawn: you asked for another window".to_string());
        }
        let seq_guard = request_seq.map(|s| (c.window_request_atomic(id), s));
        Ok((c.forwarder(id), live_flag, seq_guard))
    })?;
    let expected_record = initial
        .zip(expected_record_serial)
        .map(|((_, lt), ser)| (lt, ser));
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    let reopen_spec = reopen_check.resolve_initial(target).spec();
    let gestures = move_auth.as_ref().and_then(MoveAuth::gestures).cloned();
    let write_gestures = gestures.clone();
    let placed = cx
        .background_executor()
        .spawn(async move {
            // The lane and AX both report a stopped guard as a display end.
            // Capture a changed record at the check that actually stopped
            // the write, before another transfer can roll back (#518).
            let record_changed = std::cell::Cell::new(false);
            let valid = || {
                let fast_state_ok = || {
                    live_flag.load(std::sync::atomic::Ordering::Acquire)
                        && !forwarder.agent_stopped()
                        && !write_gestures.as_ref().is_some_and(GestureMark::superseded)
                        && seq_guard
                            .as_ref()
                            .is_none_or(|(a, s)| a.load(std::sync::atomic::Ordering::Acquire) == *s)
                        && expected_record.is_none_or(|(lt, ser)| {
                            let current = windows::has_record_serial(
                                id,
                                lt,
                                target.window_id,
                                ser,
                                own_handover_serial,
                            );
                            if !current {
                                record_changed.set(true);
                            }
                            current
                        })
                };
                if !fast_state_ok() {
                    return false;
                }
                // Run any blocking autonomy/OS probes BEFORE the final
                // fast ownership & reopen check so a Hand Over or onward
                // transfer during those probes cancels immediately (#413).
                if move_auth
                    .as_ref()
                    .is_some_and(|auth| !auth.allowed_now(target.window_id))
                {
                    return false;
                }
                let Some((tok, from_src, allow_from)) = reopen_spec else {
                    return fast_state_ok();
                };
                if !reopened_can_return(target, tok) {
                    return false;
                }
                let user_took = reopened_user_took_for(target, Some(tok));
                let allowed = !user_took
                    || (allow_from
                        && from_src.is_some_and(|src| {
                            windows::physically_on_display(src, target)
                                || windows::physically_on_display(id, target)
                        }));
                allowed && reopened_can_return(target, tok) && fast_state_ok()
            };
            let result = match review_source {
                Some((src, true)) => {
                    windows::place_stranded_on_review_if(target, id, screen.as_deref(), src, valid)
                }
                Some((src, false)) => {
                    windows::place_from_review_if(target, id, screen.as_deref(), src, valid)
                }
                None => windows::place_for_agent_if(target, id, screen.as_deref(), valid),
            };
            placement_result(
                result,
                live_flag.load(std::sync::atomic::Ordering::Acquire),
                record_changed.get(),
            )
        })
        .await;
    if placed.is_err()
        && !gestures.as_ref().is_some_and(GestureMark::superseded)
        && let Some((tok, from_src, _)) = reopen_spec
        && off(cx, move || reopened_user_took_for(target, Some(tok))).await
    {
        let back = ReturnedReopen {
            target,
            id,
            initial,
            tok,
            from_src,
            expected_record,
            expected_record_serial,
            own_handover_serial,
            gestures,
        };
        if back.to_user(core, cx).await {
            return Err(REOPEN_USER_TAKEN_MSG.into());
        }
    }
    placed
}

fn placement_result(
    result: Result<(), String>,
    live: bool,
    record_changed: bool,
) -> Result<(), String> {
    match result {
        Err(_) if !live => Err("the display ended".into()),
        Err(_) if record_changed => Err("the window moved meanwhile".into()),
        other => other,
    }
}

#[test]
fn regression_529_a_superseded_placement_is_not_a_display_end() {
    let target = WindowTarget {
        window_id: 10192,
        pid: 30,
    };
    let lane = windows::place_for_agent_if(target, 120, None, || false);
    let ax = Err(ax::MoveError::Cancelled.to_string());
    for cancelled in [lane, ax] {
        assert_eq!(
            placement_result(cancelled.clone(), false, true).unwrap_err(),
            "the display ended"
        );
        assert_eq!(
            placement_result(cancelled, true, true).unwrap_err(),
            "the window moved meanwhile"
        );
    }
}

#[derive(Clone)]
struct ReturnedReopen {
    target: WindowTarget,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    tok: u64,
    from_src: Option<DisplayId>,
    expected_record: Option<(u64, u64)>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    gestures: Option<GestureMark>,
}

impl ReturnedReopen {
    /// Whether the window is still the reopened one this placement moved. A
    /// gesture that began since then takes it over.
    fn still_reopened(&self) -> bool {
        reopened_can_return(self.target, self.tok)
            && !self.gestures.as_ref().is_some_and(GestureMark::superseded)
    }

    fn owns_now(&self) -> bool {
        self.still_reopened()
            && self.expected_record.is_none_or(|(lt, ser)| {
                windows::has_record_serial(
                    self.id,
                    lt,
                    self.target.window_id,
                    ser,
                    self.own_handover_serial,
                )
            })
    }

    /// Whether the window may become the user's right now. `on_user_display`
    /// asks the window server, so what can change meanwhile is read again.
    fn may_commit(&self, on_user_display: impl FnOnce() -> bool) -> bool {
        self.still_reopened() && on_user_display() && self.still_reopened()
    }

    async fn to_user(&self, core: &Entity<Core>, cx: &mut AsyncApp) -> bool {
        let (target, id) = (self.target, self.id);
        // Lane-serialized check & return if AXPosition landed on `id` before
        // AXSize cancelled, gated on `reopened_can_return` + active record
        // serial AFTER the source-display geometry check, and only returning
        // `true` when positively confirmed on a physical User Display (#413).
        let back = self.clone();
        let off_id_and_ours = off(cx, move || {
            windows::return_reopened_if(target, id, || {
                back.owns_now()
                    && !back
                        .from_src
                        .is_some_and(|src| windows::physically_on_display(src, target))
                    && back.owns_now()
            })
        })
        .await;
        if !off_id_and_ours {
            return false;
        }
        core.update(cx, |c, cx| {
            windows::try_in_window_lane(target.window_id, || {
                if same_lifetime_in(c, id, self.initial)
                    && c.displays.get(id).is_some_and(|d| {
                        d.handing_over_serial(target.window_id) == self.own_handover_serial
                            && self
                                .expected_record_serial
                                .is_none_or(|ser| d.record_serial(target.window_id) == Some(ser))
                    })
                    && self.may_commit(|| windows::confirmed_on_user_display(target))
                {
                    keep_reopened_with_user(c, id, target);
                    cx.notify();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
        })
    }
}

#[test]
fn a_gesture_keeps_a_superseded_placement_from_giving_the_window_away() {
    let reopened = |window_id| {
        let target = WindowTarget {
            window_id,
            pid: 701_000,
        };
        ReturnedReopen {
            target,
            id: 701,
            initial: None,
            tok: super::reopen::reopened_for_test(target),
            from_src: None,
            expected_record: None,
            expected_record_serial: None,
            own_handover_serial: None,
            gestures: Some(GestureMark::now(window_id)),
        }
    };
    let gesture_on = |window| {
        crate::loan::Permit::for_test(crate::mac::input::Forwarder::for_display(701), window)
    };
    let (before, during) = (reopened(701_201), reopened(701_202));
    for back in [&before, &during] {
        assert!(back.owns_now());
        assert!(back.may_commit(|| true));
        assert!(!back.may_commit(|| false));
    }

    let _gesture = gesture_on(before.target.window_id);
    assert!(!before.owns_now(), "the move to the user's screen stops");
    assert!(!before.may_commit(|| true));

    assert!(
        during.owns_now(),
        "another window's gesture changes nothing"
    );
    let committed = during.may_commit(|| {
        drop(gesture_on(during.target.window_id));
        true
    });
    assert!(!committed, "a gesture during the last look counts");
    for back in [before, during] {
        super::reopen::forget_reopened(back.target.window_id);
    }
}

/// Move a window onto display `id` and keep it there, stopping immediately
/// before any initial or retry move if display `id` no longer matches `initial`
/// (ended, entered Review, or was replaced by a new display with the same ID).
#[expect(
    clippy::too_many_arguments,
    reason = "place-and-hold helper accepts injected OS hooks for deterministic unit tests"
)]
pub(in crate::control::agent) async fn place_and_hold_for_lifetime_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    move_auth: Option<MoveAuth>,
    review_source: Option<(DisplayId, bool)>,
    request_seq: Option<u64>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    reopen_check: ReopenCheck,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let reopen_check = reopen_check.resolve_initial(target);
    let placed = place_once_for_lifetime(
        core,
        target,
        id,
        initial,
        move_auth.clone(),
        review_source,
        request_seq,
        expected_record_serial,
        own_handover_serial,
        reopen_check,
        cx,
    )
    .await;
    let outcome = match placed {
        Ok(()) => {
            hold_for_lifetime_with(
                core,
                target,
                id,
                initial,
                move_auth,
                request_seq,
                expected_record_serial,
                own_handover_serial,
                reopen_check,
                |_| Ok(()),
                cx,
            )
            .await
        }
        Err(e) => Err(e),
    };
    // The window primitives don't check the lock shield (the Viewer and
    // background tidies call them too): ask once here, for the agent (#423).
    match outcome {
        Err(e) if e != "the display ended" => match off(cx, ax::lock_shield_error_message).await {
            Some(why) => Err(format!("{e}: {why}")),
            None => Err(e),
        },
        outcome => outcome,
    }
}

/// Keep a window just moved onto display `id` there, as
/// `place_and_hold_for_lifetime_with` does after its first move, moving it
/// back only while `still_stands`.
#[expect(
    clippy::too_many_arguments,
    reason = "each retry is authorized as the first move was"
)]
pub(in crate::control::agent) async fn hold_for_lifetime_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    move_auth: Option<MoveAuth>,
    request_seq: Option<u64>,
    expected_record_serial: Option<u64>,
    own_handover_serial: Option<u64>,
    reopen_check: ReopenCheck,
    still_stands: impl Fn(&Core) -> Result<(), String>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    // A record and no Handover: the agent's own window, moved again after it
    // left this display or from another of the session's.
    let left_before = expected_record_serial.is_some() && own_handover_serial.is_none();
    let mut watch = watch_placed(left_before, cx).await;
    let mut outcome = Ok(());
    let mut moves = 1;
    let mut checks = 0;
    let mut stayed = 0;
    while outcome.is_ok() && !(checks >= watch.looks && stayed >= STAYED) {
        cx.background_executor().timer(watch.every).await;
        let still_live = core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lt)| {
                c.displays.is_same_live_display(id, lt)
                    && !c.displays.get(id).is_some_and(|d| d.takeover)
            })
        });
        if !still_live {
            return Err("the display ended".into());
        }
        checks += 1;
        if held(target, id, cx).await {
            stayed += 1;
            continue;
        }
        let retry_auth = move_auth.clone().map(MoveAuth::for_retry);
        if let Some(ref auth) = retry_auth {
            let auth = auth.clone();
            let allowed = off(cx, move || auth.allowed_now(target.window_id)).await;
            if !allowed {
                return Err("the Autonomy Mode or window protection changed".into());
            }
        }
        if request_seq
            .is_some_and(|s| !core.read_with(cx, |c, _| c.is_current_window_request(id, s)))
        {
            return Err("your request was withdrawn: you asked for another window".into());
        }
        core.read_with(cx, |c, _| still_stands(c))?;
        if moves == 4 {
            return Err(super::MOVED_OFF.into());
        }
        tracing::info!(
            "window {} left display {id} after place_window; placing again",
            target.window_id
        );
        moves += 1;
        stayed = 0;
        watch = Watch::LONG;
        outcome = place_once_for_lifetime(
            core,
            target,
            id,
            initial,
            retry_auth,
            None,
            request_seq,
            expected_record_serial,
            own_handover_serial,
            reopen_check.for_retry(),
            cx,
        )
        .await;
    }
    if outcome.is_ok() {
        let still_live = core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lt)| {
                c.displays.is_same_live_display(id, lt)
                    && !c.displays.get(id).is_some_and(|d| d.takeover)
            })
        });
        if !still_live {
            return Err("the display ended".into());
        }
    }
    outcome
}

/// How long to watch a window about to be placed: AeroSpace can lay it out
/// again in the user's workspace right after a display appears
/// (`windows::kept_on`), and an app can put it back on its own screen (#47).
async fn watch_placed(left_before: bool, cx: &AsyncApp) -> Watch {
    off(cx, move || {
        let manager = crate::mac::aerospace::AeroSpace::current().is_some()
            || crate::mac::omniwm::available();
        let changed = cg::displays_changed_within(Duration::from_millis(1500));
        agent_screen_model::placement::watch_placed(manager, changed, left_before)
    })
    .await
}

/// Move a window onto display `id`, and move it back each time it leaves
/// while `watch_placed` watches it.
pub(crate) async fn place_and_hold(
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let mut watch = watch_placed(false, cx).await;
    let mut outcome = place(target, id, cx).await;
    let mut moves = 1;
    let mut checks = 0;
    let mut stayed = 0;
    while outcome.is_ok() && !(checks >= watch.looks && stayed >= STAYED) {
        cx.background_executor().timer(watch.every).await;
        checks += 1;
        if held(target, id, cx).await {
            stayed += 1;
            continue;
        }
        if moves == 4 {
            return Err(super::MOVED_OFF.into());
        }
        tracing::info!(
            "window {} left display {id} after place_window; placing again",
            target.window_id
        );
        moves += 1;
        stayed = 0;
        watch = Watch::LONG;
        outcome = place(target, id, cx).await;
    }
    outcome
}

/// Record a window Agent Screen put on a display, returning its record serial.
pub(in crate::control::agent) fn claim(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    origin: Origin,
    cx: &mut AsyncApp,
) -> Option<u64> {
    core.update(cx, |c, cx| {
        let serial = c.displays.claim_on(id, target, origin, None);
        if serial.is_some() {
            cx.notify();
        }
        serial
    })
}

/// Move a window onto a display, off the main thread.
pub(in crate::control::agent) async fn held(
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> bool {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    cx.background_executor()
        .spawn(async move { windows::held(target, id, screen.as_deref()) })
        .await
}

/// Move a window onto a display for the agent, off the main thread. A
/// window the user took back stays where it went.
pub(crate) async fn place(
    target: WindowTarget,
    id: DisplayId,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let screen = MainThreadMarker::new().and_then(|mtm| app::screen_name(id, mtm));
    cx.background_executor()
        .spawn(async move { windows::place_for_agent(target, id, screen.as_deref()) })
        .await
}

/// Whether `target` has closed, and with `Follow::App` another window of
/// its app then: one no display has, the newest first.
pub(in crate::control::agent) async fn replacement(
    core: &Entity<Core>,
    target: WindowTarget,
    follow: Follow,
    cx: &mut AsyncApp,
) -> (bool, Option<WindowTarget>) {
    let claimed: std::collections::HashSet<u32> = core.read_with(cx, |c, _| {
        c.displays
            .list
            .iter()
            .flat_map(|d| d.records.keys().copied())
            .collect()
    });
    cx.background_executor()
        .spawn(async move {
            let all = windows::all();
            if all.iter().any(|w| w.target == target) || ax::window_element(target).is_some() {
                return (false, None);
            }
            if follow == Follow::Exact {
                return (true, None);
            }
            let other = all
                .into_iter()
                .filter(|w| {
                    w.target.pid == target.pid
                        && w.layer == 0
                        && !claimed.contains(&w.target.window_id)
                })
                .map(|w| w.target)
                .max_by_key(|t| t.window_id);
            (true, other)
        })
        .await
}
