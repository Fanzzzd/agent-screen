//! The session's secure check: while the Viewer streams a locked phone,
//! find what iOS leaves out of the stream (the passcode keypad) from a
//! screenshot, and keep it as the telemetry's [`SecureOverlay`].

use super::super::input::take_screenshot;
use super::super::secure::{self, SecureOverlay};
use super::actor::CdSessionActor;
use super::telemetry::SharedTelemetry;
use crate::phone::stream::SendPixelBuffer;
use agent_screen_model::hidden::scene_changed;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How often it asks lockdown whether the phone is locked.
const LOCK_CHECK_GAP: Duration = Duration::from_secs(1);
/// The least time between two screenshots: each is a 9 MB PNG on the
/// tunnel the taps use (iOS 27 refuses JPEG). Short, since the passcode
/// page goes back to the Lock Screen after about 8 s, and a screenshot
/// taken while it still slides up is thrown away.
const SECURE_SHOT_GAP: Duration = Duration::from_secs(1);

/// What the secure check knows between ticks.
#[derive(Default)]
pub(super) struct SecureWatch {
    locked: bool,
    lock_checked: Option<Instant>,
    /// The stream's luma grid when the last screenshot was compared.
    reference: Option<Vec<u8>>,
    /// The stream's luma grid at the last tick, to wait for it to settle.
    last_grid: Option<Vec<u8>>,
    shot_at: Option<Instant>,
    /// The last overlay found and the stream's grid it was found on: the
    /// passcode page looks the same each time it slides up, so it shows
    /// again at once, with no new screenshot.
    cached: Option<(Vec<u8>, Arc<SecureOverlay>)>,
}

type Watch = Arc<Mutex<SecureWatch>>;
type LatestFrame = Arc<Mutex<Option<SendPixelBuffer>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CdSessionActor {
    /// While the Viewer streams a locked phone, show what iOS leaves out of
    /// the stream (the passcode keypad) from a screenshot. A screenshot is
    /// taken only when the locked phone's picture changed since the last
    /// one, so taps on the keypad never queue behind one. Runs beside the
    /// actor, on its own connections.
    pub(super) fn check_secure(&mut self) {
        let streaming = self.viewer_held && self.video.is_some();
        let Some(tunnel) = self.tunnel.as_ref().filter(|_| streaming) else {
            *lock(&self.latest_frame) = None;
            let mut w = lock(&self.secure_watch);
            // Keep the cached keypad for the next time the Viewer opens.
            *w = SecureWatch {
                cached: w.cached.take(),
                ..SecureWatch::default()
            };
            drop(w);
            self.telemetry.set_secure(None);
            return;
        };
        if self.secure_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let (udid, telemetry, latest, busy, watch) = (
            self.udid.clone(),
            self.telemetry.clone(),
            self.latest_frame.clone(),
            self.secure_busy.clone(),
            self.secure_watch.clone(),
        );
        let (mut handle, mut handshake) = (tunnel.handle.clone(), tunnel.handshake.clone());
        tokio::task::spawn_local(async move {
            Box::pin(secure_step(
                &udid,
                &telemetry,
                &latest,
                &watch,
                &mut handle,
                &mut handshake,
            ))
            .await;
            busy.store(false, Ordering::Release);
        });
    }
}

/// Ask lockdown whether the phone is locked, at most every [`LOCK_CHECK_GAP`].
async fn refresh_lock(udid: &str, watch: &Watch) -> bool {
    let due = lock(watch)
        .lock_checked
        .is_none_or(|t| t.elapsed() >= LOCK_CHECK_GAP);
    if due {
        let locked = match secure::is_locked(udid).await {
            Ok(locked) => locked,
            Err(err) => {
                log::debug!("ios_cd {udid}: lock check failed: {err}");
                false
            }
        };
        let mut w = lock(watch);
        w.locked = locked;
        w.lock_checked = Some(Instant::now());
    }
    lock(watch).locked
}

fn latest_frame(latest: &LatestFrame) -> Option<SendPixelBuffer> {
    lock(latest).as_ref().map(|f| SendPixelBuffer(f.0.clone()))
}

