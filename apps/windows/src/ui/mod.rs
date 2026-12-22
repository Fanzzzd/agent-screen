//! GPUI 0.3 Windows desktop shell backed by the shared `agent_screen_ui` design
//! system: sidebar navigation, Peek, Viewer, Takeover, floating non-activating
//! Input Queue Approval Card, and Setup & Diagnostics.

pub mod app;
pub mod displays_view;
pub mod kit;
mod panel;
mod picker;
pub mod popup;
pub mod setup_view;
pub mod state;
pub mod views;

#[cfg(test)]
mod tests;

pub use app::run_desktop_app;
pub use state::{UiAction, UiTab, WindowsUiState};
