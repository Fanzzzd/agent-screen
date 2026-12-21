//! A browser that refused the agents' instance opens in the user's.

use super::coordinator::check_launch_gate;
use super::execute::launch_now;
use super::plan::{agents_run, record_refusal, users_run};
use super::{Launched, Start, no_shared_fallback_for_tests};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::agent_browser::was_refused;
use agent_screen_model::launch::LaunchId;
use gpui::{AsyncApp, Entity};

/// A browser that refused the agents' instance opens in the user's.
pub(super) struct SharedRetry<'a> {
    pub(super) core: &'a Entity<Core>,
    pub(super) launch_id: LaunchId,
    pub(super) display_lifetime: u64,
    pub(super) id: DisplayId,
    pub(super) name: &'a str,
    pub(super) path: &'a std::path::Path,
    pub(super) target: Option<&'a str>,
    pub(super) asked: &'a Start,
    pub(super) profile: Option<&'a std::path::Path>,
    pub(super) made_profile: bool,
    pub(super) starting: bool,
}

impl SharedRetry<'_> {
    /// The launch's result, and whether it opened in the user's process.
    pub(super) async fn run(
        &self,
        result: Result<Launched, ControlError>,
        shared: bool,
        cx: &mut AsyncApp,
    ) -> (Result<Launched, ControlError>, bool) {
        let Self {
            core,
            launch_id,
            display_lifetime,
            id,
            name,
            path,
            target,
            asked,
            profile,
            made_profile,
            starting,
        } = *self;
        // A browser such as one that allows one instance quits at once on a
        // second start, whatever its profile, while the user's keeps running.
        // Only that is a refusal: a timeout or a crash is not remembered.
        let quit_at_once = matches!(&result, Ok(l) if l.reason == Some("already_running"));
        let refused = starting
            && was_refused(
                quit_at_once,
                match profile {
                    Some(profile) => users_run(path, profile, cx).await,
                    None => false,
                },
            );
        match profile {
            Some(_) if refused && no_shared_fallback_for_tests() => {
                tracing::info!(
                    "launch: {name} refused the agents' instance; the fallback is off for this test"
                );
                (
                    Err(ControlError::failed(format!(
                        "{name} quit at once beside the user's: it refused the agents' instance, and the shared fallback is off for this test"
                    ))),
                    shared,
                )
            }
            Some(profile) if refused && !agents_run(path, profile, cx).await => {
                match check_launch_gate(core, launch_id, id, display_lifetime, false, cx) {
                    Ok(Some(intervened)) => return (Ok(intervened), shared),
                    Err(err) => return (Err(err), shared),
                    Ok(None) => {}
                }
                tracing::info!(
                    "launch: {name} refuses a second instance; opening the window in the user's"
                );
                off(cx, {
                    let (path, profile) = (path.to_path_buf(), profile.to_path_buf());
                    move || record_refusal(&path, &profile, made_profile)
                })
                .await;
                let reset_ok = core.update(cx, |c, _| {
                    let ok = c.launches.reset_for_shared_retry(launch_id).is_ok();
                    c.sync_launch_auth(launch_id);
                    ok
                });
                if !reset_ok {
                    return match check_launch_gate(core, launch_id, id, display_lifetime, false, cx)
                    {
                        Ok(Some(intervened)) => (Ok(intervened), shared),
                        Err(err) => (Err(err), shared),
                        Ok(None) => (
                            Err(ControlError::failed(
                                "launch was cancelled before shared retry",
                            )),
                            shared,
                        ),
                    };
                }
                (
                    launch_now(
                        core,
                        launch_id,
                        display_lifetime,
                        id,
                        name,
                        path,
                        target,
                        asked,
                        cx,
                    )
                    .await,
                    true,
                )
            }
            _ => (result, shared),
        }
    }
}
