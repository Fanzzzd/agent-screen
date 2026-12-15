//! macOS: `CGVirtualDisplay`, ScreenCaptureKit, SkyLight input, Accessibility.

pub(crate) mod activity;
pub(crate) mod aerospace;
pub(crate) mod alerts;
pub(crate) mod app;
pub(crate) mod app_turn;
pub(crate) mod armed_hold;
pub(crate) mod assist;
pub(crate) mod ax;
pub(crate) mod capture;
pub(crate) mod catch;
pub(crate) mod cg;
pub(crate) mod claims;
pub(crate) mod click_diagnostics;
pub(crate) mod colorsync;
pub(crate) mod cursor_guard;
pub(crate) mod devtools;
pub(crate) mod display;
pub(crate) mod hang;
pub(crate) mod hotkey;
pub(crate) mod ime;
pub(crate) mod input;
pub(crate) mod key_hold;
pub(crate) mod keychain;
pub(crate) mod launch_front;
pub(crate) mod menu_guard;
pub(crate) mod menubar;
pub(crate) mod mux;
pub(crate) mod native;
pub(crate) mod notify;
pub(crate) mod passthrough;
pub(crate) mod permissions;
pub(crate) mod playback;
pub(crate) mod popups;
pub(crate) mod real_input;
pub(crate) mod recording;
pub(crate) mod relocate;
#[cfg(test)]
mod scan_bench;
pub(crate) mod screenshot;
pub(crate) mod shared_app;
pub(crate) mod spaces;
pub(crate) mod uc;
pub(crate) mod update;
pub(crate) mod viewer_input;
pub(crate) mod windows;

pub(crate) use native::menu_bar_height as menubar_height;
