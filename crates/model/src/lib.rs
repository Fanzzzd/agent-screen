//! Agent Screen's domain rules, shared by the app on every platform: Agent
//! Displays and their lifecycle, window records and fates, key chords, and
//! the DevTools pipe's drags.
//! Nothing here touches the OS.

pub mod access;
pub mod agent_browser;
pub mod alerts;
pub mod arrangement;
pub mod autonomy;
pub mod bring_out;
pub mod budget;
pub mod card;
pub mod claims;
pub mod connect_policy;
pub mod devtools;
pub mod display_picture;
pub mod ended;
pub mod front_hold;
pub mod glow;
pub mod held;
pub mod input_queue;
pub mod key_hold;
pub mod key_window;
pub mod keychord;
pub mod landing;
pub mod launch;
pub mod location;
pub mod mcp_process;
pub mod menu_press;
pub mod model;
pub mod new_window;
pub mod numbers;
pub mod open_menu;
pub mod placement;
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
pub mod screen_edge;
pub mod scroll;
pub mod selection;
pub mod session;
pub mod shared_app;
pub mod spaces;
pub mod spares;
pub mod substitute;
pub mod takeover_end;
pub mod tcc_reset;
pub mod tree;
pub mod type_ahead;
pub mod typing;
pub mod user_activity;
pub mod viewer_keys;
pub mod viewer_press;
pub mod watch;

pub mod diagnostics;
pub mod peek;
pub mod pointer_geometry;
pub mod web_preview;
