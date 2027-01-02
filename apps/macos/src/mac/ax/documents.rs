//! Which of an app's windows are documents the user can work beside.

use super::Element;
use super::ffi::{
    application, try_attribute, try_elements_attribute, try_string_attribute, window_id,
};
use super::window::input_timeout;
use objc2_application_services::AXError;
use objc2_core_foundation::CFBoolean;
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_millis(150);

/// The windows an app lists in one `AXWindows` reply. Once the app doesn't
/// answer in time it is asked nothing more.
pub(crate) struct Documents(Vec<(u32, Element)>);

impl Documents {
    pub(crate) fn of(pid: i32) -> Self {
        let app = application(pid);
        input_timeout(&app);
        let listed = try_elements_attribute(&app, "AXWindows").unwrap_or_default();
        let asked = Instant::now();
        let ids = listed.into_iter().filter_map(|window| {
            input_timeout(&window);
            let id = window_id(&window).filter(|&id| id != 0)?;
            Some((id, window))
        });
        // A lookup that fails doesn't say whether it ran out of time.
        Self(ids.take_while(|_| asked.elapsed() < PATIENCE).collect())
    }

    /// Whether `id` is an ordinary window (`AXStandardWindow`) that isn't
    /// modal: no dialog, panel or pop-up. None when the app doesn't say, as
    /// for a window it draws and doesn't list.
    pub(crate) fn contains(&mut self, id: u32) -> Option<bool> {
        let (_, window) = self.0.iter().find(|(known, _)| *known == id)?;
        let read = try_string_attribute(window, "AXSubrole").and_then(|subrole| {
            let modal = try_attribute(window, "AXModal")?;
            Ok((subrole, modal))
        });
        match read {
            Ok((subrole, modal)) => {
                let modal =
                    modal.and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
                Some(subrole? == "AXStandardWindow" && modal != Some(true))
            }
            Err(AXError::CannotComplete) => {
                self.0.clear();
                None
            }
            Err(_) => None,
        }
    }
}
