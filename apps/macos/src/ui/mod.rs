//! Peek, the Viewer and the menu bar icon.

pub(crate) mod cards;
pub(crate) mod device_card;
pub(crate) mod displays;
pub(crate) mod input_bar;
pub(crate) mod kit;
pub(crate) mod peek;
pub(crate) mod pointer;
pub(crate) mod recordings;
pub(crate) mod reply_field;
pub(crate) mod setup;
pub(crate) mod shell;
pub(crate) mod status;
pub(crate) mod stream;
pub(crate) mod theme;
#[expect(
    clippy::redundant_clone,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    reason = "ui/viewer.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub(crate) mod viewer;
pub(crate) mod window_picker;
