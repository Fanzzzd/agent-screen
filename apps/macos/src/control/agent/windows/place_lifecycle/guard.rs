//! Keeps a window on its Agent Display while other layouts settle, after a
//! placement or a real input gesture.

use super::gesture::{Escape, Gesture};
use super::{MoveAuth, ReopenCheck, held, place_once_for_lifetime};
use crate::control::agent::windows::reopen::{
    forget_reopened_for_pid, forget_reopened_if_token, keep_reopened_with_user,
    reopened_can_return, reopened_user_took_for,
};
use crate::control::off;
use crate::core::Core;
use crate::loan::{Baseline, GestureMark, Permit};
use crate::mac::{cg, windows};
use crate::model::{Display, DisplayId, DisplayKind, Displays, WindowTarget};
use agent_screen_model::containment::{End, Policy, REAL_INPUT_WATCH, Sight, Step, Watch};
use gpui::{App, AsyncApp, Entity};
use std::time::{Duration, Instant};

/// Watch a window just placed for 3 s more, and place it again if it leaves
/// the display. AeroSpace files a window that opened on the user's screen in
/// their workspace, and a layout pass that began before the window moved
/// puts it back there, a second or more later when the pass is slow. Nothing
/// moves it again after that, so it would stay on the user's screen. Stops
/// once the user takes the window back.
pub(in crate::control::agent) fn guard_placed_with(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    move_auth: Option<MoveAuth>,
    request_seq: Option<u64>,
    reopen_token: Option<u64>,
    cx: &mut AsyncApp,
) {
    let Some((initial, expected_serial)) = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .filter(|d| d.is_live())
            .map(|d| ((d.kind, d.lifetime), d.record_serial(target.window_id)))
    }) else {
        return;
    };
    let gestures = GestureMark::now(target.window_id);
    let guard = Guard {
        core: core.clone(),
        target,
        id,
        move_auth: Some(MoveAuth::Guard {
            auth: move_auth.map(Box::new),
            gestures: gestures.clone(),
        }),
        gestures,
        request_seq,
        reopen_token,
        initial,
        expected_serial,
        gesture: None,
    };
    cx.spawn(async move |cx: &mut AsyncApp| guard.watch(cx).await)
        .detach();
}

/// Watch the windows real input `request` went to for 3 s, and put back
/// one that leaves the display because of it, as when a click makes an app
/// resize its window onto the user's screen. The user's first touch of the
/// mouse or keyboard ends the watch, and the window stays where it is.
/// Without a `baseline`, no input went out or it was the user's own window.
pub(crate) fn guard_after_real_input(
    core: &Entity<Core>,
    request: u64,
    baseline: Option<Baseline>,
    cx: &mut App,
) {
    let Some(baseline) = baseline else {
        return;
    };
    let since = Instant::now();
    for window in baseline.windows {
        let target = window.target;
        let permit = window.permit.until(since + REAL_INPUT_WATCH);
        let guard = Guard {
            core: core.clone(),
            target,
            id: baseline.display,
            move_auth: Some(MoveAuth::RealInput(permit.clone())),
            gestures: permit.gestures().clone(),
            request_seq: None,
            reopen_token: None,
            initial: baseline.lifetime,
            expected_serial: window.record,
            gesture: Some(Gesture {
                request,
                before: window.before,
                recorded: window.record.is_some(),
                permit,
                since,
            }),
        };
        cx.spawn(async move |cx: &mut AsyncApp| guard.watch(cx).await)
            .detach();
    }
}

/// Whether live display `d` still holds `target` as it did when the watch
/// began: the same display lifetime and the same record of the same window.
/// `serial` is None for a window it did not hold; only `log_only` watches go
/// on for one, and only while it still doesn't.
fn same_holding<H>(
    d: &Display<H>,
    target: WindowTarget,
    lifetime: (DisplayKind, u64),
    serial: Option<u64>,
    log_only: bool,
) -> bool {
    (d.kind, d.lifetime) == lifetime
        && d.is_live()
        && !d.is_handing_over(target.window_id)
        && !d.returned.contains(&target.window_id)
        && d.settled_serial(target) == serial
        && (serial.is_some() || log_only)
}

