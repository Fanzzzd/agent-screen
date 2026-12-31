use crate::i18n::t;
use crate::model::DisplayId;
use agent_screen_model::wallpaper::Choice;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSScreen, NSWorkspace};
use objc2_foundation::{NSNumber, NSObjectProtocol, NSString};
use std::path::Path;

mod unused;
pub(crate) use unused::{Screens, unused_pictures};

/// Where Agent Screen keeps the picture the user chose for Agent Displays.
pub(super) fn support_folder() -> Option<std::path::PathBuf> {
    Some(dirs::data_dir()?.join("Agent Screen"))
}

/// The picture the user chose for Agent Displays, if any: a copy, so moving
/// or deleting the original changes nothing.
pub(crate) fn custom_wallpaper() -> Option<std::path::PathBuf> {
    kept_picture(&support_folder()?)
}

fn kept_picture(folder: &Path) -> Option<std::path::PathBuf> {
    fs_err::read_dir(folder)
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
pub(crate) fn set_custom_wallpaper(picture: &Path) -> Result<(), String> {
    keep_picture(&support_folder().ok_or("no home folder")?, picture)?;
    choose_wallpaper(Choice::Custom)
}

pub(super) fn keep_picture(folder: &Path, picture: &Path) -> Result<(), String> {
    fs_err::create_dir_all(folder).map_err(|e| e.to_string())?;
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
    let old = kept_picture(folder);
    fs_err::copy(picture, &copy)
        .map_err(|e| format!("{}: {e}", picture.display()))
        .and_then(|_| match &old {
            Some(old) => fs_err::remove_file(old).map_err(|e| format!("{}: {e}", old.display())),
            None => Ok(()),
        })
        .inspect_err(|_| {
            fs_err::remove_file(&copy).ok();
        })
}

/// The built-in pictures, `wallpaper::BUILT_IN`'s ids with each picture and
/// its Settings thumbnail. Inside the binary, so they work wherever the app
/// runs from, as `own_picture` does.
pub(crate) const BUILT_IN_PICTURES: [(&str, &[u8], &[u8]); 5] = [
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
pub(crate) fn wallpaper_choice() -> Choice {
    use agent_screen_store::records::DesktopPicture;
    let stored = crate::state::store().get::<DesktopPicture>().map(|p| p.0);
    Choice::load(stored.as_deref(), custom_wallpaper().is_some())
}

/// Keep `choice` for Agent Displays. Showing it is `label_display`'s job.
pub(crate) fn choose_wallpaper(choice: Choice) -> Result<(), String> {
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
    fs_err::create_dir_all(&folder).ok()?;
    for old in fs_err::read_dir(&folder).ok()?.flatten() {
        let stale = old
            .file_name()
            .to_str()
            .is_some_and(|n| wallpaper::is_copy_of(n, id));
        if stale && let Err(error) = fs_err::remove_file(old.path()) {
            tracing::warn!("wallpaper: removing {}: {error}", old.path().display());
        }
    }
    if let Err(error) = fs_err::write(&path, bytes) {
        tracing::warn!("wallpaper: {}: {error}", path.display());
        return None;
    }
    Some(path)
}

/// The file the chosen picture is in, for a screen. Agent Screen's own
/// when the choice's picture can't be had.
fn chosen_picture(screen: &NSScreen, display: DisplayId) -> Option<std::path::PathBuf> {
    match wallpaper_choice() {
        Choice::Default => None,
        Choice::BuiltIn(id) => built_in_picture(id),
        Choice::Custom => custom_wallpaper(),
    }
    .or_else(|| own_picture(screen, display))
}

/// Where every instance keeps the pictures it draws.
fn own_pictures() -> Option<std::path::PathBuf> {
    Some(support_folder()?.join("Display Pictures"))
}

/// Agent Screen's own picture for `screen`: drawn at the screen's size
/// with its name (`display_picture`), kept in the support folder, where it
/// stays put however the app was opened, from a disk image or a moved
/// bundle. Drawn once per name, size and language.
fn own_picture(screen: &NSScreen, display: DisplayId) -> Option<std::path::PathBuf> {
    use agent_screen_model::display_picture;
    // The name asks WindowServer each time; a display keeps its name.
    let name = PICTURE_NAMES.with(|names| {
        names
            .borrow_mut()
            .entry(display)
            .or_insert_with(|| {
                display_picture::label(&screen.localizedName().to_string()).to_owned()
            })
            .clone()
    });
    let (width, height) = pixels(screen);
    if width == 0 || height == 0 {
        return None;
    }
    let lang = match crate::i18n::lang() {
        crate::i18n::Lang::En => "en",
        crate::i18n::Lang::ZhHans => "zh",
    };
    let folder = own_pictures()?;
    let path = folder.join(display_picture::file_name(&name, width, height, lang));
    if path.exists() {
        return Some(path);
    }
    fs_err::create_dir_all(&folder).ok()?;
    let drawing = std::time::Instant::now();
    let drawn = draw_picture(&name, width, height, &path);
    tracing::info!(
        "drew the desktop picture for {name} at {width}x{height} in {} ms: {drawn}",
        drawing.elapsed().as_millis()
    );
    drawn.then_some(path)
}

/// How large a picture for `screen` is.
fn pixels(screen: &NSScreen) -> (u32, u32) {
    let frame = screen.frame();
    let scale = screen.backingScaleFactor().max(1.0);
    (
        crate::num::trunc_u32((frame.size.width * scale).round()),
        crate::num::trunc_u32((frame.size.height * scale).round()),
    )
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

    let (Ok(pixels_wide), Ok(pixels_high)) = (isize::try_from(width), isize::try_from(height))
    else {
        return false;
    };
    // SAFETY: `alloc()` gives a fresh object that `init` consumes. A null planes pointer makes the rep allocate its own
    // pixel buffer. 8 bits for each of 4 samples with alpha is a valid RGBA layout in the device RGB colour space, and
    // 0 for bytes-per-row and bits-per-pixel lets AppKit work them out.
    let Some(rep) = (unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            pixels_wide,
            pixels_high,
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
            // SAFETY: the two statics are AppKit's attribute-name constants, initialised when the framework loads and never mutated.
            let keys: [&NSAttributedStringKey; 2] =
                unsafe { [NSFontAttributeName, NSForegroundColorAttributeName] };
            NSDictionary::<NSAttributedStringKey, AnyObject>::from_slices(&keys, &[font, color])
        };
        // SAFETY: `text` is a valid NSString and the dictionary maps AppKit's font and colour attribute names to an
        // NSFont and an NSColor, as the call requires.
        let measured = unsafe { text.sizeWithAttributes(Some(&attributes(size))) };
        let size = display_picture::fit(size, measured.width, layout.max_width);
        let attributes = attributes(size);
        // SAFETY: as for `measured`: a valid NSString and font and colour attributes.
        let fitted = unsafe { text.sizeWithAttributes(Some(&attributes)) };
        // SAFETY: `context` was made current above and stays current until `restoreGraphicsState`, so there is a
        // context to draw into; the attributes are as for `measured`.
        unsafe {
            text.drawAtPoint_withAttributes(
                NSPoint::new(
                    ((w - fitted.width) / 2.0).round(),
                    (center - fitted.height / 2.0).round(),
                ),
                Some(&attributes),
            );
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
    // SAFETY: the empty properties dictionary is valid for PNG, and `rep` is a fully initialised bitmap representation.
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
pub(crate) fn label_display(display: DisplayId, mtm: MainThreadMarker) -> bool {
    label(display, mtm, |labels, picture| {
        !labels.wears(display, picture)
    })
}

/// `label_display` for a screen change: skips a display that wears its
/// picture or is new, as its own retries label it (`Labels::due`).
pub(crate) fn relabel_display(display: DisplayId, mtm: MainThreadMarker) -> bool {
    label(display, mtm, |labels, picture| labels.due(display, picture))
}

/// A new display's first labelling runs (`true`) or ended (`false`).
/// Main thread only.
pub(crate) fn set_new_display(display: DisplayId, new: bool) {
    LABELS.with(|l| l.borrow_mut().set_new(display, new));
}

/// Give `display` its picture when `due` says so; true when it wears it,
/// or was left alone. Asks macOS on this thread, if it must ask.
fn label(
    display: DisplayId,
    mtm: MainThreadMarker,
    due: impl Fn(&agent_screen_model::wallpaper::Labels, &str) -> bool,
) -> bool {
    match start(display, mtm, due) {
        Step::Done(labelled) => labelled,
        Step::Look(look) => {
            let wears = look.wears();
            finish(look, wears, mtm)
        }
    }
}

/// What labelling a display takes next (`start_label`).
pub(crate) enum Step {
    /// Labelled (`true`), left alone, or not possible yet (`false`).
    Done(bool),
    /// macOS must be asked which picture the screen shows: `Look::wears`,
    /// off the main thread, then `finish_label`.
    Look(Look),
}

/// A screen to ask macOS about, and the picture it should show.
pub(crate) struct Look {
    display: DisplayId,
    screen: AskedScreen,
    picture: String,
    /// `Labels::stamp` when the picture was chosen.
    stamp: u64,
}

/// A screen macOS is asked about off the main thread. Drop it on the main
/// thread.
struct AskedScreen(objc2::rc::Retained<NSScreen>);

// SAFETY: objc2 marks `NSScreen` MainThreadOnly, and this overrides it. It relies on AppKit behaviour Apple doesn't
// document: that `NSWorkspace.desktopImageURLForScreen:` is safe off the main thread, and that a screen which is only
// retained and read there (its display id) stays valid. `picture` does nothing else with it; `finish` and
// `watch_pictures` take the screen back to the main thread and drop it there.
unsafe impl Send for AskedScreen {}

impl AskedScreen {
    /// The picture the screen shows. Goes to the Dock, which takes up to a
    /// second while macOS rearranges ten displays: call it off the main
    /// thread.
    fn picture(&self) -> Option<objc2::rc::Retained<objc2_foundation::NSURL>> {
        NSWorkspace::sharedWorkspace().desktopImageURLForScreen(&self.0)
    }
}

impl Look {
    /// Keep the picture from `unused_pictures` for a while. Writes to the
    /// disk: call it off the main thread.
    pub(crate) fn mark_used(&self) {
        unused::mark_used(Path::new(&self.picture), std::time::SystemTime::now());
    }

    /// Whether the screen shows the picture already. As slow as
    /// `AskedScreen::picture`: call it off the main thread.
    pub(crate) fn wears(&self) -> bool {
        let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&self.picture));
        self.screen
            .picture()
            .is_some_and(|now| now.isEqual(Some(&url)))
    }
}

/// `label_display` in steps, for a new display: what `due` and the
/// labels decide, on the main thread, without asking macOS.
pub(crate) fn start_label(display: DisplayId, mtm: MainThreadMarker) -> Step {
    start(display, mtm, |labels, picture| {
        !labels.wears(display, picture)
    })
}

/// The end of `start_label`, on the main thread: `wears` is what
/// `Look::wears` found.
pub(crate) fn finish_label(look: Look, wears: bool, mtm: MainThreadMarker) -> bool {
    finish(look, wears, mtm)
}

fn screen_number(screen: &NSScreen) -> Option<u32> {
    let number = screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))?;
    Some(number.downcast::<NSNumber>().ok()?.unsignedIntValue())
}

