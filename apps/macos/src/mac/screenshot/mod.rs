//! Still images for agents: a whole display or one window, at one pixel per
//! point so screenshot pixels and input coordinates are the same numbers.

use crate::model::{DisplayId, Rect, WindowTarget};
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use screencapturekit::screenshot_manager::{CGImage, SCScreenshotManager};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
mod content_cache_tests;
mod encode;

use crate::num::{buffer_len_u32 as px, trunc_u32 as whole};
use encode::{
    CFRelease, CGContextDrawImage, CGImageCreateWithImageInRect, coordinate, draw_and_encode,
    plain, rgb_bitmap_context,
};
pub(crate) use encode::{encode, encode_cg_image, encode_pixel_buffer};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Png,
    Jpeg,
}

pub(crate) struct Shot {
    pub data: Vec<u8>,
    pub mime_type: &'static str,
    pub width: usize,
    pub height: usize,
}

/// Shareable content listed before, and when. Listing costs tens of
/// milliseconds, more than a capture; status items come and go rarely.
/// The last listing, when it was made, the ids of the windows on screen
/// then, and the display change stamp then.
struct Listing<T> {
    content: Arc<T>,
    at: Instant,
    ids: HashSet<u32>,
    stamp: u64,
}

struct CacheState<T> {
    listing: Option<Listing<T>>,
    generation: u64,
}

impl<T> CacheState<T> {
    const fn new() -> Self {
        Self {
            listing: None,
            generation: 0,
        }
    }
}

/// Cache for `SCShareableContent` that never holds its lock across the
/// blocking `fetch` IPC. `forget()` bumps `generation` so an in-flight fetch
/// started before invalidation cannot store a stale listing back into the cache.
struct ContentCache<T> {
    state: Mutex<CacheState<T>>,
}

impl<T> ContentCache<T> {
    const fn new() -> Self {
        Self {
            state: Mutex::new(CacheState::new()),
        }
    }

    fn get_or_fetch<E>(
        &self,
        ids: Option<HashSet<u32>>,
        stamp: u64,
        load_ids: impl FnOnce() -> HashSet<u32>,
        fetch: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, E> {
        let generation = {
            let cache = self.state.lock();
            if let Some(entry) = &cache.listing {
                let current = entry.stamp == stamp
                    && match &ids {
                        Some(now) => now == &entry.ids,
                        None => entry.at.elapsed() < CONTENT_AGE,
                    };
                if current {
                    return Ok(entry.content.clone());
                }
            }
            cache.generation
        };
        let ids = ids.unwrap_or_else(load_ids);
        let content = Arc::new(fetch()?);
        let mut cache = self.state.lock();
        if cache.generation == generation {
            cache.listing = Some(Listing {
                content: content.clone(),
                at: Instant::now(),
                ids,
                stamp,
            });
        }
        Ok(content)
    }

    fn forget(&self) {
        let mut cache = self.state.lock();
        cache.listing = None;
        cache.generation = cache.generation.wrapping_add(1);
    }
}

static CONTENT: ContentCache<SCShareableContent> = ContentCache::new();
const CONTENT_AGE: Duration = Duration::from_secs(2);

/// What ScreenCaptureKit can capture. A listing takes ScreenCaptureKit about
/// 20 ms; a fresh one is only needed once a window has come or gone, which
/// the window server's list of ids, at well under a millisecond, tells.
fn content(fresh: bool) -> Result<Arc<SCShareableContent>, String> {
    let ids = fresh.then(super::cg::on_screen_ids);
    content_with_ids(ids)
}

fn content_with_ids(ids: Option<HashSet<u32>>) -> Result<Arc<SCShareableContent>, String> {
    // A listing from before a display change describes displays as they
    // were: a stream built from it after an unlock can show another
    // display (FB17797423).
    let stamp = super::cg::display_change_stamp();
    CONTENT.get_or_fetch(ids, stamp, super::cg::on_screen_ids, || {
        SCShareableContent::create()
            .with_on_screen_windows_only(true)
            .get()
            .map_err(|e| format!("could not list displays: {e}"))
    })
}

/// Whether ScreenCaptureKit lets this process list the screen. Blocking.
pub(crate) fn can_capture() -> bool {
    forget();
    content(true).is_ok()
}

/// Drop the kept listing: the next one is made anew. A window that moved
/// keeps its id, so a capture that failed may have used its old place.
fn forget() {
    CONTENT.forget();
}

type WindowFrame = (u32, i64, Rect, i32);

#[derive(PartialEq)]
pub(super) struct FilterPlan {
    id: DisplayId,
    stamp: u64,
    area: Rect,
    agent: bool,
    left_out: HashSet<u32>,
    /// The Red Glow's windows among `left_out`.
    glow: HashSet<u32>,
}

impl FilterPlan {
    pub(super) fn read(id: DisplayId, frames: &[WindowFrame]) -> Self {
        let area = super::cg::display_bounds(id);
        let agent = super::cg::is_agent_screen(id);
        let (mut left_out, mut glow) = (HashSet::new(), HashSet::new());
        if agent {
            glow = glow_on(area, frames, is_agent_screen_app);
            left_out = bar_on(area, frames).chain(glow.iter().copied()).collect();
        }
        Self {
            id,
            stamp: super::cg::display_change_stamp(),
            area,
            agent,
            left_out,
            glow,
        }
    }