/// What a look finds before it looks for the window. A later gesture takes
/// the window over from this watch. After real input a
/// Takeover counts even once it has ended: the user had the window.
fn sight_unseen(
    gestures: &GestureMark,
    permit: Option<&Permit>,
    displays_changing: bool,
) -> Option<Sight> {
    if gestures.superseded() {
        return Some(Sight::Gone);
    }
    if permit.is_some_and(Permit::taken_over) {
        return Some(Sight::Takeover);
    }
    // While another display comes or goes, this one moves and its
    // windows follow a moment apart: the window only seems to have
    // left. Putting it back then would put it on another display.
    displays_changing.then_some(Sight::DisplaysChanging)
}

/// Mark `target` as left on display `id`, if it still has the record `serial`
/// there. Another process's window with the same number keeps its record.
fn mark_left<H>(
    displays: &mut Displays<H>,
    id: DisplayId,
    target: WindowTarget,
    serial: Option<u64>,
) {
    let recorded = displays.get(id).and_then(|d| d.settled_serial(target));
    if recorded.is_some() && recorded == serial {
        displays.mark_left_on(id, target.window_id, true);
    }
}

struct Guard {
    core: Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    move_auth: Option<MoveAuth>,
    gestures: GestureMark,
    request_seq: Option<u64>,
    reopen_token: Option<u64>,
    initial: (DisplayKind, u64),
    expected_serial: Option<u64>,
    /// The real input this watch follows. None after a placement.
    gesture: Option<Gesture>,
}

impl Guard {
    /// Whether this window is still recorded on the same live display for this
    /// placement, and whether the display is currently in Takeover. Checks
    /// display record ownership before touching reopen state (#413).
    fn ownership(&self, c: &Core) -> (bool, bool) {
        let (target, id) = (self.target, self.id);
        if self
            .request_seq
            .is_some_and(|s| !c.is_current_window_request(id, s))
        {
            return (false, false);
        }
        if self.gestures.superseded() {
            return (false, false);
        }
        let gesture = self.gesture.as_ref();
        let taken_over = gesture.is_some_and(|g| g.permit.taken_over());
        let log_only = gesture.is_some_and(|g| !g.recorded);
        let serial = self.expected_serial;
        c.displays.get(id).map_or((false, false), |d| {
            let live = same_holding(d, target, self.initial, serial, log_only)
                && self
                    .reopen_token
                    .is_none_or(|tok| reopened_can_return(target, tok));
            (live, d.takeover || taken_over)
        })
    }

    fn still_ours(&self, c: &Core) -> bool {
        matches!(self.ownership(c), (true, false))
    }

    async fn watch(&self, cx: &mut AsyncApp) {
        let mut watch = Watch::new(if self.gesture.is_some() {
            Policy::RealInput
        } else {
            Policy::Placement
        });
        while let Some(wait) = watch.next_look() {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let sight = self.look(cx).await;
            let end = match watch.step(sight, self.user_still(cx).await) {
                Step::Wait if self.expired() => return,
                Step::Wait => continue,
                Step::PutBack if self.expired() => End::Settled,
                Step::PutBack => {
                    if let Some(gesture) = &self.gesture {
                        let escape = Escape::read(gesture, self.target, cx).await;
                        if !gesture.recorded {
                            escape.log(gesture, self.target, "unrecorded".into(), cx);
                            return;
                        }
                        let action = format!("put_back_{}", watch.put_backs());
                        escape.log(gesture, self.target, action, cx);
                    }
                    match self.put_back(cx).await {
                        Some(end) => end,
                        None => continue,
                    }
                }
                Step::End(end) => end,
            };
            if sight == Sight::Away {
                self.leave_with_user(end, cx).await;
            }
            return;
        }
    }

    async fn user_still(&self, cx: &AsyncApp) -> bool {
        let Some(gesture) = &self.gesture else {
            return true;
        };
        let permit = gesture.permit.clone();
        off(cx, move || permit.undisturbed()).await
    }

    /// Whether the time to put the window back after real input is over. A
    /// placement's watch counts its looks alone.
    fn expired(&self) -> bool {
        self.gesture.as_ref().is_some_and(|g| g.permit.expired())
    }

    async fn may_move(&self, cx: &AsyncApp) -> bool {
        let Some(auth) = self.move_auth.clone() else {
            return true;
        };
        let window = self.target.window_id;
        off(cx, move || auth.allowed_now(window)).await
    }

