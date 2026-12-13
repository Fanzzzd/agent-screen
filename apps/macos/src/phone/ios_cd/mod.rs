//! iOS 27+ zero-Xcode, zero-WDA `CoreDevice` control engine (ADR 0037).
//!
//! Powered by pure-Rust `idevice` over stock macOS `/var/run/usbmuxd`:
//! `CoreDeviceProxy` -> `jktcp` userspace TCP/UDP tunnel (`mss = 1440`) ->
//! `CryptexdClient` + Apple TSS `27B52` DDI mount -> `DisplayServiceClient`
//! plaintext RTP/HEVC decoded via VideoToolbox + `UniversalHidServiceClient`
//! / `IndigoHidClient` / `PasteboardServiceClient` / `ScreenCaptureServiceClient`.

#![deny(clippy::let_underscore_must_use)]

mod clock;
pub(crate) mod ddi;
mod debug;
pub(crate) mod input;
pub(crate) mod pair;
pub(crate) mod secure;
pub(crate) mod session;
pub(crate) mod video;

pub(crate) use debug::debug_handle;

use crate::phone::driver::{Changed, PhoneDriver, PhoneError};
use crate::phone::setup::{SetupAction, SetupPlan, plan_for_coredevice_stage};
use crate::phone::{ActionOutput, DirectInput, PhoneAction, PhoneShot, ScrollPhase, ios_mirroring};
use agent_screen_model::ios_coredevice::{CdFailure, CdStage};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::phone_caps::{PhoneCaps, base_caps};
use agent_screen_model::phone_tree::PhoneTree;
use agent_screen_model::touch_scroll::{WheelEvent, WheelPhase};
use serde_json::Value;
use session::HidAction;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

const CAPTURE_BOUND: Duration = Duration::from_secs(45);
const PAIR_POLL_INTERVAL: Duration = Duration::from_secs(1);
const PAIR_POLL_MAX_STEPS: u32 = 90;
const DEVMODE_POLL_INTERVAL: Duration = Duration::from_millis(1500);
const DEVMODE_POLL_MAX_STEPS: u32 = 200;

/// Live iOS 27+ `CoreDevice` driver (`PhoneRoute::IosCoreDevice` and `PhoneRoute::IosUsbPending`).
pub(crate) struct IosCoreDeviceDriver;

fn preparing_udids() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn try_begin_prepare(udid: &str) -> bool {
    preparing_udids()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(udid.to_string())
}

fn end_prepare(udid: &str) {
    let _removed = preparing_udids()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(udid);
}

/// What `info`'s stream leaves out while the phone is locked (the passcode
/// keypad), to paint over its picture; `None` for other routes.
pub(crate) fn secure_overlay(info: &PhoneInfo) -> Option<std::sync::Arc<secure::SecureOverlay>> {
    if info.route != PhoneRoute::IosCoreDevice {
        return None;
    }
    session::get(&info.serial)?.secure_overlay()
}

/// Whether `info`'s iPhone refuses its screen's stream because its
/// microphone or camera is in use, as during a call.
pub(crate) fn media_busy(info: &PhoneInfo) -> bool {
    info.route == PhoneRoute::IosCoreDevice
        && session::get(&info.serial).is_some_and(|h| h.media_busy())
}

/// Whether `udid`'s `CoreDevice` session has mounted DDI + verified RSD services.
/// Includes `Preparing(CdStage::Starting)` so opening the `"cd-hevc"` stream
/// lease never flickers `available` back to `false` mid-start.
pub(crate) fn is_ready(udid: &str) -> bool {
    session::get(udid).is_some_and(|h| {
        matches!(
            h.state(),
            session::SessionState::Ready | session::SessionState::Preparing(CdStage::Starting)
        )
    })
}

/// Why `udid` is not ready, read from its session's state, or `None` while
/// it is ready. After a failed capture this names the lost USB connection
/// (`fail_transport`) or the stage a reconnect stopped at.
pub(crate) fn not_ready_note(udid: &str) -> Option<String> {
    if is_ready(udid) {
        return None;
    }
    Some(status_note(udid).unwrap_or_else(|| "The iPhone is not connected over USB.".into()))
}