fn start(
    display: DisplayId,
    mtm: MainThreadMarker,
    due: impl Fn(&agent_screen_model::wallpaper::Labels, &str) -> bool,
) -> Step {
    let Some(screen) = NSScreen::screens(mtm)
        .iter()
        .find(|screen| screen_number(screen) == Some(display))
    else {
        return Step::Done(false);
    };
    let Some(picture) = chosen_picture(&screen, display) else {
        return Step::Done(false);
    };
    let picture = picture.to_string_lossy().into_owned();
    // Asking macOS goes to the Dock and blocks for up to a second with ten
    // displays: a display labelled with this picture already is left alone,
    // and one that wears another picture Agent Screen gave it is not asked.
    let (due, look_first, stamp) = LABELS.with(|l| {
        let labels = l.borrow();
        (
            due(&labels, &picture),
            labels.look_first(display),
            labels.stamp(display),
        )
    });
    if !due {
        return Step::Done(true);
    }
    let look = Look {
        display,
        screen: AskedScreen(screen),
        picture,
        stamp,
    };
    if look_first {
        Step::Look(look)
    } else {
        Step::Done(finish(look, false, mtm))
    }
}

/// Note that the screen wears its picture, or set it, as `wears` says.
/// False, to start over, when the display got another picture since
/// `start` or the choice changed: the user picked one in Settings while
/// macOS was asked. `setDesktopImageURL` requires the main thread.
fn finish(look: Look, wears: bool, _mtm: MainThreadMarker) -> bool {
    let Look {
        display,
        screen: AskedScreen(screen),
        picture,
        stamp,
    } = look;
    let stale = LABELS.with(|l| l.borrow().stamp(display)) != stamp
        || chosen_picture(&screen, display)
            .is_none_or(|chosen| chosen.to_string_lossy() != picture);
    let display_id = display;
    if stale {
        tracing::debug!(
            "display {display_id}: picture changed while macOS was asked; starting over"
        );
        return false;
    }
    if wears {
        tracing::debug!("display {display_id}: desktop picture already set");
        LABELS.with(|l| l.borrow_mut().note(display, &picture));
        return true;
    }
    // macOS keeps a picture set while no display of the user's is online as
    // its default: their desktop shows it too once the lid opens.
    if crate::mac::display::users_online() != Some(true) {
        return false;
    }
    // macOS remembers a display's picture by its serial, and serials come
    // back: `Look::wears` saves setting it again, which costs up to seconds.
    let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&picture));
    let options = objc2_foundation::NSDictionary::new();
    let workspace = NSWorkspace::sharedWorkspace();
    // SAFETY: `url` is a file URL, `screen` a live NSScreen and `options` an empty dictionary, as the call takes. It
    // must run on the main thread, where `finish` is run (`NSWorkspace.setDesktopImageURL` requires it).
    match unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) } {
        Ok(()) => {
            LABELS.with(|l| l.borrow_mut().note(display, &picture));
            true
        }
        Err(error) => {
            tracing::warn!(
                "display {display_id}: macOS refused the desktop picture {picture}: {}",
                error.localizedDescription()
            );
            false
        }
    }
}