    /// Only a complete filter can suppress the next refresh. ScreenCaptureKit
    /// can lag behind WindowServer when a status item first appears. A picture
    /// for the agent (`plain`) isn't taken without the glow's windows left
    /// out; one that closed meanwhile can't be in it.
    pub(super) fn build(
        self,
        frames: &[WindowFrame],
        plain: bool,
    ) -> Result<(SCContentFilter, Option<Self>), String> {
        let id = self.id;
        if let Some(twin) = super::cg::unit_twin(id) {
            tracing::debug!(
                "display {id} shares its unit number with display {twin}; not capturing it"
            );
            return Err("macOS mixes this display up with another one right now, so Agent Screen won't capture it".into());
        }
        let list = || content_with_ids(Some(frames.iter().map(|f| f.0).collect()));
        let mut content = list()?;
        let mut windows = content.windows();
        let left_out = |w: &&SCWindow| self.left_out.contains(&w.window_id());
        let mut excluded: Vec<_> = windows.iter().filter(left_out).collect();
        if excluded.len() != self.left_out.len() {
            forget();
            content = list()?;
            windows = content.windows();
            excluded = windows.iter().filter(left_out).collect();
        }
        let complete = excluded.len() == self.left_out.len();
        if plain && !complete {
            let listed = excluded.iter().map(|w| w.window_id()).collect();
            let missing: HashSet<u32> = self.glow.difference(&listed).copied().collect();
            if !missing.is_disjoint(&super::cg::on_screen_ids()) {
                return Err(GLOW_IN_PICTURE.into());
            }
        }
        let display = content
            .displays()
            .into_iter()
            .find(|d| d.display_id() == id)
            .ok_or("display is not capturable yet; retry in a moment")?;
        if plain && self.agent {
            excluded.extend(windows.iter().filter(|w| w.window_layer() < 0).filter(|w| {
                let f = w.frame();
                self.area.intersects(&Rect::new(
                    f.origin.x,
                    f.origin.y,
                    f.size.width,
                    f.size.height,
                ))
            }));
        }
        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&excluded)
            .build()
            .map_err(|e| e.to_string())?;
        Ok((filter, complete.then_some(self)))
    }
}

const GLOW_IN_PICTURE: &str =
    "the Red Glow can't be left out of the picture yet; retry in a moment";

// The system bar, its status items and the recording dot occupy the top
// 40 pt. Full-screen overlays and the user's own displays keep their bars.
fn bar_on(area: Rect, frames: &[WindowFrame]) -> impl Iterator<Item = u32> {
    frames
        .iter()
        .filter(move |(_, layer, f, _)| {
            let in_bar =
                *layer >= 24 && f.height <= 40. && f.y >= area.y - 1. && f.y < area.y + 40.;
            in_bar && area.intersects(f)
        })
        .map(|f| f.0)
}

/// The Red Glow's windows on `area`, from every instance: only the glow
/// sits at its level among the windows of an Agent Screen app (`ours`). It is
/// for whoever watches the display, not part of what the agent looks at.
fn glow_on(area: Rect, frames: &[WindowFrame], ours: impl Fn(i32) -> bool) -> HashSet<u32> {
    let level = super::native::BORDER_LEVEL as i64;
    frames
        .iter()
        .filter(|(_, layer, f, pid)| *layer == level && area.intersects(f) && ours(*pid))
        .map(|f| f.0)
        .collect()
}

