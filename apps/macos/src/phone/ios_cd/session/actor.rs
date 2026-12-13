//! The session actor: owns the tunnel, the media stream and the HID
//! clients for one phone, on its own single-threaded `LocalSet` thread, and
//! runs the requests its handles send one at a time.

use super::super::clock::monotonic_now;
use super::super::ddi::{self, DdiOpError};
use super::super::input::{self, CdInput, png_dims};
use super::super::pair::{self, DevModeStatus};
use super::super::video::{CdVideoStream, FrameCallback};
use super::command::{HidAction, PendingMove, SessionCmd, send_reply};
use super::secure::SecureWatch;
use super::telemetry::SharedTelemetry;
use super::tunnel::{TunnelConn, open_tunnel};
use super::{LeaseState, SessionState, is_media_busy};
use crate::phone::stream::SendPixelBuffer;
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, LEASE_IDLE_TIMEOUT, missing_required_services,
};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const FRESH_TUNNEL_DELAY: Duration = Duration::from_millis(300);
const SCROLL_TICK_INTERVAL: Duration = Duration::from_millis(50);
/// How often the session looks, while the Viewer shows the phone, whether
/// the locked phone's picture changed and needs a new screenshot.
const SECURE_TICK: Duration = Duration::from_millis(250);
/// How often the Viewer's stream is tried again while the phone's
/// microphone or camera is in use.
const MEDIA_BUSY_RETRY: Duration = Duration::from_secs(3);
/// How long the phone gets to start its display stream; under the stream
/// layer's own wait for the Viewer, so the session gives up first.
const VIDEO_START_TIMEOUT: Duration = Duration::from_secs(12);

pub(super) struct CdSessionActor {
    pub(super) udid: String,
    rx: mpsc::Receiver<SessionCmd>,
    pending_move: Arc<PendingMove>,
    pub(super) telemetry: SharedTelemetry,
    pub(super) tunnel: Option<TunnelConn>,
    pub(super) video: Option<CdVideoStream>,
    input: Option<CdInput>,
    pub(super) viewer_held: bool,
    frame_cb: Option<FrameCallback>,
    last_agent_action: Option<Instant>,
    /// The stream's latest frame, to compare screenshots with.
    pub(super) latest_frame: Arc<Mutex<Option<SendPixelBuffer>>>,
    /// A secure check (lock state, screenshot, comparison) is running.
    pub(super) secure_busy: Arc<AtomicBool>,
    pub(super) secure_watch: Arc<Mutex<SecureWatch>>,
    /// When the stream was last refused for a busy microphone or camera.
    media_busy_at: Option<Instant>,
}

/// Start the actor for `udid` on its own thread.
pub(super) fn spawn(
    udid: &str,
    rx: mpsc::Receiver<SessionCmd>,
    pending_move: Arc<PendingMove>,
    telemetry: SharedTelemetry,
) {
    let actor = CdSessionActor {
        udid: udid.to_string(),
        rx,
        pending_move,
        telemetry,
        tunnel: None,
        video: None,
        input: None,
        viewer_held: false,
        frame_cb: None,
        last_agent_action: None,
        latest_frame: Arc::new(Mutex::new(None)),
        secure_busy: Arc::new(AtomicBool::new(false)),
        secure_watch: Arc::new(Mutex::new(SecureWatch::default())),
        media_busy_at: None,
    };
    // Drive the actor inside a dedicated single-threaded `LocalSet` runtime so
    // `idevice`'s `#[allow(async_fn_in_trait)]` `IdeviceService::connect` futures
    // (which are not `Send`-bounded in upstream `idevice 0.1.68`) run natively,
    // and the thread exits cleanly when `Shutdown` completes or all handles drop.
    let thread_name = format!("ios-cd-{}", &udid[..udid.len().min(8)]);
    let spawned = std::thread::Builder::new()
        .name(thread_name)
        // macOS spawned threads default to a tiny stack (512 KB–2 MB) while
        // unoptimized debug builds hold large `idevice` async state machines.
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => {
                    let local = tokio::task::LocalSet::new();
                    local.block_on(&runtime, actor.run());
                }
                Err(err) => {
                    log::error!("ios_cd: failed to start session runtime: {err}");
                }
            }
        });
    if let Err(err) = spawned {
        log::error!("ios_cd {udid}: failed to spawn session actor thread: {err}");
    }
}

