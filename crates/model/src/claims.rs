//! What Agent Screen tells a window manager is its own: the displays it made
//! and the windows on them that are the agents'. `AeroSpace` leaves both alone
//! while the claim is live (the fork's AGENT-SCREEN.md, Claims).
//!
//! A window is claimed before it moves onto a claimed display and keeps its
//! claim until it is off all of them. `AeroSpace` leaves an unclaimed window
//! where its app put it once it has taken it back before, so a window
//! released while still on an Agent Display can stay there, out of sight.

use crate::host::Instant;
use crate::model::{Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use crate::stranding::{Sighting, Strandings, usable_frame};
use alloc::collections::{BTreeMap, BTreeSet};
use core::time::Duration;

pub(crate) const STRANDED_GRACE: Duration = Duration::from_secs(3);

/// A reservation alone never claims a user's window. Once claimed, a
/// window stays protected until both the claim and the last move end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Protection {
    #[default]
    Unclaimed,
    Claimed {
        display: u32,
        /// Increments on `claim`, `begin_move`, and `end_move` so frame
        /// observations across a move are treated as stale.
        generation: u64,
        /// Unique per `claim()` call; unchanged across nested moves and cleared
        /// on release or display removal.
        claim_generation: u64,
    },
    UntilMoveEnds {
        display: u32,
    },
}

