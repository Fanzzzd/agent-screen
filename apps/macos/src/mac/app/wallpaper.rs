use crate::i18n::t;
use crate::model::DisplayId;
use agent_screen_model::wallpaper::Choice;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWorkspace};
use objc2_foundation::{NSNumber, NSObjectProtocol, NSString};
use std::path::Path;

/// Where Agent Screen keeps the picture the user chose for Agent Displays.
pub(super) fn support_folder() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(Path::new(&home).join("Library/Application Support/Agent Screen"))
}

/// The picture the user chose for Agent Displays, if any: a copy, so moving
/// or deleting the original changes nothing.
pub fn custom_wallpaper() -> Option<std::path::PathBuf> {
    std::fs::read_dir(support_folder()?)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wallpaper-"))
        })
}

/// Keep a copy of `picture` as the user's picture for Agent Displays and
/// choose it. Each copy gets a new name: macOS skips setting a picture
/// whose URL it already shows.
pub fn set_custom_wallpaper(picture: &Path) -> Result<(), String> {
    let folder = support_folder().ok_or("no home folder")?;
    if let Some(old) = custom_wallpaper() {
        std::fs::remove_file(&old).map_err(|e| format!("{}: {e}", old.display()))?;
    }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let extension = picture
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let copy = folder.join(format!("wallpaper-{stamp}.{extension}"));
    std::fs::copy(picture, &copy).map_err(|e| format!("{}: {e}", picture.display()))?;
    choose_wallpaper(Choice::Custom)
}

/// The built-in pictures, `wallpaper::BUILT_IN`'s ids with each picture and
/// its Settings thumbnail. Inside the binary, so they work wherever the app
/// runs from, as `own_picture` does.
pub const BUILT_IN_PICTURES: [(&str, &[u8], &[u8]); 5] = [
    (
        "indigo",
        include_bytes!("../../../assets/wallpapers/indigo.png"),
        include_bytes!("../../../assets/wallpapers/thumbs/indigo.png"),
    ),
    (
        "paper",
        include_bytes!("../../../assets/wallpapers/paper.png"),
        include_bytes!("../../../assets/wallpapers/thumbs/paper.png"),
    ),
    (
        "mist",
        include_bytes!("../../../assets/wallpapers/mist.png"),
        include_bytes!("../../../assets/wallpapers/thumbs/mist.png"),
    ),
    (
        "amber",
        include_bytes!("../../../assets/wallpapers/amber.png"),
        include_bytes!("../../../assets/wallpapers/thumbs/amber.png"),
    ),
    (
        "sky",
        include_bytes!("../../../assets/wallpapers/sky.png"),
        include_bytes!("../../../assets/wallpapers/thumbs/sky.png"),
    ),
];

/// The picture Agent Displays wear (`wallpaper::Choice::load`), kept in
/// the instance's store: the e2e instance has its own, so a test never
/// changes the user's.
pub fn wallpaper_choice() -> Choice {
    use agent_screen_store::records::DesktopPicture;
    let stored = crate::state::store().get::<DesktopPicture>().map(|p| p.0);
    Choice::load(stored.as_deref(), custom_wallpaper().is_some())
}

/// Keep `choice` for Agent Displays. Showing it is `label_display`'s job.
pub fn choose_wallpaper(choice: Choice) -> Result<(), String> {
    use agent_screen_store::records::DesktopPicture;
    if crate::state::store().put(&DesktopPicture(choice.as_str().into())) {
        Ok(())
    } else {
        Err("couldn't save the choice".into())
    }
}

