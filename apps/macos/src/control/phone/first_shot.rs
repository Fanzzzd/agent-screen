use super::{AsyncApp, AttachAttempt, Core, Entity, PhoneInfo, PhonePlatform, off, phone};
use crate::phone::{FirstShotError, RouteCheck};
use base64::Engine;

pub(super) struct Screenshot {
    pub width: u32,
    pub height: u32,
    pub data: String,
}

impl From<phone::PhoneShot> for Screenshot {
    fn from(shot: phone::PhoneShot) -> Self {
        Self {
            width: shot.width,
            height: shot.height,
            data: base64::engine::general_purpose::STANDARD.encode(shot.png),
        }
    }
}

pub(super) struct FirstShot {
    pub check: RouteCheck,
    pub result: Result<Screenshot, FirstShotError>,
}

fn first_screenshot(target: &PhoneInfo, route_gen: u64) -> FirstShot {
    let (check, result) = phone::capture_for_attach(target, route_gen);
    FirstShot {
        check,
        result: result.map(Screenshot::from),
    }
}

pub(super) async fn capture(
    core: &Entity<Core>,
    target: &PhoneInfo,
    attempt: AttachAttempt,
    cx: &mut AsyncApp,
) -> FirstShot {
    let info = target.clone();
    let route_gen = phone::route_generation(&info.id);
    let mut shot = off(cx, move || first_screenshot(&info, route_gen)).await;
    if target.platform == PhonePlatform::IosUsb
        && !matches!(shot.result, Err(FirstShotError::Unavailable(_)))
        && core.read_with(cx, |c, _| {
            c.phones
                .usb_needs_recheck(&target.id, attempt, shot.check.order)
        })
    {
        // Revalidate once. A further loss during this await is caught by
        // finish_usb_attach when it commits the result on the main thread.
        let udid = target.serial.clone();
        let original = shot.check;
        let (check, status) = off(cx, move || original.recheck(&udid)).await;
        shot.check = check;
        shot.result = status.and(shot.result);
    }
    shot
}
