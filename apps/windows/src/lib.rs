//! Agent Screen Windows backend and control daemon.
//!
//! Layers (lowest first, enforced by `.github/scripts/check-architecture.py`):
//! - `win`: Windows OS bridges (DPAPI, `SudoVDA` IOCTL, CCD topology, Win32 windows/input, WGC, pipe ACLs).
//! - `core`: Shared state store, virtual display registry, and request dispatch.
//! - `control`: Windows Named Pipe control server speaking the v2 MCP pipe & v1 NDJSON protocol.
//! - `cli`: Command-line interface (`mcp`, `diagnostics`, `state`, daemon entrypoint).

pub mod cli;
pub mod control;
pub mod core;
pub mod win;
