use super::{Native, keep, send};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;
use std::ptr::NonNull;

/// Force light or dark for screenshots in debug builds:
/// `AGENTSCREEN_APPEARANCE=light|dark`. The system setting stays untouched.
pub(crate) fn debug_appearance() {
    if !cfg!(debug_assertions) {
        return;
    }
    if let Ok(which @ ("light" | "dark")) = std::env::var("AGENTSCREEN_APPEARANCE").as_deref()
        && let Err(error) = set_appearance(which)
    {
        log::warn!("AGENTSCREEN_APPEARANCE ignored: {error}");
    }
}

/// Light, dark, or the system's ("system") for this process's windows
/// alone; other apps and the system setting stay as they are. Whether it
/// changed. Windows opened from here on draw in it; open ones redraw.
pub(crate) fn set_appearance(which: &str) -> Result<bool, String> {
    let name = match which {
        "light" => Some("NSAppearanceNameAqua"),
        "dark" => Some("NSAppearanceNameDarkAqua"),
        "system" => None,
        other => return Err(format!("appearance is light, dark or system, not {other}")),
    };
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let before = forced_appearance();
    let appearance =
        name.and_then(|n| objc2_app_kit::NSAppearance::appearanceNamed(&NSString::from_str(n)));
    NSApplication::sharedApplication(mtm).setAppearance(appearance.as_deref());
    Ok(before != which)
}

/// The appearance `set_appearance` forced: "light", "dark", or "system"
/// when none is.
pub(crate) fn forced_appearance() -> &'static str {
    let Some(mtm) = MainThreadMarker::new() else {
        return "system";
    };
    match NSApplication::sharedApplication(mtm).appearance() {
        None => "system",
        Some(a) if a.name().to_string().contains("Dark") => "dark",
        Some(_) => "light",
    }
}

#[cfg(debug_assertions)]
/// Whether this process's windows draw dark now, forced or by the system.
pub(crate) fn draws_dark() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    NSApplication::sharedApplication(mtm)
        .effectiveAppearance()
        .name()
        .to_string()
        .contains("Dark")
}

#[cfg(debug_assertions)]
/// Pixels per point of the screen for display `id`, or None for no such
/// screen. Main thread.
pub(crate) fn backing_scale(id: u32) -> Option<f64> {
    let mtm = MainThreadMarker::new()?;
    objc2_app_kit::NSScreen::screens(mtm)
        .iter()
        .find_map(|screen| {
            let number = screen
                .deviceDescription()
                .objectForKey(&NSString::from_str("NSScreenNumber"))?;
            let number = number.downcast::<objc2_foundation::NSNumber>().ok()?;
            (number.unsignedIntValue() == id).then(|| screen.backingScaleFactor())
        })
}

/// Report screens being added, removed or rearranged.
pub(crate) fn watch_colors() {
    let center = objc2_foundation::NSNotificationCenter::defaultCenter();
    let block =
        RcBlock::new(|_: NonNull<objc2_foundation::NSNotification>| send(Native::ColorsChanged));
    // SAFETY: the handler `block` has the `void (^)(NSNotification *)` shape this API expects, the
    // center retains it, and the observer it returns is kept alive by `keep`.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(objc2_app_kit::NSSystemColorsDidChangeNotification),
            None,
            Some(&objc2_foundation::NSOperationQueue::mainQueue()),
            &block,
        )
    };
    let observer: Retained<AnyObject> = observer.into();
    keep(observer);
}

/// The user's accent color as sRGB, for light and for dark.
pub(crate) fn accent() -> Option<([f32; 3], [f32; 3])> {
    use objc2_app_kit::{
        NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua, NSColor, NSColorSpace,
    };
    let resolve = |name| -> Option<[f32; 3]> {
        let appearance = NSAppearance::appearanceNamed(name)?;
        let rgb = std::cell::Cell::new(None);
        let block = RcBlock::new(|| {
            let color =
                NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace());
            rgb.set(color.map(|c| {
                [
                    crate::num::to_f32(c.redComponent()),
                    crate::num::to_f32(c.greenComponent()),
                    crate::num::to_f32(c.blueComponent()),
                ]
            }));
        });
        appearance.performAsCurrentDrawingAppearance(&block);
        rgb.get()
    };
    Some((
        // SAFETY: an immutable constant the framework initialises at load; reading it has no other
        // effect.
        resolve(unsafe { NSAppearanceNameAqua })?,
        // SAFETY: an immutable constant the framework initialises at load; reading it has no other
        // effect.
        resolve(unsafe { NSAppearanceNameDarkAqua })?,
    ))
}
