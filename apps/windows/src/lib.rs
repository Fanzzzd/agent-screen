//! Agent Screen Windows backend, control daemon, and GPUI 0.3 desktop shell.
//!
//! Layers (lowest first, enforced by `.github/scripts/check-architecture.py`):
//! - `win`: Windows OS bridges (DPAPI, `SudoVDA` IOCTL, CCD topology, Win32 windows/input, WGC, pipe ACLs, tray/popup styling).
//! - `i18n`: Bilingual UI copy (`en` / `zh-Hans`).
//! - `core`: Shared state store, virtual display registry, Takeover, Input Queue, and request dispatch.
//! - `control`: Windows Named Pipe control server speaking the v2 MCP pipe & v1 NDJSON protocol.
//! - `ui`: GPUI 0.3 desktop UI (Peek, Viewer, Takeover, floating non-activating Approval Card, Setup & Diagnostics).
//! - `cli`: Command-line interface (`ui`, `serve`, `mcp`, `diagnostics`, `state`).

pub mod cli;
pub mod control;
pub mod core;
pub(crate) mod i18n;
pub mod ui;
pub mod win;