impl Protection {
    fn display(self) -> Option<u32> {
        match self {
            Self::Unclaimed => None,
            Self::Claimed { display, .. } | Self::UntilMoveEnds { display } => Some(display),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Window {
    moves: usize,
    protection: Protection,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Claims {
    displays: BTreeSet<u32>,
    /// Claimed or moving windows. Only protected windows go in the file.
    windows: BTreeMap<u32, Window>,
    next_generation: u64,
}

impl Claims {
    pub const fn new() -> Self {
        Self {
            displays: BTreeSet::new(),
            windows: BTreeMap::new(),
            next_generation: 0,
        }
    }

    pub fn add_display(&mut self, display: u32) -> bool {
        self.displays.insert(display)
    }

    /// A display gone: its windows are nobody's to claim any more.
    pub fn remove_display(&mut self, display: u32) -> bool {
        let had = self.displays.remove(&display);
        self.windows.retain(|_, window| {
            if window.protection.display() == Some(display) {
                window.protection = Protection::Unclaimed;
                return window.moves > 0;
            }
            true
        });
        had
    }

    pub fn display_of(&self, window: u32) -> Option<u32> {
        self.windows.get(&window)?.protection.display()
    }

    pub fn has_display(&self, display: u32) -> bool {
        self.displays.contains(&display)
    }

    pub fn displays(&self) -> impl Iterator<Item = u32> + '_ {
        self.displays.iter().copied()
    }

    /// Claim a window going onto one of the claimed displays. A window going
    /// anywhere else isn't claimed.
    pub fn claim(&mut self, window: u32, display: u32) -> bool {
        if !self.displays.contains(&display) {
            return false;
        }
        self.next_generation += 1;
        let state = self.windows.entry(window).or_default();
        let changed = state.protection.display() != Some(display);
        state.protection = Protection::Claimed {
            display,
            generation: self.next_generation,
            claim_generation: self.next_generation,
        };
        changed
    }

    /// A move of a window begins. A claimed window's claim gets a new
    /// generation, so whatever was read of it before isn't trusted.
    pub fn begin_move(&mut self, window: u32) {
        self.windows.entry(window).or_default().moves += 1;
        self.renew(window);
    }

    /// A move of a window ended, done or not. A claimed window's claim gets
    /// a new generation: a frame read while it moved is stale.
    pub fn end_move(&mut self, window: u32) -> bool {
        let Some(state) = self.windows.get_mut(&window) else {
            return false;
        };
        state.moves = state.moves.saturating_sub(1);
        if state.moves == 0 && !matches!(state.protection, Protection::Claimed { .. }) {
            let released = state.protection.display().is_some();
            self.windows.remove(&window);
            return released;
        }
        self.renew(window);
        false
    }

    /// Whether a move of the window is under way.
    pub fn is_moving(&self, window: u32) -> bool {
        self.windows.get(&window).is_some_and(|w| w.moves > 0)
    }

    fn renew(&mut self, window: u32) {
        if let Some(Window {
            protection: Protection::Claimed { generation, .. },
            ..
        }) = self.windows.get_mut(&window)
        {
            self.next_generation += 1;
            *generation = self.next_generation;
        }
    }

    /// The display with an active (non-released) claim on `window`, and its
    /// `claim_generation` (unique per `claim()`, unchanged across nested moves).
    /// None when unclaimed or held only `UntilMoveEnds`.
    pub fn live_claim(&self, window: u32) -> Option<(u32, u64)> {
        match self.windows.get(&window)?.protection {
            Protection::Claimed {
                display,
                claim_generation,
                ..
            } => Some((display, claim_generation)),
            Protection::Unclaimed | Protection::UntilMoveEnds { .. } => None,
        }
    }

    /// The generation of a window's claim, None when it isn't claimed.
    pub fn generation_of(&self, window: u32) -> Option<u64> {
        match self.windows.get(&window)?.protection {
            Protection::Claimed { generation, .. } => Some(generation),
            Protection::Unclaimed | Protection::UntilMoveEnds { .. } => None,
        }
    }

    /// Claim generations in window-id order, only if the display protects
    /// exactly these windows and none is moving.
    pub fn settled_on(&self, display: u32, targets: &[WindowTarget]) -> Option<Vec<u64>> {
        let mut held = self.windows().filter(|&(_, id)| id == display);
        let mut generations = Vec::with_capacity(targets.len());
        for target in targets {
            let (w, _) = held.next()?;
            if w != target.window_id || self.is_moving(w) {
                return None;
            }
            generations.push(self.generation_of(w)?);
        }
        held.next().is_none().then_some(generations)
    }

    /// The protected windows in file order, with their display.
    pub fn windows(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.windows
            .iter()
            .filter_map(|(&id, window)| window.protection.display().map(|display| (id, display)))
    }

    fn protected_windows(&self) -> impl Iterator<Item = u32> + '_ {
        self.windows().map(|(id, _)| id)
    }

    /// Release a window's claim only while it is still the claim of
    /// `generation`: one made again since stays.
    pub fn release_if(&mut self, window: u32, generation: u64) -> bool {
        !self.is_moving(window)
            && self.generation_of(window) == Some(generation)
            && self.release(window)
    }

    /// An app closed the window before the return started. Never release
    /// another display's claim or a claim changed during the lookup.
    pub fn closed_before_return(
        &mut self,
        display: u32,
        window: u32,
        observed: Option<u64>,
    ) -> bool {
        self.display_of(window).is_none_or(|id| id == display)
            && !self.is_moving(window)
            && self.returned(window, observed)
    }

    /// A return confirmed off every Agent Display can finish its own move,
    /// but cannot release a claim made during the frame lookup.
    pub fn returned(&mut self, window: u32, observed: Option<u64>) -> bool {
        match self.generation_of(window) {
            None => true,
            current if current == observed => self.release(window),
            _ => false,
        }
    }

    /// The claimed display whose bounds are `target`, among the `online`
    /// displays and their bounds.
    pub fn display_at(&self, target: Rect, online: &[(u32, Rect)]) -> Option<u32> {
        online
            .iter()
            .find(|&&(display, bounds)| self.displays.contains(&display) && bounds == target)
            .map(|&(display, _)| display)
    }

    /// Whether `point` is on a claimed display among the `online` ones: a
    /// window going back to the user whose frame's middle is there would
    /// land on an Agent Display, whatever its size.
    pub fn claimed_at(&self, point: (f64, f64), online: &[(u32, Rect)]) -> bool {
        self.claimed_bounds(online)
            .iter()
            .any(|b| b.contains(point))
    }

    /// The bounds of the claimed displays among the `online` ones.
    pub fn claimed_bounds(&self, online: &[(u32, Rect)]) -> Vec<Rect> {
        online
            .iter()
            .filter(|(display, _)| self.displays.contains(display))
            .map(|&(_, bounds)| bounds)
            .collect()
    }

    /// A window about to move into `target`. Going onto a claimed display,
    /// it is claimed for that display first, and a claim for another one
    /// follows it there. Going anywhere else, it keeps the claim it has
    /// until [`after_leaving`] says it is off. True when the claims changed.
    pub fn moving_into(&mut self, window: u32, target: Rect, online: &[(u32, Rect)]) -> bool {
        self.display_at(target, online)
            .is_some_and(|display| self.claim(window, display))
    }

    pub fn release(&mut self, window: u32) -> bool {
        let Some(state) = self.windows.get_mut(&window) else {
            return false;
        };
        let Protection::Claimed { display, .. } = state.protection else {
            return false;
        };
        if state.moves > 0 {
            state.protection = Protection::UntilMoveEnds { display };
        } else {
            self.windows.remove(&window);
        }
        true
    }

    /// Nothing to claim: the claim file should not exist.
    pub fn is_empty(&self) -> bool {
        self.displays.is_empty()
    }

    /// The claim file's contents, version 1.
    pub fn to_json(&self) -> String {
        let list = |ids: &mut dyn Iterator<Item = u32>| {
            ids.map(|id| id.to_string()).collect::<Vec<_>>().join(",")
        };
        format!(
            "{{\"version\":1,\"displays\":[{}],\"windows\":[{}]}}",
            list(&mut self.displays.iter().copied()),
            list(&mut self.protected_windows())
        )
    }
}

/// What becomes of a window's claim after a move meant to take it off the
/// claimed displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterLeaving {
    /// Its frame is off every claimed display: the claim goes.
    Release,
    /// The move failed, the window is still on a claimed display, or where
    /// it is can't be read: the claim stays, so `AeroSpace` leaves the window
    /// alone instead of stranding it on a display the user can't see.
    Keep,
}

/// Whether a window that was to leave the claimed displays, with `frame`
/// now, is off them: its middle is on none of `claimed`, the way `AeroSpace`
/// places a window on a monitor. A window sent to an `AeroSpace` workspace
/// counts as off once `AeroSpace` files it there (`filed`), before its frame
/// follows: `AeroSpace` lays it out on that workspace's monitor, and a claim
/// back would pull it out of the workspace again.
pub fn after_leaving(
    moved: bool,
    frame: Option<Rect>,
    claimed: &[Rect],
    filed: bool,
) -> AfterLeaving {
    let off = frame
        .and_then(usable_frame)
        .is_some_and(|frame| !claimed.iter().any(|b| b.contains(frame.mid())));
    if moved && (off || filed) {
        AfterLeaving::Release
    } else {
        AfterLeaving::Keep
    }
}

/// Who a window move is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveFor {
    /// An agent's window, going where an agent or Agent Screen wants it.
    Agent,
    /// A window going back to the user's screen.
    User,
}

