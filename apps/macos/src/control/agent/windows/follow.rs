//! Settles a Placement while following the requested window or its replacement.

use super::super::access::request::same_lifetime_in;
use super::super::displays::lifetime::{ended_during, ended_during_lifetime, takes_windows};
use super::opened::same_action;
use super::place_lifecycle::{
    REOPEN_USER_TAKEN_MSG, ReopenCheck, claim, guard_placed_with, held, place,
    place_once_for_lifetime, replacement,
};
use super::reopen::{
    forget_reopened_for_pid, forget_reopened_if_token, keep_reopened_with_user,
    release_reopen_claim, release_user_took_claim, reopened_can_return, reopened_user_took_for,
};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, ax, windows};
use crate::model::{DisplayId, Origin, WindowTarget};
use agent_screen_model::new_window;
use agent_screen_model::new_window::{Follow, Next};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// Place a new window and wait until it is really on the display, restricted
/// to the display's original `expected_lifetime`.
pub(in crate::control::agent) async fn settle_for_lifetime(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    expected_lifetime: u64,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let mut run = Settling::begin_with_lifetime(
        core,
        target,
        id,
        Some(expected_lifetime),
        (Follow::App, None),
        None,
        &[],
        cx,
    )
    .await?;
    run.run(cx).await
}

/// Place only this exact late-arriving `target` window on `(id, expected_lifetime)`:
/// if `target` closes, never select a replacement window of the same PID, and if
/// the display ended or was reused under another lifetime, reject without moving.
pub(in crate::control::agent) async fn settle_exact_for_lifetime(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    expected_lifetime: u64,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let mut run = Settling::begin_with_lifetime(
        core,
        target,
        id,
        Some(expected_lifetime),
        (Follow::Exact, None),
        None,
        &[],
        cx,
    )
    .await?;
    run.run(cx).await
}

/// `settle` for this window only, adopted after the action that started
/// at `acted`: if it closes, no other window of its app is placed instead,
/// and once a newer action supersedes that one, nothing is claimed or
/// moved (#342).
pub(in crate::control::agent) async fn settle_exact(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    acted: Instant,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    settle_following(core, target, id, Follow::Exact, Some(acted), None, &[], cx).await
}

/// Claim and place `target` on display `id`, following its app to another
/// window per `follow`. A reopened window (`reopen_token`) is claimed only
/// while no display has it but by a record in `stale`, those a reopen found
/// of its closed windows: that record moves here with its Origin and Home,
/// so a Handover stays one. None is touched unless the claim goes ahead,
/// and one put back if the window can't be placed.
#[expect(
    clippy::too_many_arguments,
    reason = "follow-up window settle threads core, display, session, and placement context"
)]
pub(in crate::control::agent) async fn settle_following(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    follow: Follow,
    action: Option<Instant>,
    reopen_token: Option<u64>,
    stale: &[(DisplayId, u32)],
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let mut run =
        Settling::begin(core, target, id, (follow, action), reopen_token, stale, cx).await?;
    run.run(cx).await
}

fn superseded(id: DisplayId, window: u32) -> ControlError {
    ControlError::failed(format!(
        "a newer action on display {id} came before window {window} moved"
    ))
}

const OWNERSHIP_CHANGED: &str = "the window's ownership changed before reopen settled";

struct Settling<'a> {
    core: &'a Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    initial: (crate::model::DisplayKind, u64),
    enforce_lifetime: bool,
    follow: Follow,
    action: Option<Instant>,
    reopen_token: Option<u64>,
    origin: Origin,
    claimed_serial: Option<u64>,
    /// The stale records the reopen's claim took over, to put back if the
    /// window can't be placed.
    moved_stale: Vec<(DisplayId, crate::model::Record)>,
}