/// The copy of built-in picture `id` that `setDesktopImageURL` takes, in
/// this instance's folder, named by its content (`wallpaper::file_name`).
/// Written the first time, when older copies of it go. Each instance has
/// its own folder, so a build with other artwork, or a test, never removes
/// the copy another instance's displays show.
fn built_in_picture(id: &str) -> Option<std::path::PathBuf> {
    use agent_screen_model::wallpaper;
    static NAMES: std::sync::OnceLock<Vec<(&'static str, String)>> = std::sync::OnceLock::new();
    let names = NAMES.get_or_init(|| {
        BUILT_IN_PICTURES
            .iter()
            .map(|(id, bytes, _)| (*id, wallpaper::file_name(id, bytes)))
            .collect()
    });
    let (_, name) = names.iter().find(|(i, _)| *i == id)?;
    let folder = support_folder()?.join(match agent_screen_mcp::endpoint::instance() {
        Some(instance) => format!("Wallpapers {instance}"),
        None => "Wallpapers".into(),
    });
    let path = folder.join(name);
    if path.exists() {
        return Some(path);
    }
    let (_, bytes, _) = BUILT_IN_PICTURES.iter().find(|(i, _, _)| *i == id)?;
    std::fs::create_dir_all(&folder).ok()?;
    for old in std::fs::read_dir(&folder).ok()?.flatten() {
        let stale = old
            .file_name()
            .to_str()
            .is_some_and(|n| wallpaper::is_copy_of(n, id));
        if stale {
            let _ = std::fs::remove_file(old.path());
        }
    }
    if let Err(error) = std::fs::write(&path, bytes) {
        log::warn!("wallpaper: {}: {error}", path.display());
        return None;
    }
    Some(path)
}

/// The file the chosen picture is in, for a screen. Agent Screen's own
/// when the choice's picture can't be had.
fn chosen_picture(screen: &NSScreen) -> Option<std::path::PathBuf> {
    match wallpaper_choice() {
        Choice::Default => None,
        Choice::BuiltIn(id) => built_in_picture(id),
        Choice::Custom => custom_wallpaper(),
    }
    .or_else(|| own_picture(screen))
}

/// Agent Screen's own picture for `screen`: drawn at the screen's size
/// with its name (`display_picture`), kept in the support folder, where it
/// stays put however the app was opened, from a disk image or a moved
/// bundle. Drawn once per name, size and language.
fn own_picture(screen: &NSScreen) -> Option<std::path::PathBuf> {
    use agent_screen_model::display_picture;
    let name = screen.localizedName().to_string();
    let frame = screen.frame();
    let scale = screen.backingScaleFactor().max(1.0);
    let (width, height) = (
        (frame.size.width * scale).round() as u32,
        (frame.size.height * scale).round() as u32,
    );
    if width == 0 || height == 0 {
        return None;
    }
    let lang = match crate::i18n::lang() {
        crate::i18n::Lang::En => "en",
        crate::i18n::Lang::ZhHans => "zh",
    };
    let folder = support_folder()?.join("Display Pictures");
    let path = folder.join(display_picture::file_name(&name, width, height, lang));
    if path.exists() {
        return Some(path);
    }
    std::fs::create_dir_all(&folder).ok()?;
    let drawing = std::time::Instant::now();
    let drawn = draw_picture(&name, width, height, &path);
    log::info!(
        "drew the desktop picture for {name} at {width}x{height} in {} ms: {drawn}",
        drawing.elapsed().as_millis()
    );
    drawn.then_some(path)
}

/// Draw Agent Screen's picture, `name` over a line on what the display is,
/// `width` × `height` pixels, as a PNG at `path`.
fn draw_picture(name: &str, width: u32, height: u32, path: &Path) -> bool {
    use agent_screen_model::display_picture::{self, BACKGROUND};
    use objc2::AnyThread;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{
        NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSColorSpace,
        NSDeviceRGBColorSpace, NSFont, NSFontAttributeName, NSForegroundColorAttributeName,
        NSGraphicsContext, NSStringDrawing,
    };
    use objc2_foundation::{NSAttributedStringKey, NSDictionary, NSPoint, NSRect, NSSize};

    let Some(rep) = (unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }) else {
        return false;
    };
    let Some(rep) = rep.bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
    else {
        return false;
    };
    let Some(context) = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep) else {
        return false;
    };
    let (w, h) = (f64::from(width), f64::from(height));
    let layout = display_picture::layout(w, h);
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    let channel = |c: u8| f64::from(c) / 255.0;
    NSColor::colorWithSRGBRed_green_blue_alpha(
        channel(BACKGROUND.0),
        channel(BACKGROUND.1),
        channel(BACKGROUND.2),
        1.0,
    )
    .setFill();
    NSBezierPath::fillRect(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(w, h)));
    // One centered line of `text` at `size`, shrunk to fit the width.
    let line = |text: &str, size: f64, bold: bool, alpha: f64, center: f64| {
        let text = NSString::from_str(text);
        let attributes = |size: f64| {
            let font = if bold {
                NSFont::boldSystemFontOfSize(size)
            } else {
                NSFont::systemFontOfSize(size)
            };
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha);
            let (font, color): (&AnyObject, &AnyObject) = (&font, &color);
            let keys: [&NSAttributedStringKey; 2] =
                unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
            NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(&keys, &[font, color])
        };
        let measured = unsafe { text.sizeWithAttributes(Some(&attributes(size))) };
        let size = display_picture::fit(size, measured.width, layout.max_width);
        let attributes = attributes(size);
        let fitted = unsafe { text.sizeWithAttributes(Some(&attributes)) };
        unsafe {
            text.drawAtPoint_withAttributes(
                NSPoint::new(
                    ((w - fitted.width) / 2.0).round(),
                    (center - fitted.height / 2.0).round(),
                ),
                Some(&attributes),
            )
        };
    };
    line(name, layout.title_size, true, 1.0, layout.title_center);
    line(
        t(
            "An AI agent's display, removed when it's done",
            "AI 智能体的显示器，用完即移除",
        ),
        layout.tagline_size,
        false,
        0.78,
        layout.tagline_center,
    );
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    let Some(png) = (unsafe {
        rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }) else {
        return false;
    };
    png.writeToFile_atomically(&NSString::from_str(&path.to_string_lossy()), true)
}