fn is_agent_screen_app(pid: i32) -> bool {
    use agent_screen_model::tcc_reset::{OUR_IDS, TEST_PREFIX};
    pid == crate::num::own_pid()
        || super::app::bundle_id(pid)
            .is_some_and(|id| OUR_IDS.contains(&id.as_str()) || id.starts_with(TEST_PREFIX))
}

/// Capture a picture for the agent through `plan`'s filter, again an error
/// when the glow came on since the filter was made and may be in it.
fn capture_plain(plan: &PlainPlan, config: &SCStreamConfiguration) -> Result<CGImage, String> {
    let image =
        SCScreenshotManager::capture_image(&plan.filter, config).map_err(|e| e.to_string())?;
    if plan.agent {
        let frames = super::cg::on_screen_frames_with_desktop();
        if !glow_on(plan.area, &frames, is_agent_screen_app).is_subset(&plan.glow) {
            return Err(GLOW_IN_PICTURE.into());
        }
    }
    Ok(image)
}

pub(super) fn filter(id: DisplayId) -> Result<(SCContentFilter, Option<FilterPlan>), String> {
    let frames = super::cg::on_screen_frames_with_desktop();
    FilterPlan::read(id, &frames).build(&frames, false)
}

/// In-memory desktop thumbnails captured at one display-change stamp.
pub(crate) struct DesktopPreviews {
    pub(crate) change: super::cg::DisplayChangeState,
    pub(crate) pictures: Vec<(DisplayId, Vec<u8>)>,
}

/// One local thumbnail per active user screen for the Displays window.
/// Excluding this app keeps the arrangement editor out of its own picture.
pub(crate) fn desktop_previews(
    inventory: &agent_screen_model::inventory::Inventory,
) -> DesktopPreviews {
    use super::cg;
    let state = cg::display_change_state();
    let empty = DesktopPreviews {
        change: state,
        pictures: Vec::new(),
    };
    if state.reconfiguring || cg::screen_locked() || !super::permissions::screen_recording() {
        return empty;
    }
    let Ok(content) = content(true) else {
        return empty;
    };
    let apps = content.applications();
    let excluded: Vec<_> = apps
        .iter()
        .filter(|a| a.process_id() == crate::num::own_pid())
        .collect();
    let displays = content.displays();
    let physical = cg::physical_displays();
    let mut pictures = Vec::new();
    for tile in inventory.ui_tiles() {
        let id = tile.display.id();
        if !tile.active || !physical.contains(&id) || cg::unit_twin(id).is_some() {
            continue;
        }
        let Some(display) = displays.iter().find(|d| d.display_id() == id) else {
            continue;
        };
        let frame = display.frame();
        let bounds = tile.bounds;
        if Rect::new(
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
        ) != bounds
            || cg::display_change_state() != state
        {
            continue;
        }
        let Ok(filter) = SCContentFilter::create()
            .with_display(display)
            .with_excluding_applications(&excluded, &[])
            .build()
        else {
            continue;
        };
        let scale = (800. / bounds.width).min(480. / bounds.height).min(1.);
        let config = SCStreamConfiguration::new()
            .with_width(whole((bounds.width * scale).round().max(1.)))
            .with_height(whole((bounds.height * scale).round().max(1.)))
            .with_shows_cursor(false);
        if let Ok(image) = SCScreenshotManager::capture_image(&filter, &config)
            && let Ok(shot) = encode(&image, Format::Jpeg)
        {
            pictures.push((id, shot.data));
        }
    }
    if cg::display_change_state() != state || cg::screen_locked() {
        pictures.clear();
    }
    DesktopPreviews {
        change: state,
        pictures,
    }
}

/// A filter for one picture, and the glow's windows it leaves out.
struct PlainPlan {
    filter: SCContentFilter,
    area: Rect,
    agent: bool,
    glow: HashSet<u32>,
}

/// Agent screenshots leave out wallpaper and desktop icons. ScreenCaptureKit
/// refuses to capture an empty picture.
fn plain_filter(id: DisplayId) -> Result<Option<PlainPlan>, String> {
    let frames = super::cg::on_screen_frames_with_desktop();
    let plan = FilterPlan::read(id, &frames);
    let empty = plan.agent
        && !frames.iter().any(|(window, layer, f, _)| {
            (0..1000).contains(layer)
                && f.width > 1.
                && f.height > 1.
                && plan.area.intersects(f)
                && !plan.left_out.contains(window)
        });
    let (area, agent, glow) = (plan.area, plan.agent, plan.glow.clone());
    let (filter, _) = plan.build(&frames, true)?;
    Ok((!empty).then_some(PlainPlan {
        filter,
        area,
        agent,
        glow,
    }))
}