/// Last known real screen or frame dimensions for a ready `CoreDevice` session (`None` until
/// a screenshot or video frame reports them, so discovery never overwrites real dimensions
/// with a hardcoded fallback).
pub(crate) fn current_dims(udid: &str) -> Option<(u32, u32)> {
    let h = session::get(udid)?;
    matches!(
        h.state(),
        session::SessionState::Ready | session::SessionState::Preparing(CdStage::Starting)
    )
    .then(|| h.known_dims())
    .flatten()
}

/// English diagnostic status note for `PhoneInfo.status_note` while not yet ready.
pub(crate) fn status_note(udid: &str) -> Option<String> {
    let h = session::get(udid)?;
    match h.state() {
        session::SessionState::Ready => None,
        session::SessionState::Idle => Some("Preparing iOS 27 USB CoreDevice control…".into()),
        session::SessionState::Preparing(stage) => Some(match stage {
            CdStage::TrustNeeded { .. } => {
                "Unlock your iPhone and tap Trust This Computer to connect.".into()
            }
            CdStage::Locked => "Unlock your iPhone to connect over USB.".into(),
            CdStage::DeveloperModeOff => {
                "Turn on Developer Mode in iPhone Settings > Privacy & Security.".into()
            }
            CdStage::Checking => "Checking iPhone…".into(),
            CdStage::Downloading { pct } => {
                format!("Downloading Apple developer support files… {pct}%")
            }
            CdStage::ReplacingOldDdi { old_build } => {
                format!("Replacing older support files ({old_build})…")
            }
            CdStage::Signing => "Requesting Apple's signature…".into(),
            CdStage::Installing => "Installing support files on iPhone…".into(),
            CdStage::Starting => "Starting screen and input…".into(),
            CdStage::Ready => return None,
            CdStage::Failed(f) => f.summary_en(),
        }),
        session::SessionState::Failed(f) => Some(f.summary_en()),
    }
}

/// Stop all active `CoreDevice` session actors cleanly on app quit.
pub(crate) fn shutdown_all() {
    let stopped = session::rt().block_on(session::stop_all());
    if !stopped.is_empty() {
        log::info!(
            "ios_cd: stopped {} CoreDevice session(s) on quit",
            stopped.len()
        );
    }
}

/// Start lazy pairing (`IosUsbPending`) or `CoreDevice` preparation (`IosCoreDevice`)
/// when the Viewer or Peek opens on `info`. Idempotent.
pub(crate) fn on_surface_opened(info: &PhoneInfo, changed: Changed) {
    let udid = info.serial.clone();
    match info.route {
        PhoneRoute::IosUsbPending => {
            spawn_pairing_loop(udid, changed);
        }
        PhoneRoute::IosCoreDevice => {
            let handle = session::get_or_create(&udid);
            handle.set_changed_callback(Some(changed.clone()));
            match handle.state() {
                session::SessionState::Idle
                | session::SessionState::Preparing(CdStage::Locked | CdStage::DeveloperModeOff) => {
                    spawn_prepare_task(udid, handle, changed);
                }
                // A lost USB connection is no setup step: opening the phone
                // again tries again, as after a replug.
                session::SessionState::Failed(CdFailure::UsbLost { .. }) => {
                    handle.clear_failure();
                    spawn_prepare_task(udid, handle, changed);
                }
                session::SessionState::Ready
                | session::SessionState::Preparing(_)
                | session::SessionState::Failed(_) => {}
            }
        }
        _ => {}
    }
}

