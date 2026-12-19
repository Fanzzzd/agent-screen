//! The claim file: tells AeroSpace which displays Agent Screen made and which
//! windows on them are the agents', so it leaves them alone (the fork's
//! AGENT-SCREEN.md, Claims). A window is claimed before it moves onto a display
//! and released once it is off every claimed display, so AeroSpace never lays
//! it out between. A window that doesn't make it off keeps its claim:
//! AeroSpace leaves an unclaimed window its app keeps on an Agent Display
//! where it is, out of the user's sight. Without the file, AeroSpace guesses
//! from where windows are.

use agent_screen_model::claims::{
    AfterLeaving, Claims, MoveClaim, MoveFor, Publication, WorkspaceReturn, after_leaving,
    move_claim,
};
use agent_screen_model::stranding::{Held, Sighting, stranded};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

static CLAIMS: Mutex<Publication> = Mutex::new(Publication::new());

fn path() -> std::path::PathBuf {
    dirs::data_dir()
        .unwrap_or_default()
        .join("AeroSpace/claims")
        .join(format!("{}.json", std::process::id()))
}

/// Preserve the desired state and retry while its file snapshot is dirty.
/// Production callers stay best-effort: publication failures only log.
fn change(apply: impl FnOnce(&mut Claims) -> bool) {
    let mut claims = CLAIMS.lock();
    if let Err(error) = claims.publish(false, apply, write) {
        tracing::warn!("claims: could not write {}: {error}", path().display());
    }
}

fn write(claims: &Claims) -> std::io::Result<()> {
    if cfg!(debug_assertions) && std::env::var("AGENTSCREEN_NO_CLAIMS").as_deref() == Ok("1") {
        return Ok(());
    }
    crate::mac::omniwm::sync_from_claims(claims);
    if crate::mac::aerospace::AeroSpace::current().is_none() {
        return Ok(());
    }
    write_at(claims, &path())
}

fn write_at(claims: &Claims, path: &std::path::Path) -> std::io::Result<()> {
    if claims.is_empty() {
        return match fs_err::remove_file(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    fs_err::write(&temporary, claims.to_json())?;
    fs_err::rename(&temporary, path)
}

pub(crate) fn add_display(display: u32) {
    change(|c| c.add_display(display));
}

pub(crate) fn remove_display(display: u32) {
    change(|c| c.remove_display(display));
}

/// Give the `OmniWM` producer the current ownership without writing AeroSpace's file.
pub(crate) fn omniwm_sync() {
    let claims = CLAIMS.lock().desired().clone();
    crate::mac::omniwm::sync_from_claims(&claims);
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
}

/// While the guard lives, the moves this thread makes return windows to
/// the user: none claims, and one onto a claimed display is refused
/// (`move_claim`).
/// Whether the moves on this thread return windows to the user.
pub(crate) fn is_returning() -> bool {
    RETURNING.get()
}

pub(crate) fn returning() -> Returning {
    Returning(RETURNING.replace(true))
}

pub(crate) struct Returning(bool);

impl Drop for Returning {
    fn drop(&mut self) {
        RETURNING.set(self.0);
    }
}

/// A window about to move into `bounds`. Going onto one of the claimed
/// displays for an agent, it is claimed for it first; going there to the
/// user, the move is refused. Going anywhere else, it keeps its claim until
/// [`release_once_off`] sees it off.
pub(crate) fn moving_into(window: u32, bounds: crate::model::Rect) -> Result<MoveClaim, String> {
    let online = online();
    let purpose = if RETURNING.get() {
        MoveFor::User
    } else {
        MoveFor::Agent
    };
    let mut decision = MoveClaim::Leave;
    change(|c| {
        // A return refuses any frame whose middle is on a claimed display,
        // a window smaller than the display included (`Claims::claimed_at`).
        let onto = c.display_at(bounds, &online).is_some()
            || (purpose == MoveFor::User && c.claimed_at(bounds.mid(), &online));
        decision = move_claim(purpose, onto);
        decision == MoveClaim::Claim && c.moving_into(window, bounds, &online)
    });
    if decision == MoveClaim::Refuse {
        tracing::warn!(
            "claims: window {window} goes back to the user and would land on an Agent Display; not moved"
        );
    }
    if decision == MoveClaim::Claim {
        crate::mac::omniwm::wait_window(window)?;
    }
    Ok(decision)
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
            tracing::warn!("claims: could not write {}: {error}", path().display());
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
            Err(error) => tracing::warn!("claims: could not write {}: {error}", path().display()),
        }
    }
}