/// Forget the pictures of displays not in `live` (`Labels::keep_only`).
/// Main thread only, as `label_display`.
pub(crate) fn forget_labels(live: &[DisplayId]) {
    LABELS.with(|l| l.borrow_mut().keep_only(live));
    PICTURE_NAMES.with(|n| n.borrow_mut().retain(|id, _| live.contains(id)));
}

thread_local! {
    /// What `label_display` set or found, per display. Main thread only.
    static LABELS: std::cell::RefCell<agent_screen_model::wallpaper::Labels> =
        std::cell::RefCell::default();
    /// Each display's name for its own picture (`own_picture`).
    static PICTURE_NAMES: std::cell::RefCell<std::collections::HashMap<DisplayId, String>> =
        std::cell::RefCell::default();
    static SCREEN_NAMES: std::cell::RefCell<(u64, std::collections::HashMap<DisplayId, String>)> =
        std::cell::RefCell::new((0, std::collections::HashMap::new()));
}

pub(crate) fn forget_screen_names() {
    SCREEN_NAMES.with(|c| c.borrow_mut().1.clear());
}

/// The names of this app's virtual displays, each fixed by `setName` when
/// the display was made (`wallpaper::MadeNames`). Kept across display
/// changes, which clear `SCREEN_NAMES`: every new display is one, and the
/// next agent request asked `NSScreen` again on the main thread, 160 ms in
/// a 10-agent run (#478).
static MADE_NAMES: std::sync::LazyLock<
    parking_lot::Mutex<agent_screen_model::wallpaper::MadeNames>,