/// Blocking: call off the main thread. `source` limits the capture to a
/// display-local rect in points, for a zoomed view.
pub(crate) fn display(
    id: DisplayId,
    size: (f64, f64),
    format: Format,
    source: Option<Rect>,
) -> Result<Shot, String> {
    // Pixels `size` of `source`, in the display's points (the whole display
    // when none). None: nothing but the desktop.
    let capture = |size: (f64, f64), source: Option<Rect>| -> Result<Option<CGImage>, String> {
        // A fresh listing every time: a cached one misses the wallpaper and
        // menu bar windows a new display gets, so they'd show, and names
        // windows that closed since, which fails the capture.
        let Some(plan) = plain_filter(id)? else {
            return Ok(None);
        };
        let mut config = SCStreamConfiguration::new()
            .with_width(whole(size.0))
            .with_height(whole(size.1))
            .with_shows_cursor(false);
        // Where the wallpaper was: the dark gray of a window background.
        config.set_background_color(0.13, 0.13, 0.14);
        // Without the wallpaper, the content would shrink to the windows'
        // bounds; pin it to the whole display. The source is in the
        // display's points, `size` in the image's pixels.
        let r = source.unwrap_or_else(|| {
            let bounds = super::cg::display_bounds(id);
            Rect::new(0.0, 0.0, bounds.width, bounds.height)
        });
        config.set_source_rect(CGRect::new(r.x, r.y, r.width, r.height));
        capture_plain(&plan, &config).map(Some)
    };
    // ScreenCaptureKit refuses a region with nothing in it, however often it
    // is asked. Cut that from a whole capture.
    let cut = |region: Rect| -> Result<Shot, String> {
        let bounds = super::cg::display_bounds(id);
        let scale = (size.0 / region.width)
            .max(size.1 / region.height)
            .clamp(0.5, 2.0);
        let whole = (
            (bounds.width * scale).round(),
            (bounds.height * scale).round(),
        );
        let Some(image) = capture(whole, None)? else {
            return plain(size, format);
        };
        let pixels = Rect::new(
            region.x * scale,
            region.y * scale,
            region.width * scale,
            region.height * scale,
        );
        crop(&image, pixels, size, format)
    };
    let shoot = || match (capture(size, source), source) {
        (Ok(Some(image)), _) => encode(&image, format),
        (Ok(None), _) => plain(size, format),
        (Err(error), Some(region)) => {
            tracing::debug!("zoom of display {id} failed ({error}); cropping a whole capture");
            cut(region)
        }
        (Err(error), None) => Err(error),
    };
    let mut result = shoot();
    // ScreenCaptureKit sometimes fails to start the capture for a moment,
    // after a window on the display was resized: try again a few times.
    for wait in [100, 300, 700] {
        if result.is_ok() {
            break;
        }
        forget();
        std::thread::sleep(Duration::from_millis(wait));
        result = shoot();
    }
    result
}

#[cfg(debug_assertions)]
/// `region` of display `id`, in its points, at `scale` pixels per point,
/// as PNG: the wallpaper and the windows over it as they show, without
/// the menu bar macOS draws on an Agent Display or the cursor. For
/// `debugSnapshot`, which compares two in a row byte for byte. Blocking.
pub(crate) fn region_as_shown(id: DisplayId, region: Rect, scale: f64) -> Result<Shot, String> {
    let capture = || -> Result<CGImage, String> {
        let (filter, _) = filter(id)?;
        let mut config = SCStreamConfiguration::new()
            .with_width(whole((region.width * scale).round()))
            .with_height(whole((region.height * scale).round()))
            .with_shows_cursor(false);
        config.set_source_rect(CGRect::new(region.x, region.y, region.width, region.height));
        SCScreenshotManager::capture_image(&filter, &config).map_err(|e| e.to_string())
    };
    let mut result = capture();
    for wait in [100, 300] {
        if result.is_ok() {
            break;
        }
        forget();
        std::thread::sleep(Duration::from_millis(wait));
        result = capture();
    }
    encode(&result?, Format::Png)
}

