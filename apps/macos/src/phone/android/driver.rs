//! `AndroidDriver`: the `PhoneDriver` for ADB phones, live scrcpy input first.

use super::actions::perform_adb;
use super::adb_exec::restart_server;
use super::adb_path::adb_resolved;
use super::capture::{capture_at_generation as capture_adb, ui_tree_at_generation as ui_tree_adb};
use crate::phone::driver::{Changed, PhoneDriver, PhoneError};
use crate::phone::scrcpy::PerformOutcome;
use crate::phone::setup::{SetupAction, SetupPlan, plan_for_android};
use crate::phone::{ActionOutput, DirectInput, PhoneAction, PhoneShot};
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use agent_screen_model::phone_caps::{PhoneCaps, PointerMode, WheelMode, base_caps};
use agent_screen_model::phone_tree::PhoneTree;

/// Execute an Android action bound to `expected_gen`, blocking both initial
/// dispatch and ADB fallback once the phone's route generation is revoked.
pub(crate) fn perform_at_generation(
    info: &PhoneInfo,
    action: &PhoneAction,
    expected_gen: u64,
) -> Result<ActionOutput, PhoneError> {
    if crate::phone::hub::route_generation(&info.id) != expected_gen {
        return Err(PhoneError::failed("the phone is no longer available"));
    }
    let serial = &info.serial;
    let mut note = None;
    let mut apps = None;

    settle(
        crate::phone::scrcpy::perform(info, action, expected_gen),
        serial,
        || perform_adb(info, action, expected_gen, &mut note, &mut apps),
    )
    .map_err(PhoneError::failed)?;

    Ok(ActionOutput { note, apps })
}

/// Capture a PNG screenshot from `info` only while its route remains at
/// `expected_gen`.
pub(crate) fn capture_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneShot, PhoneError> {
    capture_adb(info, expected_gen).map_err(PhoneError::failed)
}

/// Read the UI tree of `info` only while its route remains at `expected_gen`.
pub(crate) fn ui_tree_at_generation(
    info: &PhoneInfo,
    expected_gen: u64,
) -> Result<PhoneTree, PhoneError> {
    ui_tree_adb(info, expected_gen).map_err(PhoneError::failed)
}

/// Forward a live Android pointer/scroll event bound to `expected_gen`,
/// preventing a paused worker from writing into a replacement session.
pub(crate) fn live_input_at_generation(
    info: &PhoneInfo,
    input: DirectInput,
    expected_gen: u64,
) -> Result<(), PhoneError> {
    crate::phone::scrcpy::dispatch_direct(info, input, expected_gen).map_err(PhoneError::failed)
}

pub(crate) struct AndroidDriver;

impl PhoneDriver for AndroidDriver {
    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        let mut caps = base_caps(info.route);
        if crate::phone::scrcpy::is_live(&info.serial) {
            caps.pointer = PointerMode::Live;
            caps.wheel = WheelMode::Live;
        }
        caps
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_android(info, retrying)
    }

    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::RestartAdb => {
                if let Err(err) = std::thread::Builder::new()
                    .name("phone-restart-adb".into())
                    .spawn(move || {
                        if let Err(err) = restart_server() {
                            tracing::warn!("android: restart adb failed: {err}");
                        }
                        changed();
                    })
                {
                    return Err(PhoneError::failed(format!(
                        "failed to start adb restart task: {err}"
                    )));
                }
                Ok(())
            }
            SetupAction::Retry | SetupAction::RetryEndpoint => {
                crate::phone::remote::retry_endpoint(&info.id);
                changed();
                Ok(())
            }
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to Android",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        capture_at_generation(info, crate::phone::hub::route_generation(&info.id))
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        ui_tree_at_generation(info, crate::phone::hub::route_generation(&info.id))
    }

    fn perform(&self, info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, PhoneError> {
        perform_at_generation(info, action, crate::phone::hub::route_generation(&info.id))
    }

    fn live_input(&self, info: &PhoneInfo, input: DirectInput) -> Result<(), PhoneError> {
        live_input_at_generation(info, input, crate::phone::hub::route_generation(&info.id))
    }

    fn release(&self, _id: &PhoneId) {}

    fn disconnect(&self, _id: &PhoneId) {}

    fn debug(&self) -> serde_json::Value {
        serde_json::json!({
            "adbSource": adb_resolved().map(|(src, _)| src.as_str()),
        })
    }
}

/// Finish an action the live session was asked for first. `adb` runs it only
/// when the phone got none of it: after a part got through, running it again
/// would repeat that part (a second scroll, the same text twice).
fn settle(
    outcome: PerformOutcome,
    serial: &str,
    adb: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match outcome {
        PerformOutcome::Done => Ok(()),
        PerformOutcome::Unavailable => adb(),
        PerformOutcome::FailedBeforeSend(e) => {
            tracing::warn!(
                "scrcpy input on {serial} failed before it sent anything, using adb: {e}"
            );
            adb()
        }
        PerformOutcome::Invalid(e) => Err(e),
        PerformOutcome::PartialFailure(e) => {
            tracing::warn!(
                "scrcpy input on {serial} stopped partway, not repeating it over adb: {e}"
            );
            Err(format!(
                "scrcpy input stopped partway through the action ({e}); check the phone screen before retrying"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `settle`'s result, and whether it ran `adb`.
    fn settled(outcome: PerformOutcome) -> (Result<(), String>, bool) {
        let mut ran = false;
        let result = settle(outcome, "test-serial", || {
            ran = true;
            Ok(())
        });
        (result, ran)
    }

    #[test]
    fn adb_runs_an_action_the_phone_got_none_of() {
        assert_eq!(settled(PerformOutcome::Unavailable), (Ok(()), true));
        assert_eq!(
            settled(PerformOutcome::FailedBeforeSend("session ended".into())),
            (Ok(()), true)
        );
    }

    #[test]
    fn adb_failure_is_the_result_after_a_fallback() {
        let result = settle(
            PerformOutcome::FailedBeforeSend("session ended".into()),
            "test-serial",
            || Err("device offline".into()),
        );
        assert_eq!(result, Err("device offline".to_string()));
    }

    #[test]
    fn a_finished_action_skips_adb() {
        assert_eq!(settled(PerformOutcome::Done), (Ok(()), false));
    }

    #[test]
    fn adb_does_not_repeat_an_action_that_stopped_partway() {
        let (result, ran) = settled(PerformOutcome::PartialFailure("broken pipe".into()));
        assert!(!ran, "adb would repeat the part the phone already got");
        let message = result.expect_err("the caller must hear the action stopped");
        assert_eq!(
            message,
            "scrcpy input stopped partway through the action (broken pipe); check the phone screen before retrying"
        );
    }

    #[test]
    fn an_invalid_request_fails_without_adb() {
        assert_eq!(
            settled(PerformOutcome::Invalid(
                "coordinate is required for tap".into()
            )),
            (Err("coordinate is required for tap".to_string()), false)
        );
    }

    #[test]
    fn revoked_generation_blocks_android_perform_before_adb() {
        let info = PhoneInfo {
            id: "android:revoked-gen-test".into(),
            serial: "revoked-gen-test".into(),
            platform: agent_screen_model::phone::PhonePlatform::Android,
            route: agent_screen_model::phone::PhoneRoute::Adb,
            name: "Pixel".into(),
            os_version: None,
            screen_size: (1080, 2400),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let gen0 = crate::phone::hub::route_generation(&info.id);
        crate::phone::hub::revoke_route_generation(&info.id);
        let res = perform_at_generation(&info, &PhoneAction::Type("hello".into()), gen0);
        assert!(res.is_err());
    }
}
