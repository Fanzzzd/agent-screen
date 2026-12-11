//! Peek, the Viewer and the menu bar icon.

pub mod cards;
pub mod device_card;
pub mod displays;
pub mod input_bar;
pub mod kit;
pub mod peek;
pub mod pointer;
pub mod recordings;
pub mod reply_field;
pub mod setup;
pub mod shell;
pub mod status;
pub mod stream;
pub mod theme;
#[expect(
    clippy::redundant_clone,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    reason = "ui/viewer.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub mod viewer;
pub mod window_picker;
