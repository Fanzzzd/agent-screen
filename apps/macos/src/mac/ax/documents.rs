//! Which of an app's windows are documents the user can work beside.

use super::Element;
use super::ffi::{
    application, try_attribute, try_elements_attribute, try_string_attribute, window_id,
};
use super::window::{INPUT_TIMEOUT, input_timeout};
use agent_screen_model::placement::Described;
use objc2_application_services::AXError;
use objc2_core_foundation::CFBoolean;
use std::time::Instant;

/// The windows an app lists in one `AXWindows` reply. Once the app doesn't
/// answer in time it is asked nothing more.
pub(crate) struct Documents {
    windows: Vec<(u32, Element)>,
    /// Whether the app answered for each window it lists.
    complete: bool,
}

impl Documents {
    pub(crate) fn of(pid: i32) -> Self {
        let app = application(pid);
        input_timeout(&app);
        let listed = try_elements_attribute(&app, "AXWindows");
        let mut complete = listed.is_ok();
        let mut windows = Vec::new();
        for window in listed.unwrap_or_default() {
            input_timeout(&window);
            let asked = Instant::now();
            if let Some(id) = window_id(&window) {
                windows.push((id, window));
                continue;
            }
            complete = false;
            // The lookup doesn't say why it failed.
            if asked.elapsed() >= INPUT_TIMEOUT {
                break;
            }
        }
        Self { windows, complete }
    }

    /// What window `id` is. An ordinary one (`AXStandardWindow`) that isn't
    /// modal is a document.
    pub(crate) fn describe(&mut self, id: u32) -> Described {
        let Some((_, window)) = self.windows.iter().find(|(known, _)| *known == id) else {
            return if self.complete {
                Described::Nothing
            } else {
                Described::Unread
            };
        };
        let read = try_string_attribute(window, "AXSubrole").and_then(|subrole| {
            let modal = try_attribute(window, "AXModal")?;
            Ok((subrole, modal))
        });
        match read {
            Ok((None, _)) => Described::Nothing,
            Ok((Some(subrole), modal)) => {
                let modal =
                    modal.and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
                if subrole == "AXStandardWindow" && modal != Some(true) {
                    Described::Document
                } else {
                    Described::Other
                }
            }
            Err(error) => {
                if error == AXError::CannotComplete {
                    self.windows.clear();
                    self.complete = false;
                }
                Described::Unread
            }
        }
    }
}