fn spawn_pairing_loop(udid: String, changed: Changed) {
    if !pair::try_begin_pairing(&udid) {
        return;
    }
    let _task = session::rt().spawn(async move {
        let host_id = pair::new_host_id();
        let outcome = pair::request_pairing(&udid, &host_id).await;
        if pair::apply_outcome(&udid, &outcome) {
            changed();
        }
        match outcome {
            pair::PairOutcome::Paired => {
                changed();
            }
            pair::PairOutcome::Pending | pair::PairOutcome::Locked => {
                for _ in 0..PAIR_POLL_MAX_STEPS {
                    tokio::time::sleep(PAIR_POLL_INTERVAL).await;
                    match pair::has_pair_record(&udid).await {
                        Ok(true) => {
                            let _ = pair::apply_outcome(&udid, &pair::PairOutcome::Paired);
                            changed();
                            break;
                        }
                        Ok(false) => {
                            // Re-check if the phone is still attached; stop early if unplugged.
                            if pair::find_usb_device(&udid).await.is_err() {
                                break;
                            }
                            let retry = pair::request_pairing(&udid, &host_id).await;
                            let state_changed = pair::apply_outcome(&udid, &retry);
                            if state_changed {
                                changed();
                            }
                            match retry {
                                pair::PairOutcome::Paired => {
                                    changed();
                                    break;
                                }
                                pair::PairOutcome::Denied | pair::PairOutcome::NotConnected(_) => {
                                    break;
                                }
                                pair::PairOutcome::Pending
                                | pair::PairOutcome::Locked
                                | pair::PairOutcome::Failed(_) => {}
                            }
                        }
                        Err(err) => {
                            log::debug!("ios_cd {udid}: has_pair_record poll error: {err}");
                            break;
                        }
                    }
                }
            }
            pair::PairOutcome::Denied
            | pair::PairOutcome::NotConnected(_)
            | pair::PairOutcome::Failed(_) => {}
        }
        pair::end_pairing(&udid);
    });
}

fn spawn_prepare_task(udid: String, handle: session::CdSessionHandle, changed: Changed) {
    if !try_begin_prepare(&udid) {
        return;
    }
    let _task = session::rt().spawn(async move {
        let res = handle.prepare().await;
        if let Err(err) = res {
            log::info!("ios_cd {udid}: background prepare did not finish ready: {err}");
        }
        end_prepare(&udid);
        changed();
    });
}

fn spawn_devmode_reveal_and_poll(udid: String, changed: Changed) {
    let reveal_udid = udid.clone();
    let reveal_changed = changed.clone();
    let _reveal_task = session::rt().spawn(async move {
        match pair::reveal_developer_mode(&reveal_udid).await {
            Ok(()) => reveal_changed(),
            Err(outcome) => {
                if pair::apply_outcome(&reveal_udid, &outcome) {
                    reveal_changed();
                }
            }
        }
    });

    if !pair::try_begin_devmode_poll(&udid) {
        return;
    }
    let _poll_task = session::rt().spawn(async move {
        for _ in 0..DEVMODE_POLL_MAX_STEPS {
            tokio::time::sleep(DEVMODE_POLL_INTERVAL).await;
            match pair::check_developer_mode(&udid).await {
                pair::DevModeStatus::Enabled => {
                    log::info!(
                        "ios_cd {udid}: Developer Mode enabled; starting preparation automatically"
                    );
                    let handle = session::get_or_create(&udid);
                    handle.set_changed_callback(Some(changed.clone()));
                    spawn_prepare_task(udid.clone(), handle, changed.clone());
                    changed();
                    break;
                }
                pair::DevModeStatus::Disabled
                | pair::DevModeStatus::Locked
                | pair::DevModeStatus::NotConnected(_)
                | pair::DevModeStatus::Failed(_) => {
                    // Phone restarts during Developer Mode toggle so NotConnected is transient.
                }
            }
        }
        pair::end_devmode_poll(&udid);
    });
}

fn map_session_err(udid: &str, err: String) -> PhoneError {
    if let Some(h) = session::get(udid) {
        match h.state() {
            session::SessionState::Preparing(_) | session::SessionState::Failed(_) => {
                return PhoneError::needs_setup(err);
            }
            _ => {}
        }
    }
    let lower = err.to_ascii_lowercase();
    if lower.contains("locked") || lower.contains("developer mode") || lower.contains("trust") {
        PhoneError::needs_setup(err)
    } else {
        PhoneError::failed(err)
    }
}