impl<'a> Settling<'a> {
    async fn begin(
        core: &'a Entity<Core>,
        target: WindowTarget,
        id: DisplayId,
        (follow, action): (Follow, Option<Instant>),
        reopen_token: Option<u64>,
        stale: &[(DisplayId, u32)],
        cx: &mut AsyncApp,
    ) -> Result<Self, ControlError> {
        Self::begin_with_lifetime(
            core,
            target,
            id,
            None,
            (follow, action),
            reopen_token,
            stale,
            cx,
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "placement setup threads display, expected lifetime, follow policy, and reopen state"
    )]
    async fn begin_with_lifetime(
        core: &'a Entity<Core>,
        target: WindowTarget,
        id: DisplayId,
        expected_lifetime: Option<u64>,
        (follow, action): (Follow, Option<Instant>),
        reopen_token: Option<u64>,
        stale: &[(DisplayId, u32)],
        cx: &mut AsyncApp,
    ) -> Result<Self, ControlError> {
        let Some(initial) = core.read_with(cx, |c, _| {
            c.displays
                .get(id)
                .filter(|d| {
                    d.is_live()
                        && !d.takeover
                        && expected_lifetime.is_none_or(|exp| d.lifetime == exp)
                })
                .map(|d| (d.kind, d.lifetime))
        }) else {
            return Err(match expected_lifetime {
                Some(lifetime) => ended_during_lifetime(
                    core,
                    id,
                    Some((crate::model::DisplayKind::Virtual, lifetime)),
                    cx,
                ),
                None => ended_during(core, id, cx),
            });
        };
        if !action.is_none_or(|at| same_action(id, at)) {
            return Err(superseded(id, target.window_id));
        }
        if let Some(tok) = reopen_token
            && off(cx, move || {
                !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
            })
            .await
        {
            forget_reopened_if_token(target, tok);
            return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
        }
        let origin = core.read_with(cx, |c, _| c.displays.adopted_origin(id, target.pid));
        let (claimed_serial, moved_stale) = match reopen_token {
            Some(tok) => {
                claim_reopened(core, (id, initial), target, (tok, origin), stale, cx).await?
            }
            None => (claim(core, id, target, origin, cx), Vec::new()),
        };
        Ok(Self {
            core,
            target,
            id,
            initial,
            enforce_lifetime: expected_lifetime.is_some(),
            follow,
            action,
            reopen_token,
            origin,
            claimed_serial,
            moved_stale,
        })
    }

    fn current(&self) -> bool {
        self.action.is_none_or(|at| same_action(self.id, at))
    }

