//! GPUI 0.3 Windows desktop shell: Peek, Viewer, Takeover, floating
//! non-activating Input Queue Approval Card, and Setup & Diagnostics.

pub mod app;
pub mod components;
pub mod state;
pub mod theme;
pub mod views;

#[cfg(test)]
mod tests;

pub use app::run_desktop_app;
pub use state::{UiAction, UiTab, WindowsUiState};