fn effective_size(info: &PhoneInfo, handle: &session::CdSessionHandle) -> (u32, u32) {
    if info.screen_size.0 > 0 && info.screen_size.1 > 0 {
        info.screen_size
    } else {
        handle.current_dims()
    }
}

impl PhoneDriver for IosCoreDeviceDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        // USB discovery runs once in `ios_usb::discover()` and assigns `IosUsbPending`,
        // `IosCoreDevice`, or `IosWda` without double-polling usbmuxd.
        Vec::new()
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        base_caps(info.route)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        if info.available {
            return None;
        }
        match info.route {
            PhoneRoute::IosUsbPending => {
                let stage = pair::pending_stage(&info.serial);
                plan_for_coredevice_stage(&stage, false, retrying)
            }
            PhoneRoute::IosCoreDevice => {
                let (stage, first_download) = match session::get(&info.serial) {
                    Some(h) => {
                        let st = match h.state() {
                            session::SessionState::Idle => CdStage::Checking,
                            session::SessionState::Preparing(s) => s,
                            session::SessionState::Ready => CdStage::Ready,
                            session::SessionState::Failed(f) => CdStage::Failed(f),
                        };
                        (st, h.is_first_download())
                    }
                    None => (CdStage::Checking, false),
                };
                plan_for_coredevice_stage(&stage, first_download, retrying)
            }
            _ => None,
        }
    }

    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        let udid = info.serial.clone();
        match action {
            SetupAction::AskTrust => {
                pair::clear_denied(&udid);
                spawn_pairing_loop(udid, changed);
                Ok(())
            }
            SetupAction::RevealDeveloperMode => {
                spawn_devmode_reveal_and_poll(udid, changed);
                Ok(())
            }
            SetupAction::Retry => {
                // Only clear RemountGuard on explicit user retry (preserves Lane B3 loop guard).
                ddi::clear_remount_guard(&udid);
                match info.route {
                    PhoneRoute::IosUsbPending => {
                        pair::clear_denied(&udid);
                        spawn_pairing_loop(udid, changed);
                    }
                    PhoneRoute::IosCoreDevice => {
                        let handle = session::get_or_create(&udid);
                        handle.set_changed_callback(Some(changed.clone()));
                        handle.clear_failure();
                        spawn_prepare_task(udid, handle, changed);
                    }
                    _ => changed(),
                }
                Ok(())
            }
            SetupAction::OpenMirroring => ios_mirroring::run_open_app_setup(changed),
            _ => Err(PhoneError::unsupported(
                "This setup action does not apply to USB CoreDevice control.",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        if info.route == PhoneRoute::IosUsbPending {
            return Err(PhoneError::needs_setup(
                "Unlock your iPhone and tap Trust This Computer to connect.",
            ));
        }
        let udid = info.serial.clone();
        let handle = session::get_or_create(&udid);
        let h = handle.clone();
        let png = match session::rt()
            .block_on(async move { tokio::time::timeout(CAPTURE_BOUND, h.capture_png()).await })
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(err)) => return Err(map_session_err(&udid, err)),
            Err(_) => {
                let stage = status_note(&udid).unwrap_or_else(|| "Preparing USB control…".into());
                return Err(PhoneError::needs_setup(format!(
                    "iPhone USB control was not ready within {} s ({stage})",
                    CAPTURE_BOUND.as_secs()
                )));
            }
        };
        let (width, height) =
            input::png_dims(&png).unwrap_or_else(|| effective_size(info, &handle));
        Ok(PhoneShot { png, width, height })
    }

    fn ui_tree(&self, _info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        Err(PhoneError::unsupported(
            "This iPhone connection has no element tree. Use computer with screenshot and coordinates.",
        ))
    }

    fn perform(&self, info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, PhoneError> {
        if info.route == PhoneRoute::IosUsbPending {
            return Err(PhoneError::needs_setup(
                "Unlock your iPhone and tap Trust This Computer to connect.",
            ));
        }
        let udid = info.serial.clone();
        let handle = session::get_or_create(&udid);
        let size = effective_size(info, &handle);

        let act = |gesture| session::rt().block_on(handle.act(gesture));
        let res = match action {
            PhoneAction::Tap(pt) => act(HidAction::Tap(*pt, size)),
            PhoneAction::DoubleTap(pt) => act(HidAction::DoubleTap(*pt, size)),
            PhoneAction::LongPress { at, duration_ms } => {
                act(HidAction::LongPress(*at, size, duration_ms.unwrap_or(650)))
            }
            PhoneAction::Swipe {
                from,
                to,
                duration_ms,
            } => act(HidAction::Drag(
                *from,
                *to,
                size,
                duration_ms.unwrap_or(280),
            )),
            PhoneAction::Scroll(scroll) => {
                let (from, to, ms) = scroll.to_swipe(3, size);
                act(HidAction::Drag(from, to, size, ms))
            }
            PhoneAction::Key(key) => act(HidAction::Key(*key, size)),
            PhoneAction::Type(text) => session::rt().block_on(handle.type_text(text.clone())),
            PhoneAction::LaunchApp(_) | PhoneAction::OpenUrl(_) | PhoneAction::ListApps => {
                return Err(PhoneError::unsupported(
                    "App listing and bundle launch are not wired on CoreDevice USB yet; tap the app icon on screen.",
                ));
            }
        };

        res.map_err(|err| map_session_err(&udid, err))?;
        Ok(ActionOutput {
            note: None,
            apps: None,
            shot: None,
        })
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        if info.route == PhoneRoute::IosUsbPending {
            return Err(PhoneError::needs_setup(
                "Unlock your iPhone and tap Trust This Computer to connect.",
            ));
        }
        let udid = &info.serial;
        let handle = session::get(udid).ok_or_else(|| {
            PhoneError::needs_setup("CoreDevice USB session is not prepared yet.")
        })?;
        let size = effective_size(info, &handle);
        let action = match input {
            DirectInput::PointerDown { x, y, .. } => HidAction::Down((x, y), size),
            DirectInput::PointerDrag { x, y } => {
                handle.enqueue_pointer_move((x, y), size);
                return Ok(());
            }
            DirectInput::PointerUp { x, y, .. } => HidAction::Up((x, y), size),
            DirectInput::Scroll {
                x,
                y,
                dx,
                dy,
                phase,
            } => {
                let wheel_phase = match phase {
                    ScrollPhase::None => WheelPhase::None,
                    ScrollPhase::Began => WheelPhase::Began,
                    ScrollPhase::Changed => WheelPhase::Changed,
                    ScrollPhase::Ended => WheelPhase::Ended,
                };
                HidAction::Wheel(WheelEvent {
                    x,
                    y,
                    dx,
                    dy,
                    phase: wheel_phase,
                    is_momentum: false,
                    screen_size: size,
                })
            }
        };
        let res = handle.send_live(action);
        res.map_err(|err| map_session_err(udid, err))
    }

    fn release(&self, id: &PhoneId) {
        let Some(udid) = id.strip_prefix("ios-usb:") else {
            return;
        };
        if let Some(handle) = session::get(udid) {
            let _task = session::rt().spawn(async move {
                handle.release().await;
            });
        }
    }

    fn disconnect(&self, id: &PhoneId) {
        let Some(udid) = id.strip_prefix("ios-usb:") else {
            return;
        };
        pair::clear(udid);
        end_prepare(udid);
        crate::phone::ios_usb::clear_route(udid);
        let udid_owned = udid.to_string();
        let _task = session::rt().spawn(async move {
            let _stopped = session::stop(&udid_owned).await;
        });
    }

    fn debug(&self) -> Value {
        session::debug_all()
    }
}
