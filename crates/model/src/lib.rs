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
pub mod crash;
pub mod cursor_guard;
pub mod debug_gate;
pub mod devtools;
pub mod direct_input;
pub mod display_drag;
pub mod display_picture;
pub mod display_policy;
pub mod elevation;
pub mod ended;
pub mod front_hold;
pub mod give_list;
pub mod glow;
pub mod held;
pub mod hold_takeover;
pub mod ime;
pub mod input_front;
pub mod input_queue;
pub mod inventory;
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
#[cfg_attr(
    test,
    expect(
        clippy::decimal_bitwise_operands,
        clippy::unreadable_literal,
        reason = "scrcpy.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::doc_markdown,
    reason = "scrcpy.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub mod scrcpy;
pub mod screen_edge;
pub mod scroll;
pub mod selection;
pub mod session;
pub mod settings;
pub mod shared_app;
pub mod spaces;
pub mod spares;
pub mod substitute;
pub mod sync;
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
pub mod viewer_gesture;
pub mod viewer_keys;
pub mod viewer_press;
pub mod wallpaper;
pub mod watch;
pub mod window_turn;

pub mod diagnostics;
pub mod peek;
#[cfg_attr(
    test,
    expect(
        clippy::cognitive_complexity,
        clippy::float_cmp,
        clippy::needless_raw_string_hashes,
        clippy::redundant_clone,
        clippy::too_many_lines,
        reason = "phone.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::doc_markdown,
    clippy::fn_params_excessive_bools,
    clippy::nonminimal_bool,
    clippy::redundant_closure_for_method_calls,
    clippy::use_self,
    unused_qualifications,
    reason = "phone.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub mod phone;
#[cfg_attr(
    test,
    expect(
        clippy::float_cmp,
        reason = "phone_tree.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cognitive_complexity,
    clippy::doc_markdown,
    clippy::format_push_string,
    clippy::items_after_statements,
    clippy::struct_excessive_bools,
    clippy::too_many_lines,
    clippy::unnecessary_wraps,
    clippy::unwrap_used,
    clippy::use_self,
    reason = "phone_tree.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub mod phone_tree;
pub mod pointer_geometry;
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
