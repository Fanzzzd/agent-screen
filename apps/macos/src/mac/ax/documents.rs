//! Which of an app's windows are documents the user can work beside.

use super::Element;
use super::ffi::{application, try_attribute, try_string_attribute, window_id};
use super::window::input_timeout;
use objc2_application_services::AXError;
use objc2_core_foundation::{CFArray, CFBoolean};

/// An app's windows from one `AXWindows` reply. Once the app doesn't answer
/// in time it is asked nothing more.
pub(crate) struct Documents {
    windows: Vec<(u32, Element)>,
    /// Whether every window of the app is among them.
    complete: bool,
}

impl Documents {
    pub(crate) fn of(pid: i32) -> Self {
        Self::read(pid).unwrap_or(Self {
            windows: Vec::new(),
            complete: false,
        })
    }

    fn read(pid: i32) -> Option<Self> {
        let app = application(pid);
        input_timeout(&app);
        let listed = try_attribute(&app, "AXWindows").ok()??;
        let count = listed.downcast_ref::<CFArray>()?.len();
        let windows: Vec<_> = super::ffi::elements(&listed)
            .into_iter()
            .filter_map(|window| {
                input_timeout(&window);
                window_id(&window)
                    .filter(|&id| id != 0)
                    .map(|id| (id, window))
            })
            .collect();
        let complete = windows.len() == count;
        Some(Self { windows, complete })
    }

    /// Whether `id` is an ordinary window (`AXStandardWindow`) that isn't
    /// modal: no dialog, panel or pop-up. None when the app doesn't say.
    pub(crate) fn contains(&mut self, id: u32) -> Option<bool> {
        let Some((_, window)) = self.windows.iter().find(|(known, _)| *known == id) else {
            return self.complete.then_some(false);
        };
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
                self.windows.clear();
                self.complete = false;
                None
            }
            Err(_) => None,
        }
    }
}
