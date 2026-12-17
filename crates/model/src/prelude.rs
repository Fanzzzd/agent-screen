//! `alloc` items missing from `core::prelude` when `crates/model` compiles
//! under `#![cfg_attr(not(test), no_std)]`.

pub(crate) use alloc::borrow::ToOwned;
pub(crate) use alloc::boxed::Box;
pub(crate) use alloc::string::{String, ToString};
pub(crate) use alloc::vec::Vec;
