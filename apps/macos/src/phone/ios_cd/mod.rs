//! iOS 27+ zero-Xcode, zero-WDA CoreDevice control engine (ADR 0037).
//!
//! Powered by pure-Rust `idevice` over stock macOS `/var/run/usbmuxd`:
//! `CoreDeviceProxy` -> `jktcp` userspace TCP/UDP tunnel (`mss = 1440`) ->
//! `CryptexdClient` + Apple TSS `27B52` DDI mount -> `DisplayServiceClient`
//! plaintext RTP/HEVC decoded via VideoToolbox + `UniversalHidServiceClient`
//! / `IndigoHidClient` / `PasteboardServiceClient` / `ScreenCaptureServiceClient`.

#![deny(clippy::let_underscore_must_use)]

pub(crate) mod ddi;
pub(crate) mod input;
pub(crate) mod pair;
pub(crate) mod session;
pub(crate) mod video;

/// `e2e`-only debug hook for exercising the CoreDevice engine in isolation
/// during Phase 2 Track E and Phase 4 clean-customer gates.
pub(crate) fn debug_handle(
    op: &str,
    _args: &serde_json::Map<String, serde_json::Value>,
) -> Result<serde_json::Value, String> {
    Err(format!(
        "debugIosCd op '{op}' is not wired yet (Phase 2 Track E)"
    ))
}