/// Red, green and blue of `source`, a display-local rect in points, one
/// three-byte sample per point, rows top to bottom. What lies there, as an
/// agent's screenshot shows it:
/// a real click compares it before and after the user's answer (ADR 0013,
/// "Clicks"). Blocking: call off the main thread.
pub(crate) fn samples(id: DisplayId, source: Rect) -> Result<Vec<u8>, String> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{CGBitmapContextGetData, CGContext};
    let (width, height) = (whole(source.width) as usize, whole(source.height) as usize);
    if width == 0 || height == 0 {
        return Err("nothing to capture".into());
    }
    let capture = || -> Result<Option<CGImage>, String> {
        let Some(plan) = plain_filter(id)? else {
            return Ok(None);
        };
        let mut config = SCStreamConfiguration::new()
            .with_width(px(width))
            .with_height(px(height))
            .with_shows_cursor(false);
        config.set_background_color(0.13, 0.13, 0.14);
        config.set_source_rect(screencapturekit::cg::CGRect::new(
            source.x,
            source.y,
            source.width,
            source.height,
        ));
        capture_plain(&plan, &config).map(Some)
    };
    let mut result = capture();
    for wait in [100, 300] {
        if result.is_ok() {
            break;
        }
        forget();
        std::thread::sleep(Duration::from_millis(wait));
        result = capture();
    }
    let image = result?;
    let context = rgb_bitmap_context(width, height, width * 4, "could not draw the region")?;
    // SAFETY: `context` is a live RGB bitmap context of `width` x `height` pixels that owns its pixel storage; `image`
    // is a live CGImage; `data` is checked non-null, and `width * height * 4` bytes is exactly the storage of that
    // context (4 bytes a pixel, no row padding), which stays valid while `context` lives.
    unsafe {
        let all = CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(coordinate(width), coordinate(height)),
        );
        if let Some(image) = &image {
            CGContextDrawImage(
                objc2_core_foundation::CFRetained::as_ptr(&context)
                    .as_ptr()
                    .cast(),
                all,
                image.as_ptr().cast(),
            );
        } else {
            // Nothing but the desktop: the plain background.
            CGContext::set_rgb_fill_color(Some(&context), 0.13, 0.13, 0.14, 1.0);
            CGContext::fill_rect(Some(&context), all);
        }
        let data = CGBitmapContextGetData(Some(&context)) as *const u8;
        if data.is_null() {
            return Err("could not read the region".into());
        }
        let (pixels, _) = std::slice::from_raw_parts(data, width * height * 4).as_chunks::<4>();
        Ok(pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect())
    }
}

/// `rect` of an image, in its pixels, drawn at `size` and encoded.
fn crop(image: &CGImage, rect: Rect, size: (f64, f64), format: Format) -> Result<Shot, String> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    let (width, height) = (whole(size.0) as usize, whole(size.1) as usize);
    // SAFETY: `image` is a live CGImage; `cut` is checked non-null, is a +1 CGImage that `draw_and_encode` only reads, and is released exactly once after it.
    unsafe {
        let cut = CGImageCreateWithImageInRect(
            image.as_ptr().cast(),
            CGRect::new(
                CGPoint::new(rect.x, rect.y),
                CGSize::new(rect.width, rect.height),
            ),
        );
        if cut.is_null() {
            return Err("could not crop the screenshot".into());
        }
        let shot = draw_and_encode(cut, width, height, format, "could not draw the screenshot");
        CFRelease(cut);
        shot
    }
}

/// One window without what lies above or below it. Blocking.
pub(crate) fn window(target: WindowTarget, size: (f64, f64)) -> Result<Shot, String> {
    window_impl(target, None, size)
}

/// A cropped region of one window (in window-local points) without what lies
/// above or below it. Blocking.
pub(crate) fn window_region_png(
    target: WindowTarget,
    source: Rect,
    size: (f64, f64),
) -> Result<Shot, String> {
    window_impl(target, Some(source), size)
}

fn scaled_capture_dimensions(size: (f64, f64), scale: f64) -> (u32, u32) {
    let scale = if scale.is_finite() {
        scale.clamp(1., 4.)
    } else {
        1.
    };
    (
        crate::num::round_u32(size.0.max(1.) * scale),
        crate::num::round_u32(size.1.max(1.) * scale),
    )
}