/// One look by [`CdSessionActor::check_secure`].
async fn secure_step(
    udid: &str,
    telemetry: &SharedTelemetry,
    latest: &LatestFrame,
    watch: &Watch,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) {
    if !refresh_lock(udid, watch).await {
        lock(watch).reference = None;
        telemetry.set_secure(None);
        return;
    }
    let (reference, shot_at) = {
        let w = lock(watch);
        (w.reference.clone(), w.shot_at)
    };
    let Some(now) = latest_frame(latest).and_then(|f| secure::luma_grid(&f.0)) else {
        return;
    };
    let settled = {
        let mut w = lock(watch);
        let settled = w
            .last_grid
            .as_ref()
            .is_some_and(|last| !scene_changed(last, &now));
        w.last_grid = Some(now.clone());
        settled
    };
    if let Some(reference) = &reference
        && !scene_changed(reference, &now)
    {
        return;
    }
    let cached = lock(watch)
        .cached
        .clone()
        .filter(|(grid, _)| !scene_changed(grid, &now));
    if let Some((grid, overlay)) = cached {
        log::debug!("ios_cd {udid}: secure overlay from cache");
        lock(watch).reference = Some(grid);
        telemetry.set_secure(Some(overlay));
        return;
    }
    if reference.is_some() {
        // The picture moved on: what the last screenshot found is stale.
        telemetry.set_secure(None);
    }
    // A screenshot mid-animation, as the passcode page slides up, would
    // put the keys where they no longer are.
    if !settled || shot_at.is_some_and(|t| t.elapsed() < SECURE_SHOT_GAP) {
        return;
    }
    lock(watch).shot_at = Some(Instant::now());
    let Some(before) = latest_frame(latest) else {
        return;
    };
    let Some((overlay, frame)) = Box::pin(secure_shot(udid, handle, handshake, before, || {
        latest_frame(latest)
    }))
    .await
    else {
        return;
    };
    let after = secure::luma_grid(&frame.0);
    if after
        .as_ref()
        .is_none_or(|after| scene_changed(&now, after))
    {
        // The picture changed while the screenshot was taken; look again.
        log::debug!("ios_cd {udid}: secure screenshot discarded: the picture changed meanwhile");
        return;
    }
    {
        let mut w = lock(watch);
        if let (Some(grid), Some(overlay)) = (&after, &overlay) {
            w.cached = Some((grid.clone(), overlay.clone()));
        }
        w.reference = after;
    }
    telemetry.set_secure(overlay);
}

/// A screenshot of the locked phone and what the stream lacks of it, with
/// the stream frame it was compared with.
async fn secure_shot(
    udid: &str,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
    before: SendPixelBuffer,
    latest_frame: impl Fn() -> Option<SendPixelBuffer>,
) -> Option<(Option<Arc<SecureOverlay>>, SendPixelBuffer)> {
    let started = Instant::now();
    // iOS 27 refuses `jpeg` ("Cannot initialize ScreenshotImageFormat from
    // invalid String value jpeg"), so this is the full PNG.
    let png = match Box::pin(take_screenshot(handle, handshake)).await {
        Ok(png) => png,
        Err(err) => {
            log::debug!("ios_cd {udid}: secure screenshot failed: {err}");
            return None;
        }
    };
    let shot_ms = started.elapsed().as_millis();
    let frame = latest_frame()?;
    let compared = tokio::task::spawn_blocking(move || {
        // The whole wrappers, not their fields: only the wrapper is `Send`.
        let (before, frame) = (before, frame);
        let (shot, _, _) = crate::phone::frame::decode_to_pixel_buffer(&png, None).ok()?;
        // Against the frames before and after the screenshot, so what moved
        // meanwhile (a scrolling carrier name) is not taken for hidden.
        let rects = secure::hidden_in(&before.0, &frame.0, &shot);
        Some((SendPixelBuffer(shot), rects, frame))
    })
    .await
    .ok()
    .flatten();
    let (shot, rects, frame) = compared?;
    log::info!(
        "ios_cd {udid}: locked; screenshot in {shot_ms} ms, {} hidden region(s), {} ms total",
        rects.len(),
        started.elapsed().as_millis()
    );
    let overlay = (!rects.is_empty()).then(|| Arc::new(SecureOverlay { shot, rects }));
    Some((overlay, frame))
}
