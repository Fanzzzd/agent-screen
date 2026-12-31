use super::{Gate, PostedInput, Press};
use crate::win::windows::WindowError;

pub fn post_input(_: u64, _: &PostedInput<'_>, _: Gate<'_>) -> Result<(), WindowError> {
    Err(WindowError::UnsupportedPlatform)
}

pub fn cancel_press(_: u64, _: Press) {}

pub const fn held_in(_: u64, _: Press) -> Option<u64> {
    None
}

pub fn stop_moves(_: u64) {}