/// What a move does to a window's claim before it moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveClaim {
    /// Claim the window for the claimed display it goes onto.
    Claim,
    /// Leave the claims as they are: [`after_leaving`] decides afterwards.
    Leave,
    /// Don't move it: a window going back to the user never goes onto an
    /// Agent Display, and never gets a claim on the way.
    Refuse,
}

/// Whether a move into a display claims the window first. Only a move for
/// an agent claims. A move that returns a window to the user and would land
/// on a claimed display, as when an Agent Display became the main display,
/// is refused: claimed there, `AeroSpace` would keep the user's window out of
/// every workspace once the user's own display came back.
pub fn move_claim(purpose: MoveFor, onto_claimed: bool) -> MoveClaim {
    match (purpose, onto_claimed) {
        (MoveFor::Agent, true) => MoveClaim::Claim,
        (MoveFor::User, true) => MoveClaim::Refuse,
        (_, false) => MoveClaim::Leave,
    }
}

/// Only an unclaimed window can stay in its restored `AeroSpace` workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceReturn {
    Defer,
    Ready { previous: Option<u32> },
}

/// Desired claims survive a failed publication. Only `published` describes
/// the last successful file, so even an idempotent later operation retries
/// while desired state and that snapshot differ.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Publication {
    desired: Claims,
    published: Claims,
    strandings: Strandings,
}

impl Publication {
    pub const fn new() -> Self {
        Self {
            desired: Claims::new(),
            published: Claims::new(),
            strandings: Strandings::new(),
        }
    }

    pub fn desired(&self) -> &Claims {
        &self.desired
    }
    pub fn published(&self) -> &Claims {
        &self.published
    }

    /// Regather and tidy share one observation history. Time alone never
    /// changes protection. A second frame read must confirm each candidate.
    pub fn observe(&mut self, layout: u64, seen: &[Sighting], now: Instant) -> Vec<Sighting> {
        self.strandings.due(layout, seen, now, STRANDED_GRACE)
    }

