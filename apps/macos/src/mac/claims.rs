//! Displays and windows Agent Screen delegates to window managers that leave
//! their agent-owned resources alone. Providers own their transports. A
//! window is claimed before it moves onto a display and keeps its claim until
//! it is off every claimed display.

use agent_screen_model::claims::{
    AfterLeaving, AfterRelease, Claims, MoveClaim, MoveFor, Publication, WorkspaceReturn,
    after_leaving, move_claim,
};
use agent_screen_model::stranding::{Held, Sighting, stranded};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

pub(crate) mod gate;
pub(crate) mod providers;
pub(crate) use providers::{DisplayClaims, OwnerReservationError, WindowOwnerClaims};

static CLAIMS: Mutex<Publication> = Mutex::new(Publication::new());

/// Preserve the desired state and retry while its file snapshot is dirty.
/// Production callers stay best-effort: publication failures only log.
fn change(apply: impl FnOnce(&mut Claims) -> bool) {
    let mut claims = CLAIMS.lock();
    if let Err(error) = claims.publish(false, apply, write) {
        tracing::warn!("claims: could not publish: {error}");
    }
}

fn write(claims: &Claims) -> std::io::Result<()> {
    providers::publish(claims).map_err(std::io::Error::other)
}

/// The claims, handed to `holder` for the app's next run.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Handed {
    /// Each claimed window with its display.
    windows: Vec<(u32, u32)>,
    providers: Vec<Vec<String>>,
}

/// Claim everything as `holder` too, so no window manager takes the windows
/// while the app restarts.
pub(crate) fn hand_over(holder: u32) -> Handed {
    let claims = CLAIMS.lock();
    Handed {
        windows: claims.desired().windows().collect(),
        providers: providers::hand_over(claims.desired(), holder),
    }
}

/// Claim what the last run had claimed on `displays`, in one change, and
/// remove what it handed over.
pub(crate) fn take_back(handed: &Handed, displays: &[u32]) {
    change(|c| {
        for &display in displays {
            c.add_display(display);
        }
        for &(window, display) in &handed.windows {
            c.claim(window, display);
        }
        true
    });
    providers::take_back(&handed.providers);
}

/// Nothing takes over what `hand_over` gave after all.
pub(crate) fn drop_handed(handed: &Handed) {
    providers::take_back(&handed.providers);
}

pub(crate) fn add_display(display: u32) {
    change(|c| c.add_display(display));
}

pub(crate) fn remove_display(display: u32) {
    change(|c| c.remove_display(display));
}

/// Read the desired ownership under its lock. A provider that republishes it
/// keeps this lock through publication, the same order as [`change`], so a
/// watcher cannot publish an older snapshot after a newer change.
pub(crate) fn with_desired<T>(read: impl FnOnce(&Claims) -> T) -> T {
    read(CLAIMS.lock().desired())
}

pub(crate) fn reserve_display(name: &str, serial: u32) -> Result<DisplayClaims, String> {
    providers::reserve_display(name, serial)
}

pub(crate) fn confirm_display(
    reservations: &mut DisplayClaims,
    display: u32,
) -> Result<(), String> {
    add_display(display);
    reservations.confirm(display)
}

pub(crate) fn reserve_window_owner(
    owner_pid: i32,
) -> Result<WindowOwnerClaims, OwnerReservationError> {
    providers::reserve_window_owner(owner_pid)
}

fn online() -> Vec<(u32, crate::model::Rect)> {
    super::cg::online()
        .into_iter()
        .map(|d| (d, super::cg::display_bounds(d)))
        .collect()
}