impl CdSessionActor {
    async fn run(mut self) {
        let mut tick = tokio::time::interval(SCROLL_TICK_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut secure_tick = tokio::time::interval(SECURE_TICK);
        secure_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let pending_move = self.pending_move.clone();

        loop {
            tokio::select! {
                biased;

                cmd = self.rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    if Box::pin(self.handle_cmd(cmd)).await {
                        break;
                    }
                }

                () = pending_move.notified() => {
                    Box::pin(self.flush_pending_move()).await;
                }

                _ = tick.tick() => {
                    Box::pin(self.handle_tick()).await;
                }

                _ = secure_tick.tick() => {
                    self.retry_media_busy().await;
                    self.check_secure();
                }
            }
        }

        Box::pin(self.teardown_all()).await;
    }

    /// Run one request; true when the actor should stop.
    async fn handle_cmd(&mut self, cmd: SessionCmd) -> bool {
        match cmd {
            SessionCmd::Prepare { reply } => {
                send_reply(reply, Box::pin(self.ensure_prepared()).await);
            }
            SessionCmd::SetViewerHeld {
                held,
                frame_cb,
                reply,
            } => {
                send_reply(reply, Box::pin(self.set_viewer_held(held, frame_cb)).await);
            }
            SessionCmd::Hid { action, reply } => {
                match action {
                    // Discard any stale move queued before this new press.
                    HidAction::Down(..) => self.pending_move.clear(),
                    // Flush the latest move before lifting so fast drags land at their endpoint.
                    HidAction::Up(..) => Box::pin(self.flush_pending_move()).await,
                    _ => {}
                }
                let now = monotonic_now();
                send_reply(reply, Box::pin(self.run_hid_action(action, now)).await);
            }
            SessionCmd::TypeText { text, reply } => {
                send_reply(reply, Box::pin(self.handle_type_text(&text)).await);
            }
            SessionCmd::CapturePng { reply } => {
                send_reply(reply, Box::pin(self.handle_capture_png()).await);
            }
            SessionCmd::Release { reply } => {
                self.pending_move.clear();
                self.viewer_held = false;
                self.frame_cb = None;
                self.last_agent_action = None;
                Box::pin(self.release_lease()).await;
                send_reply(reply, Ok(()));
            }
            SessionCmd::UsbChanged { present } => {
                Box::pin(self.on_usb_changed(present)).await;
            }
            SessionCmd::Shutdown { reply } => {
                self.pending_move.clear();
                Box::pin(self.teardown_all()).await;
                send_reply(reply, Ok(()));
                return true;
            }
        }
        false
    }

    async fn set_viewer_held(
        &mut self,
        held: bool,
        frame_cb: Option<FrameCallback>,
    ) -> Result<(), String> {
        // A closing stream's release that lands after a newer stream
        // took the hold would stop the newer stream's frames.
        if !held
            && let (Some(closing), Some(current)) = (&frame_cb, &self.frame_cb)
            && !Arc::ptr_eq(closing, current)
        {
            return Ok(());
        }
        self.viewer_held = held;
        self.frame_cb = if held { frame_cb } else { None };
        if let Some(ref video) = self.video {
            video.set_frame_callback(self.video_frame_cb());
        }
        if held {
            return Box::pin(self.ensure_lease()).await;
        }
        if let Some(ref mut input) = self.input {
            let dims = self.telemetry.current_dims();
            if let Err(err) = Box::pin(input.release_active_touches(dims)).await {
                log::debug!(
                    "ios_cd {}: release_active_touches on viewer close failed: {err}",
                    self.udid
                );
            }
        }
        if self
            .last_agent_action
            .is_none_or(|t| t.elapsed() >= LEASE_IDLE_TIMEOUT)
        {
            Box::pin(self.release_lease()).await;
        }
        Ok(())
    }

    async fn flush_pending_move(&mut self) {
        let Some(action) = self.pending_move.take() else {
            return;
        };
        if let Err(err) = Box::pin(self.run_hid_action(action, monotonic_now())).await {
            log::warn!("ios_cd {}: pointer move failed: {err}", self.udid);
        }
    }

