use super::{AsyncApp, AttachAttempt, Core, Entity, PhoneInfo, PhonePlatform, off, phone};
use crate::phone::ios_usb::{FirstShotError, RouteCheck};

pub(super) struct FirstShot {
    pub check: RouteCheck,
    pub result: Result<(phone::PhoneShot, Option<phone::stream::SendPixelBuffer>), FirstShotError>,
}

fn first_screenshot(target: &PhoneInfo) -> FirstShot {
    let (check, result) =
        if target.platform == PhonePlatform::IosUsb && !phone::is_test_phone(&target.id) {
            phone::ios_usb::capture_for_attach(&target.serial)
        } else {
            let shot = phone::capture(target).map_err(FirstShotError::Screenshot);
            (RouteCheck::unrouted(), shot)
        };
    let result = result.map(|shot| {
        let decoded = phone::frame::decode_to_pixel_buffer(&shot.png, Some(1080))
            .ok()
            .map(|(pb, _, _)| phone::stream::SendPixelBuffer(pb));
        (shot, decoded)
    });
    FirstShot { check, result }
}

pub(super) async fn capture(
    core: &Entity<Core>,
    target: &PhoneInfo,
    attempt: AttachAttempt,
    cx: &mut AsyncApp,
) -> FirstShot {
    let info = target.clone();
    let mut shot = off(cx, move || first_screenshot(&info)).await;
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