> = std::sync::LazyLock::new(Default::default);

fn made_names() -> parking_lot::MutexGuard<'static, agent_screen_model::wallpaper::MadeNames> {
    MADE_NAMES.lock()
}

/// `display` was made with `name`, the name macOS shows for its screen
/// unless another display has it too. Any thread.
pub(crate) fn remember_screen_name(display: DisplayId, name: &str) {
    made_names().remember(display, name);
}

/// The name of the screen showing `display`, if this app made it and no
/// live twin shares the name. Any thread.
pub(crate) fn made_name(display: DisplayId) -> Option<String> {
    made_names().name(display).map(str::to_owned)
}

/// `display` is gone. Any thread.
pub(crate) fn forget_screen_name(display: DisplayId) {
    made_names().forget(display);
}

/// The localized name of the screen showing `display`. Main thread only.
/// A display this app made answers from the name it was made with, unless
/// a live twin shares it (`MadeNames::name`). Others
/// are cached per `cg::display_change_stamp()` and cleared on screen
/// parameter changes to avoid repeated `SLSCopyDisplayInfoDictionary` IPCs.
pub(crate) fn screen_name(display: DisplayId, mtm: MainThreadMarker) -> Option<String> {
    if let Some(name) = made_name(display) {
        return Some(name);
    }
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
        (screen_number(&screen) == Some(display)).then(|| screen.localizedName().to_string())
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
