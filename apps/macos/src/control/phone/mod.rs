//! Connected Phone Screens on the control socket (ADR 0033). An agent
//! attaches with `useDisplay` and `phone`, and gets a display handle of
//! kind `phone`. The display methods agents already use (`screenshot`,
//! `click`, `drag`, `scroll`, `type`, `key`, `listWindows`,
//! `windowState`, `elementAction`, `launchApp`, `requestHelp`,
//! `requestControl`, `waitForControl`, `endDisplay`) then reach the phone
//! through [`on_display`]. Input goes to the phone over ADB, WebDriverAgent,
//! or SkyLight events posted to the mirroring or Simulator process, never
//! through the user's pointer or keyboard.

mod attach;
mod lookup;
mod ops;
mod takeover;
mod tree;

pub(super) use attach::use_phone;
pub(super) use lookup::{phone_for, phones_json};
pub(super) use ops::on_display;

use crate::phone::{self, PhoneShot};
use agent_screen_model::phone::PhoneInfo;
use agent_screen_model::phone_caps::base_caps;
use gpui::AsyncApp;

/// The phone's screen is its one window: `listWindows` names it with this
/// id, and `windowState` and `elementAction` take it.
const SCREEN_WINDOW: i64 = 1;

/// Whether `info`'s route connects inside `capture()` instead of before it,
/// so an unavailable phone still takes operations (ADR 0037).
fn prepares_on_capture(info: &PhoneInfo) -> bool {
    base_caps(info.route).prepares_on_capture
}

/// A screenshot of `info`, with the frame decoded for Peek and the Viewer.
/// Blocking: run it with `off`.
fn capture_frame(
    info: &PhoneInfo,
) -> Result<(PhoneShot, Option<phone::stream::SendPixelBuffer>), String> {
    let shot = phone::capture(info)?;
    let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
        .ok()
        .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
    Ok((shot, decoded))
}

fn push_decoded_frame_to_ui(
    phone_id: String,
    pb: phone::stream::SendPixelBuffer,
    cx: &mut AsyncApp,
) {
    cx.update(|cx| {
        if let Some(streams) = phone::stream::global() {
            streams.update(cx, |s, cx| s.push_pixel_buffer(phone_id, pb, cx));
        }
    });
}