    async fn handle_tick(&mut self) {
        if let Some(ref mut input) = self.input
            && input.has_active_scroll()
        {
            let dims = self.telemetry.current_dims();
            let res = Box::pin(input.on_scroll_tick(monotonic_now(), dims)).await;
            self.telemetry.sync_hid(input);
            if let Err(err) = res {
                log::warn!("ios_cd {}: scroll tick lift failed: {err}", self.udid);
                Box::pin(self.fail_transport(err)).await;
                return;
            }
        }

        // Auto-release media + HID lease 15 s after the last agent action when no Viewer/Peek holds it.
        if (self.video.is_some() || self.input.is_some())
            && !self.viewer_held
            && self
                .last_agent_action
                .is_none_or(|t| t.elapsed() >= LEASE_IDLE_TIMEOUT)
        {
            log::info!(
                "ios_cd {}: releasing CoreDevice media/HID lease after {}s idle (tunnel stays up)",
                self.udid,
                LEASE_IDLE_TIMEOUT.as_secs()
            );
            Box::pin(self.release_lease()).await;
        }
    }

    /// Send `action`; `now` times a wheel event. A gesture that failed on a
    /// dead tunnel while the phone is attached runs once more.
    async fn run_hid_action(&mut self, action: HidAction, now: Duration) -> Result<(), String> {
        let retryable = action.retryable();
        let first = Box::pin(self.try_hid_action(action.clone(), now)).await;
        if first.is_err() && retryable && self.lost_but_attached().await {
            return Box::pin(self.try_hid_action(action, now)).await;
        }
        first
    }

    async fn try_hid_action(&mut self, action: HidAction, now: Duration) -> Result<(), String> {
        Box::pin(self.ensure_lease()).await?;
        self.last_agent_action = Some(Instant::now());
        let Some(input) = self.input.as_mut() else {
            return Err("CoreDevice HID client is not connected".into());
        };
        let res = match action {
            HidAction::Down(pt, size) => Box::pin(input.touch_down(pt, size)).await,
            HidAction::Move(pt, size) => Box::pin(input.touch_move(pt, size)).await,
            HidAction::Up(pt, size) => Box::pin(input.touch_up(pt, size)).await,
            HidAction::Wheel(event) => Box::pin(input.on_wheel(event, now)).await,
            HidAction::Tap(pt, size) => Box::pin(input.tap(pt, size)).await,
            HidAction::DoubleTap(pt, size) => Box::pin(input.double_tap(pt, size)).await,
            HidAction::LongPress(pt, size, duration_ms) => {
                Box::pin(input.long_press(pt, size, duration_ms)).await
            }
            HidAction::Drag(from, to, size, duration_ms) => {
                Box::pin(input.drag(from, to, size, duration_ms)).await
            }
            HidAction::Key(key, size) => Box::pin(input.press_key(key, size)).await,
        };
        self.telemetry.sync_hid(input);
        if let Err(ref err) = res {
            log::warn!("ios_cd {}: HID send failed: {err}", self.udid);
            Box::pin(self.fail_transport(err.clone())).await;
        }
        res
    }

    async fn handle_type_text(&mut self, text: &str) -> Result<(), String> {
        let first = Box::pin(self.try_type_text(text)).await;
        if first.is_err() && self.lost_but_attached().await {
            return Box::pin(self.try_type_text(text)).await;
        }
        first
    }

    async fn try_type_text(&mut self, text: &str) -> Result<(), String> {
        Box::pin(self.ensure_lease()).await?;
        self.last_agent_action = Some(Instant::now());
        let (Some(input), Some(tunnel)) = (self.input.as_mut(), self.tunnel.as_mut()) else {
            return Err("CoreDevice session is not ready for text input".into());
        };
        let res = Box::pin(input.type_text(&mut tunnel.handle, &mut tunnel.handshake, text)).await;
        self.telemetry.sync_hid(input);
        if let Err(ref err) = res {
            log::warn!("ios_cd {}: pasteboard type_text failed: {err}", self.udid);
            Box::pin(self.fail_transport(err.clone())).await;
        }
        res
    }