fn window_impl(
    target: WindowTarget,
    source: Option<Rect>,
    size: (f64, f64),
) -> Result<Shot, String> {
    let started = Instant::now();
    // The list shared with display screenshots: while displays record,
    // each listing waits seconds on ScreenCaptureKit.
    let find = |content: &SCShareableContent| {
        content
            .windows()
            .into_iter()
            .find(|w| w.window_id() == target.window_id)
    };
    let window = match find(&*content(false)?) {
        Some(window) => window,
        None => find(&*content(true)?)
            .ok_or("the window is not capturable; is Screen Recording granted?")?,
    };
    let listed = started.elapsed();
    let filter = SCContentFilter::create()
        .with_window(&window)
        .build()
        .map_err(|e| e.to_string())?;
    let (format, scale) = match source {
        Some(_) => (Format::Png, f64::from(filter.point_pixel_scale())),
        None => (Format::Jpeg, 1.),
    };
    let (width, height) = scaled_capture_dimensions(size, scale);
    let mut config = SCStreamConfiguration::new()
        .with_width(width)
        .with_height(height)
        .with_shows_cursor(false);
    ignore_shadows(&mut config);
    if let Some(r) = source {
        config.set_background_color(0.0, 0.0, 0.0);
        config.set_source_rect(CGRect::new(r.x, r.y, r.width, r.height));
    }
    let image = SCScreenshotManager::capture_image(&filter, &config).map_err(|e| e.to_string())?;
    tracing::debug!(
        "window picture {}: listed in {} ms, captured by {} ms",
        target.window_id,
        listed.as_millis(),
        started.elapsed().as_millis()
    );
    encode(&image, format)
}

fn ignore_shadows(config: &mut SCStreamConfiguration) {
    if let Err(error) = config.set_ignores_shadows_single_window(true) {
        tracing::debug!("screenshot: shadow setting refused: {error:?}");
    }
}

/// The alpha of window `window_id` alone, `size` pixels, one byte a pixel,
/// rows top to bottom: what it adds over whatever lies below. For
/// `debugGlow`, which reads Agent Screen's own Red Glow. Blocking.
pub(crate) fn window_alpha(window_id: u32, size: (usize, usize)) -> Result<Vec<u8>, String> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    let (width, height) = size;
    let content = SCShareableContent::create()
        .with_on_screen_windows_only(true)
        .get()
        .map_err(|e| format!("could not list windows: {e}"))?;
    let window = content
        .windows()
        .into_iter()
        .find(|w| w.window_id() == window_id)
        .ok_or("the window is not capturable")?;
    let filter = SCContentFilter::create()
        .with_window(&window)
        .build()
        .map_err(|e| e.to_string())?;
    let mut config = SCStreamConfiguration::new()
        .with_width(px(width))
        .with_height(px(height))
        .with_shows_cursor(false);
    ignore_shadows(&mut config);
    if let Err(error) = config.set_should_be_opaque(false) {
        tracing::debug!("screenshot: opaque setting refused: {error:?}");
    }
    config.set_background_color_rgba(0.0, 0.0, 0.0, 0.0);
    let image = SCScreenshotManager::capture_image(&filter, &config).map_err(|e| e.to_string())?;
    let space = objc2_core_graphics::CGColorSpace::new_device_rgb().ok_or("no color space")?;
    // SAFETY: a null data pointer asks CoreGraphics to allocate the bitmap itself, and `space` is a live color space for the call; the context retains it.
    let context = unsafe {
        objc2_core_graphics::CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            width * 4,
            Some(&space),
            objc2_core_graphics::CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or("could not draw the window")?;
    // SAFETY: `context` is a live RGBA bitmap context of `width` x `height` pixels that owns its storage; `image` is a
    // live CGImage; `data` is checked non-null, and `width * height * 4` bytes is exactly that storage, which stays
    // valid while `context` lives.
    unsafe {
        CGContextDrawImage(
            objc2_core_foundation::CFRetained::as_ptr(&context)
                .as_ptr()
                .cast(),
            CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(coordinate(width), coordinate(height)),
            ),
            image.as_ptr().cast(),
        );
        let data = objc2_core_graphics::CGBitmapContextGetData(Some(&context)) as *const u8;
        if data.is_null() {
            return Err("could not read the window".into());
        }
        let (pixels, _) = std::slice::from_raw_parts(data, width * height * 4).as_chunks::<4>();
        Ok(pixels.iter().map(|p| p[3]).collect())
    }
}
