//! Low-level Windows OS bridges (DPAPI, `SudoVDA`, CCD, Win32 windows/input, WGC, Named Pipe ACLs).
//!
//! Layer rule: `win/` never reaches up into `core/`, `control/`, or `cli`.

pub mod capture;
pub mod ccd;
pub mod dpapi;
pub mod pipe_security;
pub mod sudovda;
pub mod windows;
