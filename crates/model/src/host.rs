//! Narrow `std` facade for `crates/model`.
//!
//! `crates/model` is `#![cfg_attr(not(test), no_std)]` so production domain
//! modules cannot name `std::fs`, `std::net`, `std::os`, `std::env`,
//! `std::process`, `std::thread`, or `std::io` at compile time. Only the
//! pure value/synchronization types below are re-exported from this single
//! private `extern crate std` boundary; their remaining OS-querying inherent
//! methods (`Instant::{now, elapsed}` and `Path` filesystem probes) are banned
//! in `crates/model/clippy.toml` and verified by `test-model-isolation.sh`.
//!
//! `HashMap` and `HashSet` are intentionally kept here rather than replaced
//! with unseeded hashing: `RandomState` seeds once per thread from OS entropy,
//! which is the `HashDoS` defense for untrusted text keys (`phone_tree`, `watch`).

extern crate std;

pub(crate) use std::collections::{HashMap, HashSet};
pub(crate) use std::ffi::OsStr;
pub(crate) use std::path::{Component, Path, PathBuf};
pub(crate) use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
pub(crate) use std::time::Instant;