thread_local! {
    /// Set while this thread returns a window to the user (`returning`).
    static RETURNING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Optional overall deadline capping provider confirmation waits on this thread.
    static CONFIRM_DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Whether any active claim provider requires window acknowledgement before a move.
pub(crate) fn requires_confirmation() -> bool {
    providers::requires_confirmation()
}

/// Active per-thread deadline cap for provider acknowledgement waits, if any.
pub(crate) fn confirm_deadline() -> Option<Instant> {
    CONFIRM_DEADLINE.get()
}

/// Cap provider acknowledgement waits on this thread at `deadline` (never extending
/// an existing tighter deadline). Restored when the returned guard drops.
pub(crate) fn confirm_before(deadline: Instant) -> ConfirmDeadline {
    let previous = CONFIRM_DEADLINE.get();
    let effective = previous.map_or(deadline, |existing| existing.min(deadline));
    CONFIRM_DEADLINE.set(Some(effective));
    ConfirmDeadline(previous)
}

pub(crate) struct ConfirmDeadline(Option<Instant>);

impl Drop for ConfirmDeadline {
    fn drop(&mut self) {
        CONFIRM_DEADLINE.set(self.0);
    }
}

/// Whether the moves on this thread return windows to the user.
pub(crate) fn is_returning() -> bool {
    RETURNING.get()
}

/// While the guard lives, the moves this thread makes return windows to
/// the user: none claims, and one onto a claimed display is refused
/// (`move_claim`).
pub(crate) fn returning() -> Returning {
    Returning(RETURNING.replace(true))
}

pub(crate) struct Returning(bool);

impl Drop for Returning {
    fn drop(&mut self) {
        RETURNING.set(self.0);
    }
}

/// Result of [`moving_into_claimed`], capturing the display and live
/// `claim_generation` atomically under the claims lock before provider
/// confirmation waits run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimedMove {
    Claim { display: u32, generation: u64 },
    Leave,
    Refuse,
}

/// A window about to move into `bounds`. Going onto one of the claimed
/// displays for an agent, it is claimed for it first; going there to the
/// user, the move is refused. Going anywhere else, it keeps its claim until
/// [`release_once_off`] sees it off.
pub(crate) fn moving_into(window: u32, bounds: crate::model::Rect) -> Result<MoveClaim, String> {
    moving_into_claimed(window, bounds).map(|outcome| match outcome {
        ClaimedMove::Claim { .. } => MoveClaim::Claim,
        ClaimedMove::Leave => MoveClaim::Leave,
        ClaimedMove::Refuse => MoveClaim::Refuse,
    })
}

/// Like [`moving_into`], returning the `(display, claim_generation)` acquired
/// atomically under the claims lock before provider acknowledgement waits run.
pub(crate) fn moving_into_claimed(
    window: u32,
    bounds: crate::model::Rect,
) -> Result<ClaimedMove, String> {
    let online = online();
    let purpose = if RETURNING.get() {
        MoveFor::User
    } else {
        MoveFor::Agent
    };
    let mut outcome = ClaimedMove::Leave;
    change(|c| {
        // A return refuses any frame whose middle is on a claimed display,
        // a window smaller than the display included (`Claims::claimed_at`).
        let onto = c.display_at(bounds, &online).is_some()
            || (purpose == MoveFor::User && c.claimed_at(bounds.mid(), &online));
        let decision = move_claim(purpose, onto);
        let changed = decision == MoveClaim::Claim && c.moving_into(window, bounds, &online);
        outcome = match decision {
            MoveClaim::Claim => match c.live_claim(window) {
                Some((display, generation)) => ClaimedMove::Claim {
                    display,
                    generation,
                },
                None => ClaimedMove::Refuse,
            },
            MoveClaim::Leave => ClaimedMove::Leave,
            MoveClaim::Refuse => ClaimedMove::Refuse,
        };
        changed
    });
    if outcome == ClaimedMove::Refuse {
        tracing::warn!(
            "claims: window {window} goes back to the user and would land on an Agent Display; not moved"
        );
    }
    if matches!(outcome, ClaimedMove::Claim { .. }) {
        providers::confirm_window(window)?;
    }
    Ok(outcome)
}

/// Display bounds and window frames can disagree after a layout change.
const SETTLE: Duration = Duration::from_secs(2);

/// Note a window as moving for as long as the guard lives
/// (`Claims::begin_move`). Take it before [`moving_into`], so the claim it
/// makes and the move both count.
pub(crate) fn moving(window: u32) -> Moving {
    CLAIMS.lock().begin_move(window);
    Moving(window)
}

pub(crate) struct Moving(u32);

impl Drop for Moving {
    fn drop(&mut self) {
        let window = self.0;
        change(|c| c.end_move(window));
    }
}

/// A second look is needed only for claims observed on the user's screen
/// across the grace period, with no intervening move or layout change.
pub(crate) struct Observation {
    layout: super::cg::DisplayChangeState,
    due: Vec<Sighting>,
}