    /// Real input's window is off its display and this watch leaves it
    /// there. One the user acted on, or that keeps leaving, is a stray from
    /// then on, so a later regather doesn't pull it from under the user.
    async fn leave_with_user(&self, end: End, cx: &mut AsyncApp) {
        let (action, stray) = match end {
            End::UserActed => ("left_user_acted", true),
            End::KeepsLeaving => ("left_keeps_leaving", true),
            End::Settled => ("left_watch_over", false),
            End::NotOurs | End::Takeover => return,
        };
        let Some(gesture) = &self.gesture else {
            return;
        };
        let ours = self.core.update(cx, |c, cx| {
            let ours = self.still_ours(c);
            if ours && stray {
                mark_left(&mut c.displays, self.id, self.target, self.expected_serial);
                cx.notify();
            }
            ours
        });
        if ours {
            let escape = Escape::read(gesture, self.target, cx).await;
            escape.log(gesture, self.target, action.into(), cx);
        }
    }

    async fn look(&self, cx: &mut AsyncApp) -> Sight {
        let permit = self.gesture.as_ref().map(|g| &g.permit);
        let displays_changing = cg::displays_changed_within(Duration::from_millis(1000));
        if let Some(sight) = sight_unseen(&self.gestures, permit, displays_changing) {
            return sight;
        }
        let (target, reopen_token) = (self.target, self.reopen_token);
        // Ended, replaced, taken back by the user, superseded by a newer
        // placement/Hand Over, or closed: no longer ours to keep.
        let (same_live_recorded, in_takeover) = self.core.read_with(cx, |c, _| self.ownership(c));
        if !same_live_recorded {
            return Sight::Gone;
        }
        // Match both numeric window ID AND PID so a recycled window ID
        // belonging to another process is never mistaken for `target` (#413).
        let (on_screen_found, exists_anywhere) = off(cx, move || {
            let found = windows::find(target.window_id).is_some_and(|w| w.target == target);
            let anywhere = found
                || cg::listed(target.window_id).is_some_and(|w| w.pid == target.pid)
                || cg::all_windows().iter().any(|w| w.target == target);
            (found, anywhere)
        })
        .await;
        if !on_screen_found {
            if !exists_anywhere {
                if let Some(tok) = reopen_token {
                    forget_reopened_if_token(target, tok);
                } else {
                    forget_reopened_for_pid(target);
                }
            }
            return Sight::Gone;
        }
        if in_takeover {
            return Sight::Takeover;
        }
        // Displays move as others come and go, and their windows a
        // moment apart, so a window may seem to sit on the display next
        // door. Only one on the user's screen has really left.
        // AeroSpace that tiles agent displays may still hide it there.
        let (on_virtual, aerospace_tiles) = off(cx, move || {
            (
                windows::physical_display_of(target).is_some(),
                !crate::mac::aerospace::ignores_now()
                    && crate::mac::aerospace::AeroSpace::current().is_some(),
            )
        })
        .await;
        // After real input only the frame counts: asking AeroSpace at every
        // look costs a process, and a failed answer would read as an escape.
        if (on_virtual && (!aerospace_tiles || self.gesture.is_some()))
            || held(target, self.id, cx).await
        {
            Sight::Home
        } else {
            Sight::Away
        }
    }

    /// Put the window back. Some when the watch is over instead.
    async fn put_back(&self, cx: &mut AsyncApp) -> Option<End> {
        let (target, id) = (self.target, self.id);
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        let Some(now) = off(cx, move || {
            windows::find(target.window_id)
                .filter(|w| w.target == target)
                .map(|w| (w.app, w.bounds))
        })
        .await
        else {
            return Some(End::NotOurs);
        };
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        if !self.may_move(cx).await {
            return Some(if self.expired() {
                End::Settled
            } else {
                End::UserActed
            });
        }
        if !self.core.read_with(cx, |c, _| self.still_ours(c)) {
            return None;
        }
        // A reopened window the user has since activated or used stays
        // with them, and stops being this display's.
        if let Some(tok) = self.reopen_token
            && off(cx, move || reopened_user_took_for(target, Some(tok))).await
        {
            return self.keep_with_user(cx).then_some(End::NotOurs);
        }
        if self.gesture.is_none() {
            tracing::info!(
                "window {} left display {id} after placing, for {now:?}; placing again",
                target.window_id,
            );
        }
        let w = target.window_id;
        let token = self.core.update(cx, |c, _| c.displays.turns.placing(w));
        let placed = place_once_for_lifetime(
            &self.core,
            target,
            id,
            Some(self.initial),
            self.move_auth.clone(),
            None,
            self.request_seq,
            self.expected_serial,
            None,
            self.reopen_token
                .map(ReopenCheck::Token)
                .unwrap_or(ReopenCheck::None),
            cx,
        )
        .await;
        self.core
            .update(cx, |c, _| c.displays.turns.placed(w, token));
        if let Err(why) = &placed
            && self.gesture.is_some()
        {
            tracing::info!("window {w} could not go back to display {id} after real input: {why}");
        }
        if placed.is_err()
            && let Some(tok) = self.reopen_token
            && off(cx, move || {
                !reopened_can_return(target, tok) || reopened_user_took_for(target, Some(tok))
            })
            .await
        {
            return Some(End::NotOurs);
        }
        None
    }

