//! Peek, the Viewer and the menu bar icon.

pub(crate) mod cards;
#[cfg_attr(
    test,
    expect(
        clippy::float_cmp,
        reason = "ui/device_card.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::cast_precision_loss,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::too_many_lines,
    unreachable_pub,
    reason = "ui/device_card.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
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
#[cfg_attr(
    test,
    expect(
        clippy::float_cmp,
        reason = "ui/viewer.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
    )
)]
#[expect(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cognitive_complexity,
    clippy::doc_markdown,
    clippy::ignored_unit_patterns,
    clippy::let_underscore_must_use,
    clippy::redundant_clone,
    clippy::redundant_closure_for_method_calls,
    clippy::semicolon_if_nothing_returned,
    clippy::too_many_lines,
    clippy::use_self,
    unreachable_pub,
    reason = "ui/viewer.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
pub(crate) mod viewer;
pub(crate) mod window_picker;