/// Regather and tidy both sample the same protection state. No timer owns
/// a release. Read frames off the main thread and outside the claims lock.
pub(crate) fn observe(held: &Held) -> Option<Observation> {
    let layout = super::cg::display_change_state();
    let before = {
        let mut claims = CLAIMS.lock();
        if claims.is_dirty()
            && let Err(error) = claims.retry(write)
        {
            tracing::warn!("claims: could not publish: {error}");
        }
        if layout.reconfiguring || super::cg::displays_changed_within(SETTLE) {
            return None;
        }
        claims.desired().clone()
    };
    let ids: Vec<_> = before.windows().map(|(id, _)| id).collect();
    if ids.is_empty() {
        return None;
    }
    let screens = super::cg::screens();
    let frames = super::cg::window_frames(&ids);
    let seen = stranded(&before, held, |w| frames.get(&w).copied(), &screens);
    let mut claims = CLAIMS.lock();
    if super::cg::display_change_state() != layout {
        return None;
    }
    let due = claims.observe(layout.generation, &seen, Instant::now());
    (!due.is_empty()).then_some(Observation { layout, due })
}

impl Observation {
    /// Read holds and frames again. The final generation and reservation
    /// check runs under the same lock as every other publication.
    pub(crate) fn confirm(&self, held: &Held) {
        let before = CLAIMS.lock().desired().clone();
        let ids: Vec<_> = self.due.iter().map(|&(w, _)| w).collect();
        let screens = super::cg::screens();
        let frames = super::cg::window_frames(&ids);
        let still = stranded(&before, held, |w| frames.get(&w).copied(), &screens);
        let mut claims = CLAIMS.lock();
        if super::cg::display_change_state() != self.layout {
            return;
        }
        match claims.reconcile(&self.due, &still, write) {
            Ok(released) => {
                for window in released {
                    tracing::info!(
                        "claims: released window {window}: it sits on the user's screen, off its Agent Display"
                    );
                }
            }
            Err(error) => tracing::warn!("claims: could not publish: {error}"),
        }
    }
}

/// The display a window is claimed for, if it is claimed.
pub(crate) fn display_of(window: u32) -> Option<u32> {
    let claims = CLAIMS.lock();
    claims.desired().display_of(window)
}

/// The display with a live (non-released) claim on `window`, and its claim
/// generation. None when unclaimed or held only `UntilMoveEnds`.
pub(crate) fn live_claim(window: u32) -> Option<(u32, u64)> {
    let claims = CLAIMS.lock();
    claims.desired().live_claim(window)
}

/// Keep a main-thread ownership commit atomic with respect to moves and
/// claim changes. A pending file write or an unpublished change refuses it.
pub(crate) fn with_settled<R>(
    display: u32,
    targets: &[crate::model::WindowTarget],
    commit: impl FnOnce(Vec<u64>) -> R,
) -> Option<R> {
    let claims = CLAIMS.try_lock()?;
    if claims.is_dirty() {
        return None;
    }
    let generations = claims.desired().settled_on(display, targets)?;
    Some(commit(generations))
}

/// Whether a window that was to leave the claimed displays is off all of
/// them, by its frame in the window list. After a move that went through, it
/// looks again for up to 0.5 s, as an app or AeroSpace may take a moment to
/// put the window where it was asked. Blocking.
pub(crate) fn is_off(window: u32, moved: bool) -> bool {
    is_off_or_filed(window, moved, || false)
}

