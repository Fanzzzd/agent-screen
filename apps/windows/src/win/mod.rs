//! Low-level Windows OS bridges (DPAPI, `SudoVDA`, CCD, Win32 windows/input,
//! WGC, Named Pipe ACLs, UIA, guarded `SendInput`, and `WH_MOUSE_LL` cursor guard).
//!
//! Layer rule: `win/` never reaches up into `core/`, `control/`, or `cli`.

pub mod background;
pub mod capture;
pub mod ccd;
pub mod cursor_guard;
#[cfg(any(windows, test))]
mod delivery;
pub mod dpapi;
pub mod input;
pub mod pipe_security;
pub mod sudovda;
pub mod uia;
pub mod window_placement;
pub mod window_style;
pub mod windows;