    async fn handle_capture_png(&mut self) -> Result<Vec<u8>, String> {
        let first = Box::pin(self.try_capture_png()).await;
        if first.is_err() && self.lost_but_attached().await {
            return Box::pin(self.try_capture_png()).await;
        }
        first
    }

    async fn try_capture_png(&mut self) -> Result<Vec<u8>, String> {
        // Standalone screenshot does NOT take the displaystream/HID lease (Fable §1a).
        Box::pin(self.ensure_prepared()).await?;
        let Some(tunnel) = self.tunnel.as_mut() else {
            return Err("CoreDevice tunnel is not connected".into());
        };
        let res = Box::pin(input::take_screenshot(
            &mut tunnel.handle,
            &mut tunnel.handshake,
        ))
        .await;
        match &res {
            Ok(png) => {
                if let Some(dims) = png_dims(png) {
                    self.telemetry.set_screen_dims(dims);
                }
            }
            Err(err) => {
                log::warn!("ios_cd {}: take_screenshot failed: {err}", self.udid);
                Box::pin(self.fail_transport(err.clone())).await;
            }
        }
        res
    }

    /// Ensure AMFI Developer Mode is on, tunnel (`mss=1440`) is open, `27B52` DDI is mounted
    /// (with fresh tunnel reopen after mount), and required RSD services are present.
    async fn ensure_prepared(&mut self) -> Result<(), String> {
        if let Some(ref tunnel) = self.tunnel {
            let missing =
                missing_required_services(tunnel.handshake.services.keys().map(String::as_str));
            if missing.is_empty() {
                return Ok(());
            }
        }

        self.telemetry
            .set_state(SessionState::Preparing(CdStage::Checking));
        self.check_developer_mode().await?;

        if self.tunnel.is_none() {
            match Box::pin(open_tunnel(&self.udid)).await {
                Ok(t) => self.set_tunnel(t),
                Err(err) => return Err(self.apply_ddi_err(err)),
            }
        }

        let telemetry_cb = self.telemetry.clone();
        let on_stage: Arc<dyn Fn(CdStage) + Send + Sync> = Arc::new(move |stage: CdStage| {
            telemetry_cb.set_state(SessionState::Preparing(stage));
        });

        let mount_res = match self.tunnel.as_mut() {
            Some(tunnel) => {
                Box::pin(ddi::ensure_ddi_mounted(
                    &self.udid,
                    &tunnel.provider,
                    &mut tunnel.handle,
                    &mut tunnel.handshake,
                    None,
                    false,
                    on_stage,
                ))
                .await
            }
            None => return Err("CoreDevice tunnel unavailable".into()),
        };

        let report = match mount_res {
            Ok(r) => r,
            Err(err) => {
                self.close_tunnel().await;
                return Err(self.apply_ddi_err(err));
            }
        };
        self.telemetry.set_ddi(report.installed_version.clone());

        // Phase 1 Fact #3 (NON-NEGOTIABLE): same-tunnel RsdHandshake fails after DDI mount.
        // Always close and open a fresh tunnel (`mss = 1440`) + RsdHandshake.
        if report.installed_fresh {
            self.close_tunnel().await;
            tokio::time::sleep(FRESH_TUNNEL_DELAY).await;
            match Box::pin(open_tunnel(&self.udid)).await {
                Ok(t) => self.set_tunnel(t),
                Err(err) => return Err(self.apply_ddi_err(err)),
            }
        }

        self.check_services(report.installed_version)
    }