/// [`is_off`], for a window sent to an AeroSpace workspace: `filed` asks
/// AeroSpace whether the window is in that workspace, and it counts as off
/// once it is, though its frame hasn't followed yet. Blocking.
pub(crate) fn is_off_or_filed(window: u32, moved: bool, mut filed: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let online = online();
        let claimed = {
            let claims = CLAIMS.lock();
            claims.desired().claimed_bounds(&online)
        };
        let frame = super::cg::window_bounds(window);
        let decision = match after_leaving(moved, frame, &claimed, false) {
            // Asked only while the frame says it is still on: each answer
            // costs AeroSpace a refresh.
            AfterLeaving::Keep if moved => after_leaving(moved, frame, &claimed, filed()),
            decision => decision,
        };
        match decision {
            AfterLeaving::Release => return true,
            AfterLeaving::Keep if !moved || Instant::now() >= deadline => return false,
            AfterLeaving::Keep => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

/// Check both sides of publication, outside the lock. An app can show
/// its window again without changing the generation of our claim.
pub(crate) fn release_if_closed(
    display: u32,
    window: u32,
    closed: impl FnOnce() -> bool,
    after_release: impl FnOnce() -> AfterRelease,
) -> Option<bool> {
    let observed = with_desired(|c| c.generation_of(window));
    if !closed() {
        return None;
    }
    let mut released = false;
    change(|c| {
        released = c.closed_before_return(display, window, observed);
        released && observed.is_some()
    });
    if !released {
        return Some(false);
    }
    let after = after_release();
    let generation = {
        let mut claims = CLAIMS.lock();
        match claims.reconcile_return(display, window, after, write) {
            Err(error) => {
                tracing::warn!("claims: could not reconcile window {window}: {error}");
                return Some(false);
            }
            Ok(Some(done)) => return Some(done),
            Ok(None) => claims.published().generation_of(window),
        }
    };
    let ready = generation.is_some()
        && window_confirmed(window)
        && with_desired(|c| c.generation_of(window) == generation);
    (!ready).then_some(false)
}

/// After a move meant to take a window off the claimed displays: release it
/// once it is off all of them, and say whether it is. A failed move, or a
/// window still on one, keeps its claim. Blocking.
pub(crate) fn release_once_off(window: u32, moved: bool) -> bool {
    let observed = CLAIMS.lock().desired().generation_of(window);
    if !is_off(window, moved) {
        if display_of(window).is_some() {
            tracing::warn!(
                "claims: window {window} isn't seen off the Agent Displays; it stays claimed"
            );
        }
        return false;
    }
    let mut returned = false;
    change(|c| {
        returned = c.returned(window, observed);
        returned
    });
    returned
}

/// A window that stays where it is on one of the claimed displays.
pub(crate) fn claim(window: u32, display: u32) -> bool {
    claim_confirmed(window, display)
}

/// Claim a window that stays on a claimed display, and say whether the
/// claim file now names it there. False when the display isn't claimed or
/// the file couldn't be written.
pub(crate) fn claim_confirmed(window: u32, display: u32) -> bool {
    let confirmed = {
        let mut claims = CLAIMS.lock();
        if let Err(error) = claims.publish(false, |c| c.claim(window, display), write) {
            tracing::warn!("claims: could not publish: {error}");
            return false;
        }
        claims.published().display_of(window) == Some(display)
    };
    if !confirmed {
        return false;
    }
    window_confirmed(window)
}

fn window_confirmed(window: u32) -> bool {
    match providers::confirm_window(window) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("claims: window {window} is not safe to move: {error}");
            false
        }
    }
}

/// Check reservations and publish the withdrawal under one lock. Release
/// the lock before asking the window manager to file the window.
pub(crate) fn withdraw_for_workspace(window: u32) -> WorkspaceReturn {
    CLAIMS
        .lock()
        .withdraw_for_workspace(window, write)
        .unwrap_or_else(|error| {
            tracing::warn!("claims: could not withdraw window {window}: {error}");
            WorkspaceReturn::Defer
        })
}

/// A confirmed return can keep the window protected until its moves end.
pub(crate) fn release(window: u32) {
    change(|c| c.release(window));
}

/// Publish the claims again without changing their membership. File-based
/// providers use this when a window manager must reread its directory.
pub(crate) fn touch() {
    let mut claims = CLAIMS.lock();
    if (!claims.desired().is_empty() || claims.is_dirty())
        && let Err(error) = claims.publish(true, |_| false, write)
    {
        tracing::warn!("claims: republishing failed: {error}");
    }
}

/// Withdraw every provider's claim, after a panic. The window manager treats
/// what is left as the user's.
pub(crate) fn delete() {
    providers::withdraw_all();
}

/// `delete`, as the app quits: no claim file comes after it, not even from
/// a write under way on another thread. Such a write may hold `CLAIMS` or a
/// provider's own lock for as long as the disk takes, so this takes neither,
/// and waits at most `within` for a file being renamed into place.
pub(crate) fn close(within: Duration) {
    providers::close(Instant::now() + within);
}

/// Write the claims again, after a panic the app lived through removed
/// them: the window managers would lay out the agents' windows as the user's.
pub(crate) fn republish() {
    let mut claims = CLAIMS.lock();
    if let Err(error) = claims.publish(true, |_| false, write) {
        tracing::warn!("claims: could not republish: {error}");
    }
}