    /// Commit only observations that still match under the publication
    /// lock. A move or a fresh claim on the same display supersedes them.
    pub fn reconcile<E>(
        &mut self,
        due: &[Sighting],
        confirmed: &[Sighting],
        persist: impl FnOnce(&Claims) -> Result<(), E>,
    ) -> Result<Vec<u32>, E> {
        let mut released = Vec::new();
        self.publish(
            false,
            |claims| {
                for &(window, generation) in due {
                    if confirmed.contains(&(window, generation))
                        && claims.release_if(window, generation)
                    {
                        released.push(window);
                    }
                }
                !released.is_empty()
            },
            persist,
        )?;
        Ok(released)
    }

    /// Starting a move changes no file membership. Its end can release a
    /// protected window, so that goes through `publish`.
    pub fn begin_move(&mut self, window: u32) {
        self.desired.begin_move(window);
    }

    /// A workspace filing needs an immediate withdrawal, never a release
    /// queued behind a move. If publication fails the command won't run,
    /// so keep protecting the window on subsequent retries too.
    pub fn withdraw_for_workspace<E>(
        &mut self,
        window: u32,
        persist: impl FnOnce(&Claims) -> Result<(), E>,
    ) -> Result<WorkspaceReturn, E> {
        if self.desired.is_moving(window) {
            return Ok(WorkspaceReturn::Defer);
        }
        let previous = self.desired.display_of(window);
        if let Err(error) = self.publish(false, |c| c.release(window), persist) {
            if let Some(display) = previous {
                self.desired.claim(window, display);
            }
            return Err(error);
        }
        Ok(WorkspaceReturn::Ready { previous })
    }

    /// Whether the last publication failed and the file lags behind.
    pub fn is_dirty(&self) -> bool {
        self.desired.displays != self.published.displays
            || self
                .desired
                .protected_windows()
                .ne(self.published.protected_windows())
    }

    /// Write the desired claims again if the file lags behind them, as
    /// after a failed write no later change retried.
    pub fn retry<E>(&mut self, persist: impl FnOnce(&Claims) -> Result<(), E>) -> Result<(), E> {
        self.publish(false, |_| false, persist)
    }

    pub fn publish<E>(
        &mut self,
        force: bool,
        apply: impl FnOnce(&mut Claims) -> bool,
        persist: impl FnOnce(&Claims) -> Result<(), E>,
    ) -> Result<(), E> {
        apply(&mut self.desired);
        if force || self.is_dirty() {
            persist(&self.desired)?;
        }
        // The file names windows, not their displays: a claimed window
        // claimed for another display leaves it as it is, and it holds the
        // new claim too. Kept stale, a Handover going home to the user
        // stand-in stage read as not claimed there and stayed put.
        self.published = self.desired.clone();
        Ok(())
    }
}