    fn owned_check(&self) -> impl Fn() -> bool + Copy + Send + 'static {
        let (id, target, serial) = (self.id, self.target, self.claimed_serial);
        let (lifetime, token) = (self.initial.1, self.reopen_token);
        move || {
            serial.is_none_or(|ser| {
                windows::has_record_serial(id, lifetime, target.window_id, ser, None)
            }) && token.is_none_or(|tok| reopened_can_return(target, tok))
        }
    }

    fn release_stale(&self, cx: &mut AsyncApp) {
        self.core.update(cx, |c, cx| {
            release_reopen_claim(
                c,
                self.id,
                self.initial,
                self.target.window_id,
                self.claimed_serial,
                &self.moved_stale,
            );
            cx.notify();
        });
    }

    fn release_claim(&self, cx: &mut AsyncApp) {
        self.core.update(cx, |c, cx| {
            if self.claimed_serial.is_none() && same_lifetime_in(c, self.id, Some(self.initial)) {
                c.displays
                    .forget_on_if(self.id, self.target.window_id, None);
            }
            release_reopen_claim(
                c,
                self.id,
                self.initial,
                self.target.window_id,
                self.claimed_serial,
                &self.moved_stale,
            );
            cx.notify();
        });
    }

    async fn keep_with_user(&self, tok: u64, cx: &mut AsyncApp) -> bool {
        let (target, id, initial, claimed_serial) =
            (self.target, self.id, self.initial, self.claimed_serial);
        let off_id = off(cx, move || {
            windows::return_reopened_if(target, id, || {
                reopened_can_return(target, tok)
                    && claimed_serial.is_none_or(|ser| {
                        windows::has_record_serial(id, initial.1, target.window_id, ser, None)
                    })
            })
        })
        .await;
        off_id
            && self.core.update(cx, |c, cx| {
                windows::try_in_window_lane(target.window_id, || {
                    if same_lifetime_in(c, id, Some(initial))
                        && reopened_can_return(target, tok)
                        && c.displays.get(id).is_some_and(|d| {
                            !d.is_handing_over(target.window_id)
                                && d.record_serial(target.window_id) == claimed_serial
                        })
                        && windows::confirmed_on_user_display(target)
                        && reopened_can_return(target, tok)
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

    async fn give_to_user(&self, tok: u64, cx: &mut AsyncApp) {
        if !self.keep_with_user(tok, cx).await {
            release_user_took_claim(
                self.core,
                self.id,
                self.initial,
                self.target,
                tok,
                self.claimed_serial,
                &self.moved_stale,
                cx,
            )
            .await;
        }
    }

    async fn follow_app(&mut self, cx: &mut AsyncApp) -> Result<(), ControlError> {
        let (closed, other) = replacement(self.core, self.target, self.follow, cx).await;
        match new_window::next(self.follow, closed, other) {
            Next::Keep => {}
            Next::Switch(other) => {
                tracing::info!(
                    "window {} closed while placing; following {} of the same app",
                    self.target.window_id,
                    other.window_id
                );
                self.target = other;
                self.claimed_serial = claim(self.core, self.id, other, self.origin, cx);
            }
            Next::Stop => {
                if let Some(tok) = self.reopen_token {
                    forget_reopened_if_token(self.target, tok);
                } else {
                    forget_reopened_for_pid(self.target);
                }
                self.release_claim(cx);
                return Err(ControlError::failed(format!(
                    "window {} closed before it reached the display",
                    self.target.window_id
                )));
            }
        }
        Ok(())
    }

    async fn check_reopened(&self, tok: u64, cx: &mut AsyncApp) -> Result<(), ControlError> {
        let (target, id) = (self.target, self.id);
        if self.claimed_serial.is_some_and(|ser| {
            !windows::has_record_serial(id, self.initial.1, target.window_id, ser, None)
        }) {
            return Err(ControlError::failed(OWNERSHIP_CHANGED));
        }
        if !reopened_can_return(target, tok) {
            return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
        }
        if off(cx, move || reopened_user_took_for(target, Some(tok))).await
            && !held(target, id, cx).await
        {
            self.give_to_user(tok, cx).await;
            return Err(ControlError::failed(REOPEN_USER_TAKEN_MSG));
        }
        Ok(())
    }

    async fn place_once(&self, cx: &mut AsyncApp) -> Result<(), String> {
        match self.reopen_token {
            Some(tok) => {
                place_once_for_lifetime(
                    self.core,
                    self.target,
                    self.id,
                    Some(self.initial),
                    None,
                    None,
                    None,
                    self.claimed_serial,
                    None,
                    ReopenCheck::Token(tok),
                    cx,
                )
                .await
            }
            None if self.enforce_lifetime => {
                place_once_for_lifetime(
                    self.core,
                    self.target,
                    self.id,
                    Some(self.initial),
                    None,
                    None,
                    None,
                    self.claimed_serial,
                    None,
                    ReopenCheck::None,
                    cx,
                )
                .await
            }
            None => place(self.target, self.id, cx).await,
        }
    }

    async fn adopt_placed(
        &self,
        placed: windows::Window,
        aerospace_takes: bool,
        cx: &mut AsyncApp,
    ) -> Result<windows::Window, ControlError> {
        let (target, id) = (self.target, self.id);
        let on_display = move || {
            windows::on_display(id)
                .into_iter()
                .find(|w| w.target == target)
        };
        let still_owned = self.owned_check();
        if !still_owned() {
            if self.reopen_token.is_some() {
                return Err(ControlError::failed(OWNERSHIP_CHANGED));
            }
            return Ok(placed);
        }
        if aerospace_takes {
            guard_placed_with(self.core, target, id, None, None, self.reopen_token, cx);
        }
        // The new app's window takes the keys, not the last one clicked,
        // only while this display still owns the window (rechecked inside
        // the input worker after App Turn acquisition) (#413).
        if still_owned() {
            let forwarder = self.core.update(cx, |c, _| c.forwarder(id));
            forwarder.focus_if(target, still_owned).await;
        }
        // A window bigger than the display gets pulled inside only while
        // this display still owns it, gated inside the move lane (#413).
        let moved = if still_owned() {
            cx.background_executor()
                .spawn(async move { windows::keep_inside_window_if(id, target, still_owned) })
                .await
        } else {
            false
        };
        let settled = if moved && let Some(kept) = off(cx, on_display).await {
            kept
        } else {
            placed
        };
        // Ownership may change while focus or the resize awaited: the
        // worker then cancels them, and a reopen must not report
        // success for a window that is no longer this display's (#413).
        if self.reopen_token.is_some() && !still_owned() {
            return Err(ControlError::failed(OWNERSHIP_CHANGED));
        }
        Ok(settled)
    }

    async fn run(&mut self, cx: &mut AsyncApp) -> Result<windows::Window, ControlError> {
        // AeroSpace may take a placed window back to its own layout a moment
        // later; then look again a while after, and `guard_placed` keeps
        // looking for 3 s past the answer. Even one that ignores Agent Displays
        // does: it files a new window that opened on the user's screen in their
        // workspace, and a layout pass begun before the window moved puts it
        // back there. Without AeroSpace a window placed is a window held.
        let aerospace_takes = cx
            .background_executor()
            .spawn(async { crate::mac::aerospace::AeroSpace::current().is_some() })
            .await;
        let look = if aerospace_takes { 200 } else { 30 };
        let mut last_error = None;
        for _ in 0..12 {
            if !takes_windows(self.core, self.id, cx) {
                if !self.moved_stale.is_empty() && !held(self.target, self.id, cx).await {
                    self.release_stale(cx);
                }
                return Err(ended_during(self.core, self.id, cx));
            }
            self.follow_app(cx).await?;
            if !self.current() {
                // Claimed but not on the display: not the agent's after all.
                if !held(self.target, self.id, cx).await {
                    self.release_claim(cx);
                }
                return Err(superseded(self.id, self.target.window_id));
            }
            if let Some(tok) = self.reopen_token {
                self.check_reopened(tok, cx).await?;
            }
            if let Err(e) = self.place_once(cx).await {
                if self.reopen_token.is_some() && e == REOPEN_USER_TAKEN_MSG {
                    return Err(ControlError::failed(e));
                }
                last_error = Some(e);
            }
            cx.background_executor()
                .timer(Duration::from_millis(look))
                .await;
            if !held(self.target, self.id, cx).await {
                continue;
            }
            let (target, id) = (self.target, self.id);
            let placed = off(cx, move || {
                windows::on_display(id)
                    .into_iter()
                    .find(|w| w.target == target)
            })
            .await;
            if let Some(placed) = placed {
                return self.adopt_placed(placed, aerospace_takes, cx).await;
            }
        }
        match self.reopen_token {
            Some(tok) => Err(self.unplaced_reopen(tok, last_error, cx).await),
            None => Err(self.unplaced(last_error, cx).await),
        }
    }

    async fn unplaced_reopen(
        &self,
        tok: u64,
        last_error: Option<String>,
        cx: &mut AsyncApp,
    ) -> ControlError {
        let (target, id) = (self.target, self.id);
        let user_took = off(cx, move || reopened_user_took_for(target, Some(tok))).await;
        let physically_on_id = off(cx, move || windows::physically_on_display(id, target)).await;
        if user_took {
            self.give_to_user(tok, cx).await;
            return ControlError::failed(REOPEN_USER_TAKEN_MSG);
        }
        if !physically_on_id {
            self.release_stale(cx);
        }
        ControlError::failed(format!(
            "the window opened but could not be placed on the display; {}",
            last_error.unwrap_or_else(|| "the app or window manager kept it elsewhere".into())
        ))
    }

    async fn unplaced(&self, last_error: Option<String>, cx: &mut AsyncApp) -> ControlError {
        let target = self.target;
        let minimized = cx
            .background_executor()
            .spawn(async move { ax::minimize(target) })
            .await;
        ControlError::failed(format!(
            "the window opened but could not be placed on the display{}; {}",
            last_error.map(|e| format!(": {e}")).unwrap_or_default(),
            if minimized {
                "it was minimized so it stays off the user's screen"
            } else {
                "it may be on the user's screen"
            }
        ))
    }
}

/// The reopen's claim of its window: atomically verifies no other display
/// claimed or started handing over this window in the gap after
/// `find_ours`, and that it is no Kept Window, none the user took back, and
/// no Protected App's while No restrictions is off (#413). The serial of
/// the claim, and the stale records it took over.
async fn claim_reopened(
    core: &Entity<Core>,
    (id, initial): (DisplayId, (crate::model::DisplayKind, u64)),
    target: WindowTarget,
    (tok, origin): (u64, Origin),
    stale: &[(DisplayId, u32)],
    cx: &mut AsyncApp,
) -> Result<(Option<u64>, Vec<(DisplayId, crate::model::Record)>), ControlError> {
    let bundle = off(cx, move || app::bundle_id(target.pid)).await;
    let unrestricted = crate::autonomy::unrestricted();
    let wid = target.window_id;
    let claimed = core.update(cx, |c, cx| {
        let live_and_ready = same_lifetime_in(c, id, Some(initial))
            && c.displays
                .get(id)
                .is_some_and(|d| d.is_live() && !d.takeover);
        let consented = !c.autonomy.kept.contains(wid)
            && !c.displays.get(id).is_some_and(|d| d.returned.contains(&wid))
            && !windows::is_users(wid)
            && (unrestricted || !c.autonomy.protected(bundle.as_deref()));
        let handing = c.displays.list.iter().any(|d| d.is_handing_over(wid));
        // Every record of it is one the reopen found stale.
        let records: Vec<(DisplayId, crate::model::Record)> = c
            .displays
            .list
            .iter()
            .filter_map(|d| d.records.get(&wid).map(|r| (d.id, r.clone())))
            .collect();
        let only_stale = records
            .iter()
            .all(|(d, r)| r.target == target && stale.contains(&(*d, wid)));
        if !live_and_ready
            || !consented
            || handing
            || !only_stale
            || !reopened_can_return(target, tok)
        {
            return None;
        }
        // A Handover stays one, with its way home; otherwise the stale
        // record's Origin, or the display's for the app.
        let (origin, home) = records
            .iter()
            .find(|(_, r)| r.origin == Origin::HandedOver)
            .or_else(|| records.first())
            .map_or((origin, None), |(_, r)| (r.origin, r.home.clone()));
        for (d, _) in &records {
            tracing::info!(
                "launch: display {d}'s stale record of window {wid} moves to display {id} with the reopen"
            );
            c.displays.forget_on(*d, wid);
        }
        let serial = c.displays.claim_on(id, target, origin, home);
        if serial.is_some() {
            cx.notify();
        }
        Some((serial, records))
    });
    let Some((serial @ Some(_), records)) = claimed else {
        forget_reopened_if_token(target, tok);
        return Err(ControlError::failed(
            "the window was claimed or handed over to another display, or became the user's, before reopen settled",
        ));
    };
    Ok((serial, records))
}