/// Give an Agent Display its desktop picture: the user's choice, or
/// Agent Screen's own, which names it, so System Settings, which shows
/// each display with its desktop, tells it apart from the user's monitors.
/// False when its screen isn't listed yet or the picture couldn't be set.
/// Main thread only (`NSWorkspace.setDesktopImageURL` requires the main
/// thread).
pub fn label_display(display: DisplayId, mtm: MainThreadMarker) -> bool {
    let Some(screen) = NSScreen::screens(mtm).iter().find(|screen| {
        screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .is_some_and(|n| n.unsignedIntValue() == display)
    }) else {
        return false;
    };
    let Some(picture) = chosen_picture(&screen) else {
        return false;
    };
    let url =
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&picture.to_string_lossy()));
    // macOS remembers a display's picture by its serial, and serials come
    // back: setting it again costs up to seconds for nothing.
    let workspace = NSWorkspace::sharedWorkspace();
    if workspace
        .desktopImageURLForScreen(&screen)
        .is_some_and(|now| now.isEqual(Some(&url)))
    {
        log::debug!("display {display}: desktop picture already set");
        return true;
    }
    let options = objc2_foundation::NSDictionary::new();
    match unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) } {
        Ok(()) => true,
        Err(error) => {
            log::warn!(
                "display {display}: macOS refused the desktop picture {}: {}",
                picture.display(),
                error.localizedDescription()
            );
            false
        }
    }
}

thread_local! {
    static SCREEN_NAMES: std::cell::RefCell<(u64, std::collections::HashMap<DisplayId, String>)> =
        std::cell::RefCell::new((0, std::collections::HashMap::new()));
}

pub fn forget_screen_names() {
    SCREEN_NAMES.with(|c| c.borrow_mut().1.clear());
}

/// The localized name of the screen showing `display`. Main thread only.
/// Cached per `cg::display_change_stamp()` and cleared on screen parameter
/// changes to avoid repeated `SLSCopyDisplayInfoDictionary` IPCs.
pub fn screen_name(display: DisplayId, mtm: MainThreadMarker) -> Option<String> {
    let stamp = crate::mac::cg::display_change_stamp();
    if let Some(name) = SCREEN_NAMES.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.0 != stamp {
            cache.0 = stamp;
            cache.1.clear();
            return None;
        }
        cache.1.get(&display).cloned()
    }) {
        return Some(name);
    }
    let found = NSScreen::screens(mtm).iter().find_map(|screen| {
        let number = screen
            .deviceDescription()
            .objectForKey(&NSString::from_str("NSScreenNumber"))?;
        let number = number.downcast::<NSNumber>().ok()?;
        (number.unsignedIntValue() == display).then(|| screen.localizedName().to_string())
    });
    if let Some(ref name) = found {
        SCREEN_NAMES.with(|c| {
            let mut cache = c.borrow_mut();
            if cache.0 != stamp {
                cache.0 = stamp;
                cache.1.clear();
            }
            cache.1.insert(display, name.clone());
        });
    }
    found
}