/// The claim files in `AeroSpace`'s claims folder that no running Agent
/// Screen owns: `claims/<pid>.json` of a process that died without
/// removing it, as after a kill or a crash (#288). `AeroSpace` would keep
/// leaving those displays and windows alone. `executable` says what runs
/// as a pid now, None for nothing; another app with a reused pid owns none.
pub fn stale_claim_files(
    names: &[String],
    own: u32,
    executable: impl Fn(u32) -> Option<String>,
) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            let Some(pid) = name
                .strip_suffix(".json")
                .and_then(|p| p.parse::<u32>().ok())
            else {
                return false;
            };
            pid != own && !executable(pid).is_some_and(|exe| exe.ends_with("/AgentScreen"))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    mod protection;

    #[test]
    fn only_an_agents_move_onto_a_claimed_display_claims() {
        assert_eq!(move_claim(MoveFor::Agent, true), MoveClaim::Claim);
        assert_eq!(move_claim(MoveFor::Agent, false), MoveClaim::Leave);
        assert_eq!(move_claim(MoveFor::User, false), MoveClaim::Leave);
        // Main was spare 736: giving a user window back there claimed it.
        assert_eq!(move_claim(MoveFor::User, true), MoveClaim::Refuse);
    }

    #[test]
    fn a_smaller_window_inside_a_claimed_display_is_on_it() {
        let mut claims = Claims::new();
        claims.add_display(736);
        // The built-in went after the return picked it, and spare 736 took
        // its place: an 800x600 frame there is no display's whole bounds.
        let online = [(736, Rect::new(0.0, 0.0, 1280.0, 800.0))];
        let frame = Rect::new(240.0, 100.0, 800.0, 600.0);
        assert_eq!(claims.display_at(frame, &online), None);
        assert!(claims.claimed_at(frame.mid(), &online));
        assert!(!claims.claimed_at((1500.0, 400.0), &online));
    }

    #[test]
    fn only_claim_files_of_processes_that_are_no_agent_screen_go() {
        let names: Vec<String> = [
            "10.json",
            "20.json",
            "30.json",
            "40.json",
            "notes.txt",
            "x.json",
        ]
        .map(String::from)
        .to_vec();
        let running = |pid| match pid {
            20 => Some("/Applications/Agent Screen.app/Contents/MacOS/AgentScreen".into()),
            30 => Some("/Applications/TextEdit.app/Contents/MacOS/TextEdit".into()),
            _ => None,
        };
        // 40 is this app; 10 died; 30 is another app with a reused pid.
        assert_eq!(
            stale_claim_files(&names, 40, running),
            vec!["10.json".to_string(), "30.json".to_string()]
        );
    }

    #[test]
    fn failed_display_registration_recovers_on_a_later_claim() {
        let mut state = Publication::new();
        assert!(
            state
                .publish(false, |c| c.add_display(3), |_| Err("disk full"))
                .is_err()
        );
        assert!(state.desired().has_display(3));
        assert!(!state.published().has_display(3));
        let mut file = String::new();
        state
            .publish(
                false,
                |c| c.claim(7, 3),
                |c| {
                    file = c.to_json();
                    Ok::<_, &str>(())
                },
            )
            .unwrap();
        assert_eq!(state.desired().display_of(7), Some(3));
        assert_eq!(file, r#"{"version":1,"displays":[3],"windows":[7]}"#);
        assert_eq!(state.desired(), state.published());
    }

    #[test]
    fn an_identical_claim_retries_after_failure_and_keeps_the_published_snapshot() {
        let mut state = Publication::new();
        state
            .publish(false, |c| c.add_display(3), |_| Ok::<_, &str>(()))
            .unwrap();
        let file = state.published().to_json();
        assert!(
            state
                .publish(false, |c| c.claim(7, 3), |_| Err("disk full"))
                .is_err()
        );
        assert_eq!(state.desired().display_of(7), Some(3));
        assert_eq!(state.published().to_json(), file);
        let mut writes = 0;
        state
            .publish(
                false,
                |c| c.claim(7, 3),
                |_| {
                    writes += 1;
                    Ok::<_, &str>(())
                },
            )
            .unwrap();
        assert_eq!(writes, 1);
        assert_eq!(state.published().display_of(7), Some(3));
    }

    #[test]
    fn failed_removal_and_forced_flush_can_retry_without_losing_desired_state() {
        let mut state = Publication::new();
        state
            .publish(false, |c| c.add_display(3), |_| Ok::<_, &str>(()))
            .unwrap();
        assert!(
            state
                .publish(false, |c| c.remove_display(3), |_| Err("unlink failed"))
                .is_err()
        );
        assert!(!state.desired().has_display(3));
        assert!(state.published().has_display(3));
        state
            .publish(false, |c| c.remove_display(3), |_| Ok::<_, &str>(()))
            .unwrap();
        assert!(!state.published().has_display(3));
        assert!(
            state
                .publish(true, |_| false, |_| Err("forced retry failed"))
                .is_err()
        );
        let mut writes = 0;
        state
            .publish(
                true,
                |_| false,
                |_| {
                    writes += 1;
                    Ok::<_, &str>(())
                },
            )
            .unwrap();
        assert_eq!(writes, 1);
    }

    #[test]
    fn claims_only_windows_going_onto_its_displays() {
        let mut claims = Claims::default();
        assert!(!claims.claim(7, 3));
        claims.add_display(3);
        assert!(claims.claim(7, 3));
        assert!(!claims.claim(7, 3));
        assert_eq!(claims.display_of(7), Some(3));
        assert_eq!(
            claims.to_json(),
            r#"{"version":1,"displays":[3],"windows":[7]}"#
        );
    }

    const AGENT: Rect = Rect::new(5000.0, 0.0, 1280.0, 800.0);
    const OTHER_AGENT: Rect = Rect::new(7000.0, 0.0, 1280.0, 800.0);
    const USER: Rect = Rect::new(0.0, 0.0, 1728.0, 1117.0);
    const ONLINE: [(u32, Rect); 3] = [(1, USER), (3, AGENT), (4, OTHER_AGENT)];

    fn claimed_on_3() -> Claims {
        let mut claims = Claims::default();
        claims.add_display(3);
        claims.add_display(4);
        claims.claim(7, 3);
        claims
    }

    #[test]
    fn a_window_leaving_for_the_users_screen_keeps_its_claim_on_the_way() {
        let mut claims = claimed_on_3();
        assert!(!claims.moving_into(7, USER, &ONLINE));
        assert_eq!(claims.display_of(7), Some(3));
    }

    #[test]
    fn a_window_moving_between_agent_displays_takes_its_claim_along() {
        let mut claims = claimed_on_3();
        assert!(claims.moving_into(7, OTHER_AGENT, &ONLINE));
        assert_eq!(claims.display_of(7), Some(4));
        // A window not claimed yet is claimed before it goes onto one.
        assert!(claims.moving_into(8, AGENT, &ONLINE));
        assert_eq!(claims.display_of(8), Some(3));
    }

    #[test]
    fn a_window_that_made_it_off_every_agent_display_is_released() {
        let claims = claimed_on_3();
        let claimed = claims.claimed_bounds(&ONLINE);
        assert_eq!(claimed, vec![AGENT, OTHER_AGENT]);
        let home = Rect::new(100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(true, Some(home), &claimed, false),
            AfterLeaving::Release
        );
    }

    #[test]
    fn a_failed_move_keeps_the_claim() {
        let claimed = claimed_on_3().claimed_bounds(&ONLINE);
        let still = Rect::new(5100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(false, Some(still), &claimed, false),
            AfterLeaving::Keep
        );
        // Even when the window ended up off by some other means: the move
        // didn't say so.
        let home = Rect::new(100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(false, Some(home), &claimed, false),
            AfterLeaving::Keep
        );
    }

    #[test]
    fn a_window_moved_but_still_on_an_agent_display_keeps_its_claim() {
        let claimed = claimed_on_3().claimed_bounds(&ONLINE);
        // The app put it back where it was.
        let back = Rect::new(5100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(true, Some(back), &claimed, false),
            AfterLeaving::Keep
        );
        // Or it landed on the other Agent Display.
        let other = Rect::new(7100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(true, Some(other), &claimed, false),
            AfterLeaving::Keep
        );
        // Hanging over the user's screen with its middle still on the display.
        let straddling = Rect::new(4500.0, 100.0, 1200.0, 600.0);
        assert_eq!(
            after_leaving(true, Some(straddling), &claimed, false),
            AfterLeaving::Keep
        );
    }

    #[test]
    fn missing_or_invalid_window_bounds_keep_the_claim_after_a_move() {
        let claimed = claimed_on_3().claimed_bounds(&ONLINE);
        for frame in [
            None,
            // The window list returns an empty rect when bounds fail to parse.
            Some(Rect::new(0.0, 0.0, 0.0, 0.0)),
            Some(Rect::new(100.0, 100.0, 0.0, 600.0)),
            Some(Rect::new(100.0, 100.0, 800.0, 0.0)),
            Some(Rect::new(100.0, 100.0, -1.0, 600.0)),
            Some(Rect::new(f64::NAN, 100.0, 800.0, 600.0)),
        ] {
            assert_eq!(
                after_leaving(true, frame, &claimed, false),
                AfterLeaving::Keep,
                "{frame:?}"
            );
        }
    }

    #[test]
    fn a_window_aerospace_filed_in_its_workspace_is_off_before_its_frame_moves() {
        let claimed = claimed_on_3().claimed_bounds(&ONLINE);
        let still = Rect::new(5100.0, 100.0, 800.0, 600.0);
        assert_eq!(
            after_leaving(true, Some(still), &claimed, true),
            AfterLeaving::Release
        );
        // The command failed: whatever AeroSpace says, the move didn't go.
        assert_eq!(
            after_leaving(false, Some(still), &claimed, true),
            AfterLeaving::Keep
        );
    }
}