    /// AMFI's Developer Mode status, as the first preparation step. An
    /// unreadable status lets preparation go on to the tunnel probe.
    async fn check_developer_mode(&self) -> Result<(), String> {
        match pair::check_developer_mode(&self.udid).await {
            DevModeStatus::Enabled => Ok(()),
            DevModeStatus::Disabled => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::DeveloperModeOff));
                Err("Developer Mode is turned off on this iPhone".into())
            }
            DevModeStatus::Locked => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::Locked));
                Err("iPhone is locked; unlock it to continue".into())
            }
            DevModeStatus::NotConnected(detail) => {
                let fail = CdFailure::UsbLost { detail };
                let msg = fail.summary_en();
                self.telemetry.set_state(SessionState::Failed(fail));
                Err(msg)
            }
            DevModeStatus::Failed(detail) => {
                log::warn!(
                    "ios_cd {}: AMFI status check failed ({detail}); continuing to tunnel probe",
                    self.udid
                );
                Ok(())
            }
        }
    }

    /// Ready when the tunnel's RSD lists every required service.
    fn check_services(&self, ddi_build: String) -> Result<(), String> {
        let missing: Vec<String> = self
            .tunnel
            .as_ref()
            .map(|t| {
                missing_required_services(t.handshake.services.keys().map(String::as_str))
                    .into_iter()
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

        if !missing.is_empty() {
            let fail = CdFailure::NoServices {
                ios_build: "iOS 27+".into(),
                ddi_build,
                missing,
            };
            let msg = fail.summary_en();
            self.telemetry.set_state(SessionState::Failed(fail));
            return Err(msg);
        }

        self.telemetry.set_state(SessionState::Ready);
        Ok(())
    }

    async fn ensure_lease(&mut self) -> Result<(), String> {
        if self.video.is_some() && self.input.is_some() {
            return Ok(());
        }
        Box::pin(self.ensure_prepared()).await?;

        // A retry while the microphone or camera is busy leaves the state
        // alone, so the Viewer keeps saying why there is no picture.
        if !self.telemetry.media_busy() {
            self.telemetry.set_lease(LeaseState::Starting);
            self.telemetry
                .set_state(SessionState::Preparing(CdStage::Starting));
        }

        let video = Box::pin(self.start_video()).await?;
        let Some(tunnel) = self.tunnel.as_mut() else {
            return Err("CoreDevice tunnel unavailable".into());
        };
        let input = match Box::pin(CdInput::connect(
            &self.udid,
            &mut tunnel.handle,
            &mut tunnel.handshake,
        ))
        .await
        {
            Ok(i) => i,
            Err(err) => {
                Box::pin(video.stop()).await;
                Box::pin(self.fail_transport(err.clone())).await;
                return Err(err);
            }
        };

        self.telemetry.set_video_stats(Some(video.stats().clone()));
        self.telemetry.sync_hid(&input);
        self.video = Some(video);
        self.input = Some(input);
        self.telemetry.set_lease(LeaseState::On);
        self.telemetry.set_state(SessionState::Ready);
        Ok(())
    }

    /// Start the phone's display stream, giving up after
    /// [`VIDEO_START_TIMEOUT`]. A refusal for a busy microphone or camera
    /// keeps the tunnel and marks the session media busy.
    async fn start_video(&mut self) -> Result<CdVideoStream, String> {
        let frame_cb = self.video_frame_cb();
        let Some(tunnel) = self.tunnel.as_mut() else {
            return Err("CoreDevice tunnel unavailable".into());
        };

        // A phone that never answers would hold the actor, and every tap
        // queued behind it, for good: give up, and the next try opens a
        // fresh tunnel.
        let started = Box::pin(tokio::time::timeout(
            VIDEO_START_TIMEOUT,
            CdVideoStream::start(
                &self.udid,
                &mut tunnel.handle,
                &mut tunnel.handshake,
                &tunnel.host_ip,
                &tunnel.peer_ip,
                frame_cb,
            ),
        ))
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the phone's display stream did not start within {} s",
                VIDEO_START_TIMEOUT.as_secs()
            ))
        });
        match started {
            Ok(video) => {
                self.media_busy_at = None;
                self.telemetry.set_media_busy(false);
                Ok(video)
            }
            Err(err) if is_media_busy(&err) => {
                // Not a transport failure: the tunnel stays, and the stream
                // is tried again (`retry_media_busy`) until the phone frees
                // its microphone or camera.
                if self.media_busy_at.is_none() {
                    log::info!(
                        "ios_cd {}: the phone's microphone or camera is in use; no stream until it is free",
                        self.udid
                    );
                }
                self.media_busy_at = Some(Instant::now());
                self.telemetry.set_media_busy(true);
                self.telemetry.set_lease(LeaseState::Off);
                self.telemetry.set_state(SessionState::Ready);
                Err(
                    "the iPhone's microphone or camera is in use (a phone or FaceTime call); its screen streams again when the call ends"
                        .into(),
                )
            }
            Err(err) => {
                Box::pin(self.fail_transport(err.clone())).await;
                Err(err)
            }
        }
    }

    /// While the Viewer is open and the phone refused its stream for a busy
    /// microphone or camera, try the stream again every [`MEDIA_BUSY_RETRY`].
    async fn retry_media_busy(&mut self) {
        let due = self
            .media_busy_at
            .is_some_and(|t| t.elapsed() >= MEDIA_BUSY_RETRY);
        if !due || !self.viewer_held || self.video.is_some() {
            return;
        }
        if let Err(err) = Box::pin(self.ensure_lease()).await
            && self.media_busy_at.is_none()
        {
            log::info!("ios_cd {}: stream retry failed: {err}", self.udid);
        }
    }

    /// The Viewer's frame callback, keeping each frame as the latest too.
    fn video_frame_cb(&self) -> Option<FrameCallback> {
        let cb = self.frame_cb.clone()?;
        let latest = self.latest_frame.clone();
        Some(Arc::new(move |pb| {
            *latest.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(SendPixelBuffer(pb.clone()));
            cb(pb);
        }))
    }

    async fn release_lease(&mut self) {
        let dims = self.telemetry.current_dims();
        if let Some(mut input) = self.input.take() {
            Box::pin(input.shutdown(dims)).await;
            self.telemetry.sync_hid(&input);
        }
        if let Some(video) = self.video.take() {
            Box::pin(video.stop()).await;
        }
        self.telemetry.set_video_stats(None);
        self.telemetry.set_lease(LeaseState::Off);
    }

    fn set_tunnel(&mut self, tunnel: TunnelConn) {
        self.telemetry
            .set_usb_device_id(Some(tunnel.provider.device_id));
        self.tunnel = Some(tunnel);
    }

    async fn close_tunnel(&mut self) {
        self.telemetry.set_usb_device_id(None);
        if let Some(tunnel) = self.tunnel.take() {
            tunnel.close().await;
        }
    }

    /// After an operation failed: whether it failed because the tunnel died
    /// while the phone is still (or again) attached over USB, as after a
    /// replug between two discovery passes. The caller then runs it once
    /// more, which opens a fresh tunnel.
    async fn lost_but_attached(&self) -> bool {
        matches!(
            self.telemetry.state(),
            SessionState::Failed(CdFailure::UsbLost { .. })
        ) && pair::find_usb_device(&self.udid).await.is_ok()
    }

    /// Discovery saw the USB attachment change. The open tunnel belongs to
    /// the old attachment, so it goes. Plugged back in, the session comes
    /// back up by itself, with the Viewer's stream when the Viewer holds it.
    async fn on_usb_changed(&mut self, present: bool) {
        if self.tunnel.is_some() || self.video.is_some() || self.input.is_some() {
            log::info!(
                "ios_cd {}: USB attachment changed (present: {present}); dropping the old tunnel",
                self.udid
            );
            Box::pin(self.fail_transport("iPhone USB cable unplugged".into())).await;
        }
        if !present {
            return;
        }
        log::info!("ios_cd {}: iPhone is back on USB; reconnecting", self.udid);
        let res = if self.viewer_held {
            Box::pin(self.ensure_lease()).await
        } else {
            Box::pin(self.ensure_prepared()).await
        };
        if let Err(err) = res {
            log::info!("ios_cd {}: reconnect after replug failed: {err}", self.udid);
        }
    }

    async fn teardown_all(&mut self) {
        Box::pin(self.release_lease()).await;
        self.close_tunnel().await;
        self.telemetry.set_state(SessionState::Idle);
    }

    async fn fail_transport(&mut self, detail: String) {
        Box::pin(self.release_lease()).await;
        self.close_tunnel().await;
        self.telemetry
            .set_state(SessionState::Failed(CdFailure::UsbLost { detail }));
    }

    fn apply_ddi_err(&self, err: DdiOpError) -> String {
        match err {
            DdiOpError::Locked => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::Locked));
                "iPhone is locked; unlock it and try again".into()
            }
            DdiOpError::DeveloperModeOff => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::DeveloperModeOff));
                "Developer Mode is turned off on this iPhone".into()
            }
            DdiOpError::Failure(f) => {
                let msg = f.summary_en();
                self.telemetry.set_state(SessionState::Failed(f));
                msg
            }
        }
    }
}