    /// Checks the live location and commits `keep_reopened_with_user`
    /// atomically while holding both `Core` and the per-window lane lock
    /// (#413). True when the window stays with the user.
    fn keep_with_user(&self, cx: &mut AsyncApp) -> bool {
        let (target, id) = (self.target, self.id);
        let committed = self.core.update(cx, |c, cx| {
            windows::try_in_window_lane(target.window_id, || {
                if self.still_ours(c)
                    && windows::confirmed_on_user_display(target)
                    && self.still_ours(c)
                {
                    keep_reopened_with_user(c, id, target);
                    cx.notify();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false)
        });
        if committed {
            tracing::info!(
                "window {} left display {id} after placing; the user has used its app since the reopen, so it stays with them",
                target.window_id,
            );
        }
        committed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::input::Forwarder;
    use crate::model::{DEFAULT_SIZE, EndReason, Origin, Owner};
    use agent_screen_model::takeover_end::Takeover;

    const WINDOW: WindowTarget = WindowTarget {
        pid: 40,
        window_id: 701,
    };

    fn add(displays: &mut Displays<()>) {
        let owner = Owner {
            session_key: "session".into(),
            client: "Codex".into(),
            title: "Task".into(),
            connection: 1,
        };
        displays.add(7, "Task".into(), DEFAULT_SIZE, Some(owner), ());
    }

    fn claim(displays: &mut Displays<()>) {
        let d = displays.get_mut(7).unwrap();
        d.claim(WINDOW, Origin::Launched, None);
    }

    /// The window's record as a loan reads it, and whether a later state of
    /// the display still has it.
    fn holding(displays: &Displays<()>) -> (Option<u64>, impl Fn(&Displays<()>) -> bool + use<>) {
        let d = displays.get(7).unwrap();
        let lifetime = (d.kind, d.lifetime);
        let serial = d.settled_serial(WINDOW);
        let same = move |now: &Displays<()>| {
            now.get(7)
                .is_some_and(|d| same_holding(d, WINDOW, lifetime, serial, serial.is_none()))
        };
        (serial, same)
    }

    #[test]
    fn a_window_recorded_again_since_the_baseline_is_not_moved() {
        let mut displays = Displays::default();
        add(&mut displays);
        claim(&mut displays);
        let (serial, same) = holding(&displays);
        assert!(serial.is_some());
        assert!(same(&displays));
        displays.get_mut(7).unwrap().forget(WINDOW.window_id);
        assert!(!same(&displays));
        claim(&mut displays);
        assert!(!same(&displays), "a new record is another ownership");
    }

    #[test]
    fn a_display_that_ended_since_the_baseline_takes_no_window_back() {
        let mut displays = Displays::default();
        add(&mut displays);
        claim(&mut displays);
        let (_, same) = holding(&displays);
        assert!(displays.end(7, EndReason::Finished));
        assert!(!same(&displays));
        displays.remove(7);
        add(&mut displays);
        claim(&mut displays);
        assert!(!same(&displays), "the display's number was used again");
    }

    #[test]
    fn a_window_recorded_only_after_the_baseline_is_not_adopted() {
        let mut displays = Displays::default();
        add(&mut displays);
        let (serial, same) = holding(&displays);
        assert_eq!(serial, None);
        assert!(same(&displays));
        claim(&mut displays);
        assert!(!same(&displays));
    }

    #[test]
    fn a_window_forgotten_before_the_baseline_is_still_watched_for_the_log() {
        let mut displays = Displays::default();
        add(&mut displays);
        claim(&mut displays);
        displays.get_mut(7).unwrap().forget(WINDOW.window_id);
        let (serial, same) = holding(&displays);
        assert_eq!(serial, None);
        assert!(same(&displays));
    }

    #[test]
    fn a_record_of_a_process_that_reused_the_window_number_is_not_the_windows() {
        let recycled = WindowTarget { pid: 41, ..WINDOW };
        let mut displays = Displays::default();
        add(&mut displays);
        let d = displays.get_mut(7).unwrap();
        d.claim(recycled, Origin::Launched, None);
        let (lifetime, serial) = ((d.kind, d.lifetime), d.record_serial(WINDOW.window_id));
        assert!(serial.is_some());
        assert!(same_holding(d, recycled, lifetime, serial, false));
        assert!(!same_holding(d, WINDOW, lifetime, serial, false));
        let (serial, same) = holding(&displays);
        assert_eq!(serial, None, "the clicked window is not recorded");
        assert!(same(&displays), "so it is watched for the log only");
    }

    #[test]
    fn a_placement_ends_with_the_windows_record() {
        let mut displays = Displays::default();
        add(&mut displays);
        let d = displays.get(7).unwrap();
        assert!(!same_holding(d, WINDOW, (d.kind, d.lifetime), None, false));
    }

    #[test]
    fn a_takeover_between_two_looks_ends_the_watch() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder.clone(), 701_101);
        assert_eq!(sight_unseen(permit.gestures(), Some(&permit), false), None);
        forwarder.takeover(Takeover { on: true, epoch: 1 });
        forwarder.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        for displays_changing in [false, true] {
            let sight = sight_unseen(permit.gestures(), Some(&permit), displays_changing);
            assert_eq!(sight, Some(Sight::Takeover));
            let mut watch = Watch::new(Policy::RealInput);
            assert!(watch.next_look().is_some());
            let step = watch.step(Sight::Takeover, true);
            assert_eq!(step, Step::End(End::Takeover));
        }
    }

    #[test]
    fn a_placement_waits_out_changing_displays() {
        let gestures = GestureMark::now(701_102);
        assert_eq!(sight_unseen(&gestures, None, false), None);
        let changing = sight_unseen(&gestures, None, true);
        assert_eq!(changing, Some(Sight::DisplaysChanging));
    }

    #[test]
    fn a_gesture_ends_the_guard_of_an_earlier_placement_and_its_writes() {
        const PLACED: u32 = 701_103;
        let guard = |window| {
            let gestures = GestureMark::now(window);
            let auth = MoveAuth::Guard {
                auth: None,
                gestures: gestures.clone(),
            };
            (gestures, auth)
        };
        let (earlier, write) = guard(PLACED);
        let (other, other_write) = guard(701_104);
        assert_eq!(sight_unseen(&earlier, None, false), None);
        assert!(write.allowed_now(PLACED));

        let gesture = Permit::for_test(Forwarder::for_display(701), PLACED);
        assert!(!write.allowed_now(PLACED), "a pending write stops");
        for displays_changing in [false, true] {
            let sight = sight_unseen(&earlier, None, displays_changing);
            assert_eq!(sight, Some(Sight::Gone));
            let mut watch = Watch::new(Policy::Placement);
            assert!(watch.next_look().is_some());
            assert_eq!(watch.step(Sight::Gone, true), Step::End(End::NotOurs));
        }
        assert_eq!(sight_unseen(&other, None, false), None);
        assert!(other_write.allowed_now(701_104));

        drop(gesture);
        assert!(!write.allowed_now(PLACED), "and not once its watch is over");
        let (later, later_write) = guard(PLACED);
        assert_eq!(sight_unseen(&later, None, false), None);
        assert!(
            later_write.allowed_now(PLACED),
            "a new placement is guarded"
        );
    }

    #[test]
    fn leaving_a_window_with_the_user_marks_only_its_own_record() {
        let recycled = WindowTarget { pid: 41, ..WINDOW };
        let mut displays = Displays::default();
        add(&mut displays);
        claim(&mut displays);
        let serial = displays.get(7).unwrap().settled_serial(WINDOW);
        let left = |displays: &Displays<()>| {
            let record = &displays.get(7).unwrap().records[&WINDOW.window_id];
            record.left
        };
        mark_left(&mut displays, 7, recycled, None);
        assert!(!left(&displays), "an unrecorded watch marks nothing");
        mark_left(&mut displays, 7, recycled, serial);
        assert!(!left(&displays), "nor does one of another process");
        mark_left(&mut displays, 7, WINDOW, serial.map(|serial| serial + 1));
        assert!(!left(&displays), "nor one of another record");
        mark_left(&mut displays, 7, WINDOW, serial);
        assert!(left(&displays));
    }
}