/// The display a window is claimed for, if it is claimed.
pub(crate) fn display_of(window: u32) -> Option<u32> {
    let claims = CLAIMS.lock();
    claims.desired().display_of(window)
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
    let mut claimed = false;
    change(|c| {
        claimed = c.claim(window, display);
        claimed
    });
    if !claimed {
        return true;
    }
    match crate::mac::omniwm::wait_window(window) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("claims: window {window} is not safe to move: {error}");
            false
        }
    }
}

/// Claim a window that stays on a claimed display, and say whether the
/// claim file now names it there. False when the display isn't claimed or
/// the file couldn't be written.
pub(crate) fn claim_confirmed(window: u32, display: u32) -> bool {
    let confirmed = {
        let mut claims = CLAIMS.lock();
        if let Err(error) = claims.publish(false, |c| c.claim(window, display), write) {
            tracing::warn!("claims: could not write {}: {error}", path().display());
            return false;
        }
        claims.published().display_of(window) == Some(display)
    };
    if !confirmed {
        return false;
    }
    match crate::mac::omniwm::wait_window(window) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("claims: window {window} is not safe to move: {error}");
            false
        }
    }
}

/// Check reservations and publish the withdrawal under one lock. Release
/// the lock before asking AeroSpace to file the window.
pub(crate) fn withdraw_for_workspace(window: u32) -> WorkspaceReturn {
    CLAIMS
        .lock()
        .withdraw_for_workspace(window, write)
        .unwrap_or_else(|error| {
            tracing::warn!("claims: could not withdraw window {window} for AeroSpace: {error}");
            WorkspaceReturn::Defer
        })
}

/// A confirmed return can keep the window protected until its moves end.
pub(crate) fn release(window: u32) {
    change(|c| c.release(window));
}

/// Write the claim file again as it is: AeroSpace refreshes when its
/// directory changes, reading the claims first.
pub(crate) fn touch() {
    let mut claims = CLAIMS.lock();
    if (!claims.desired().is_empty() || claims.is_dirty())
        && let Err(error) = claims.publish(true, |_| false, write)
    {
        tracing::warn!("claims: rewriting the claim file failed: {error}");
    }
}

/// On quit: AeroSpace lays out what is left as the user's.
pub(crate) fn delete() {
    if let Err(error) = fs_err::remove_file(path())
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("claims: removing the claim file failed: {error}");
    }
}

/// Remove the claim files of Agent Screens that died without removing
/// their own, as after a kill or a crash. At start.
pub(crate) fn sweep_dead() {
    let own = path();
    let Some(dir) = own.parent() else {
        return;
    };
    let Ok(entries) = fs_err::read_dir(dir) else {
        return;
    };
    let names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    let stale = agent_screen_model::claims::stale_claim_files(&names, std::process::id(), |pid| {
        agent_screen_mcp::process::identity(i64::from(pid)).map(|i| i.executable)
    });
    for name in stale {
        if fs_err::remove_file(dir.join(&name)).is_ok() {
            tracing::info!("claims: removed {name}, left by an Agent Screen that is gone");
        }
    }
}

/// Write the claims again, after a panic the app lived through removed
/// the file: AeroSpace would lay out the agents' windows as the user's.
pub(crate) fn republish() {
    let mut claims = CLAIMS.lock();
    if let Err(error) = claims.publish(true, |_| false, write) {
        tracing::warn!("claims: could not write {}: {error}", path().display());
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn failed_display_write_recovers_on_claim_with_the_real_publisher() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("claims.json");
        let mut state = Publication::new();
        // A directory at the temporary-file path makes the canonical write
        // fail without changing any user path or permission.
        fs_err::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(
            state
                .publish(false, |c| c.add_display(3), |c| write_at(c, &path))
                .is_err()
        );
        assert!(state.desired().has_display(3));
        assert!(!state.published().has_display(3));
        assert!(!path.exists());
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.claim(7, 3), |c| write_at(c, &path))
            .unwrap();
        assert_eq!(
            fs_err::read_to_string(&path).unwrap(),
            r#"{"version":1,"displays":[3],"windows":[7]}"#
        );
        assert_eq!(state.desired(), state.published());
        fs_err::create_dir(path.with_extension("json.tmp")).unwrap();
        let published = state.published().to_json();
        assert!(
            state
                .publish(false, |c| c.release(7), |c| write_at(c, &path))
                .is_err()
        );
        assert_eq!(fs_err::read_to_string(&path).unwrap(), published);
        assert_eq!(state.published().to_json(), published);
        fs_err::remove_dir(path.with_extension("json.tmp")).unwrap();
        state
            .publish(false, |c| c.release(7), |c| write_at(c, &path))
            .unwrap();
        assert_eq!(
            fs_err::read_to_string(&path).unwrap(),
            state.published().to_json()
        );
    }
}
