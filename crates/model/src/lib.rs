//! Agent Screen's domain rules, shared by the app on every platform: Agent
//! Displays and their lifecycle, window records and fates, key chords, and
//! the `DevTools` pipe's drags.
//! Nothing here touches the OS.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), no_std)]

#[macro_use]
extern crate alloc;

mod host;
#[cfg(not(test))]
mod prelude;

pub mod access;
pub mod activation_hold;
pub mod agent_browser;
pub mod alerts;
pub mod app_notes;
pub mod app_turn;
pub mod arrangement;
pub mod assist;
pub mod autonomy;
pub mod bring_out;
pub mod budget;
pub mod card;
pub mod catch_workers;
pub mod claims;
pub mod connect_policy;
pub mod containment;
pub mod continuous_corner;
pub mod crash;
pub mod cursor_guard;
pub mod debug_gate;
pub mod devtools;
pub mod direct_input;
pub mod display_drag;
pub mod display_picture;
pub mod display_policy;
pub mod elevation;
pub mod end_transaction;
pub mod ended;
pub mod front_hold;
pub mod give_list;
pub mod glow;
pub mod held;
pub mod hidden;
pub mod hold_takeover;
pub mod hosted_panel;
pub mod i18n;
pub mod ime;
pub mod input_front;
pub mod input_lock;
pub mod input_queue;
pub mod inventory;
pub mod kept_catches;
pub mod key_hold;
pub mod key_window;
pub mod keychord;
pub mod landing;
pub mod launch;
pub mod launch_front;
pub mod location;
pub mod mcp_process;
pub mod menu_guard;
pub mod menu_press;
pub mod model;
pub mod new_window;
pub mod numbers;
pub mod omniwm_claims;
pub mod open_menu;
pub mod physical_display;
pub mod placement;
pub mod pointer_turn;
pub mod popup_hold;
pub mod presence;
pub mod real_click;
pub mod real_drag;
pub mod recording_playback;
pub mod regather;
pub mod remote_view;
pub mod report;
pub mod request;
pub mod retry;
pub mod returns;
pub mod scrcpy;
pub mod screen_edge;
pub mod scroll;
pub mod selection;
pub mod session;
pub mod settings;
pub mod shared_app;
pub mod spaces;
pub mod spares;
pub mod stranding;
pub mod substitute;
pub(crate) mod sync;
pub mod takeover_end;
pub mod tap_health;
pub mod tcc_reset;
pub mod transit;
pub mod tree;
pub mod type_ahead;
pub mod typing;
pub mod uc;
pub mod update;
pub mod user_activity;
pub mod viewer_frame;
pub mod viewer_keys;
pub mod viewer_portal;
#[cfg(test)]
#[path = "viewer_portal/tests/mod.rs"]
mod viewer_portal_tests;
pub mod viewer_press;
pub mod wallpaper;
pub mod watch;
pub mod window_turn;

pub mod diagnostics;
pub mod ios_coredevice;
pub mod peek;
pub mod phone;
pub mod phone_action;
pub mod phone_caps;
pub mod phone_tree;
pub mod pointer_geometry;
pub mod remote_phone;
pub mod stream_policy;
pub mod touch_scroll;
pub mod web_preview;

/// Arbitrary monotonic epoch for unit tests of pure time-window logic.
#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    reason = "Instant has no public constructor; tests create a single arbitrary epoch"
)]
pub(crate) fn test_instant() -> std::time::Instant {
    std::time::Instant::now()
}
