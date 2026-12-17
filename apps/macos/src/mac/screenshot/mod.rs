//! Still images for agents: a whole display or one window, at one pixel per
//! point so screenshot pixels and input coordinates are the same numbers.

use crate::model::{DisplayId, WindowTarget};
use parking_lot::Mutex;
use screencapturekit::prelude::*;
use screencapturekit::screenshot_manager::{CGImage, SCScreenshotManager};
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
    ids: std::collections::HashSet<u32>,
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
        ids: Option<std::collections::HashSet<u32>>,
        stamp: u64,
        load_ids: impl FnOnce() -> std::collections::HashSet<u32>,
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

fn content_with_ids(
    ids: Option<std::collections::HashSet<u32>>,
) -> Result<Arc<SCShareableContent>, String> {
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

/// What a display shows, without the menu bar macOS draws on it: that bar,
/// its clock and status items belong to the user's front app, not to the
/// agent. Its strip shows the wallpaper instead. `plain` also leaves out the
/// wallpaper and desktop icons, for agents: a photo makes up most of a
/// screenshot's bytes and tells them nothing. Blocking.
pub(crate) fn filter(id: DisplayId, fresh: bool, plain: bool) -> Result<SCContentFilter, String> {
    filter_counting(id, fresh, plain).map(|(filter, _)| filter)
}

/// The filter, and how many windows on the display it leaves in.
fn filter_counting(
    id: DisplayId,
    fresh: bool,
    plain: bool,
) -> Result<(SCContentFilter, usize), String> {
    // ScreenCaptureKit would capture either display, maybe the other one.
    if let Some(twin) = super::cg::unit_twin(id) {
        tracing::debug!(
            "display {id} shares its unit number with display {twin}; not capturing it"
        );
        return Err("macOS mixes this display up with another one right now, so Agent Screen won't capture it".into());
    }
    let area = super::cg::display_bounds(id);
    // Where windows are now, from the window server. Include desktop elements
    // so the same single WindowServer call supplies both frames and the exact
    // on-screen id set `content_with_ids` compares against (wallpaper windows
    // sit below layer 0 and are excluded by the `layer >= 24` and `0..1000`
    // filters below).
    let frames = super::cg::on_screen_frames_with_desktop();
    let across = |f: crate::model::Rect| {
        f.x < area.max_x() && f.max_x() > area.x && f.y < area.max_y() && f.max_y() > area.y
    };
    let is_agent = super::cg::is_agent_screen(id);
    // The bar is one Window Server window at level 24, the status items
    // level-25 windows and the recording indicator a dot far above, all
    // within the top 40 pt. Full-screen windows at those levels, such as
    // the screenshot tool's, stay. Physical User Displays keep the menu bar
    // and desktop so agents can see status items, dialogs and the Dock.
    let in_bar: std::collections::HashSet<u32> = if is_agent {
        frames
            .iter()
            .filter(|&&(_, layer, f)| {
                across(f)
                    && layer >= 24
                    && f.height <= 40.0
                    && f.y >= area.y - 1.0
                    && f.y < area.y + 40.0
            })
            .map(|&(window_id, _, _)| window_id)
            .collect()
    } else {
        std::collections::HashSet::new()
    };
    let screen_ids: Option<std::collections::HashSet<u32>> =
        fresh.then(|| frames.iter().map(|&(window_id, _, _)| window_id).collect());
    let mut content = content_with_ids(screen_ids.clone())?;
    let mut windows = content.windows();
    // A bar window the listing doesn't have yet can't be left out: list anew.
    let all_listed = |windows: &[SCWindow]| {
        if in_bar.is_empty() {
            return true;
        }
        let ids: std::collections::HashSet<u32> = windows.iter().map(SCWindow::window_id).collect();
        in_bar.iter().all(|w| ids.contains(w))
    };
    if !all_listed(&windows) {
        forget();
        let retry_ids = screen_ids
            .unwrap_or_else(|| frames.iter().map(|&(window_id, _, _)| window_id).collect());
        content = content_with_ids(Some(retry_ids))?;
        windows = content.windows();
        if !all_listed(&windows) {
            tracing::debug!("display {id}: a menu bar window is not in the listing yet");
        }
    }
    let display = content
        .displays()
        .into_iter()
        .find(|d| d.display_id() == id)
        .ok_or("display is not capturable yet; retry in a moment")?;
    let bar: Vec<SCWindow> = if is_agent {
        windows
            .into_iter()
            .filter(|w| {
                // The wallpaper and desktop icons sit below every normal level,
                // and stay where they are.
                let f = w.frame();
                let desktop = plain
                    && w.window_layer() < 0
                    && across(crate::model::Rect::new(
                        f.origin.x,
                        f.origin.y,
                        f.size.width,
                        f.size.height,
                    ));
                in_bar.contains(&w.window_id()) || desktop
            })
            .collect()
    } else {
        Vec::new()
    };
    // What an agent could see: app windows, panels and menus. The cursor,
    // the recording indicator and other overlays from layer 1000 up, and
    // 1-point status windows, don't make a picture. A physical User Display
    // always captures its live desktop, menu bar and Dock.
    let left = if is_agent {
        frames
            .into_iter()
            .filter(|&(window_id, layer, f)| {
                (0..1000).contains(&layer)
                    && f.width > 1.0
                    && f.height > 1.0
                    && across(f)
                    && !in_bar.contains(&window_id)
            })
            .count()
    } else {
        1
    };
    let refs: Vec<&SCWindow> = bar.iter().collect();
    let filter = SCContentFilter::create()
        .with_display(&display)
        .with_excluding_windows(&refs)
        .build()
        .map_err(|e| e.to_string())?;
    Ok((filter, left))
}

/// Blocking: call off the main thread. `source` limits the capture to a
/// display-local rect in points, for a zoomed view.
pub(crate) fn display(
    id: DisplayId,
    size: (f64, f64),
    format: Format,
    source: Option<crate::model::Rect>,
) -> Result<Shot, String> {
    // Pixels `size` of `source`, in the display's points (the whole display
    // when none). None: nothing but the desktop.
    let capture =
        |size: (f64, f64), source: Option<crate::model::Rect>| -> Result<Option<CGImage>, String> {
            // A fresh listing every time: a cached one misses the wallpaper and
            // menu bar windows a new display gets, so they'd show, and names
            // windows that closed since, which fails the capture.
            let (filter, left) = filter_counting(id, true, true)?;
            // Nothing but the desktop: ScreenCaptureKit refuses to capture
            // an empty picture, and the answer is plain anyway.
            if left == 0 {
                return Ok(None);
            }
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
                crate::model::Rect::new(0.0, 0.0, bounds.width, bounds.height)
            });
            config.set_source_rect(CGRect::new(r.x, r.y, r.width, r.height));
            SCScreenshotManager::capture_image(&filter, &config)
                .map(Some)
                .map_err(|e| e.to_string())
        };
    let mut result = capture(size, source);
    // ScreenCaptureKit sometimes fails to start the capture for a moment,
    // after a window on the display was resized: try again a few times.
    for wait in [100, 300, 700] {
        if result.is_ok() {
            break;
        }
        forget();
        std::thread::sleep(Duration::from_millis(wait));
        result = capture(size, source);
    }
    // Still failing on a region: cut it from a whole capture instead.
    if let (Err(error), Some(region)) = (&result, source) {
        tracing::debug!("zoom of display {id} failed ({error}); cropping a whole capture");
        let bounds = super::cg::display_bounds(id);
        let scale = (size.0 / region.width)
            .max(size.1 / region.height)
            .clamp(0.5, 2.0);
        let whole = (
            (bounds.width * scale).round(),
            (bounds.height * scale).round(),
        );
        match capture(whole, None) {
            Ok(Some(image)) => {
                let pixels = crate::model::Rect::new(
                    region.x * scale,
                    region.y * scale,
                    region.width * scale,
                    region.height * scale,
                );
                return crop(&image, pixels, size, format);
            }
            Ok(None) => return plain(size, format),
            Err(_) => {}
        }
    }
    match result? {
        Some(image) => encode(&image, format),
        None => plain(size, format),
    }
}

#[cfg(debug_assertions)]
/// `region` of display `id`, in its points, at `scale` pixels per point,
/// as PNG: the wallpaper and the windows over it as they show, without
/// the menu bar macOS draws on an Agent Display or the cursor. For
/// `debugSnapshot`, which compares two in a row byte for byte. Blocking.
pub(crate) fn region_as_shown(
    id: DisplayId,
    region: crate::model::Rect,
    scale: f64,
) -> Result<Shot, String> {
    let capture = || -> Result<CGImage, String> {
        let (filter, _) = filter_counting(id, true, false)?;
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
pub(crate) fn samples(id: DisplayId, source: crate::model::Rect) -> Result<Vec<u8>, String> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_core_graphics::{CGBitmapContextGetData, CGContext};
    let (width, height) = (whole(source.width) as usize, whole(source.height) as usize);
    if width == 0 || height == 0 {
        return Err("nothing to capture".into());
    }
    let capture = || -> Result<Option<CGImage>, String> {
        let (filter, left) = filter_counting(id, true, true)?;
        if left == 0 {
            return Ok(None);
        }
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
        SCScreenshotManager::capture_image(&filter, &config)
            .map(Some)
            .map_err(|e| e.to_string())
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
fn crop(
    image: &CGImage,
    rect: crate::model::Rect,
    size: (f64, f64),
    format: Format,
) -> Result<Shot, String> {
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
    source: crate::model::Rect,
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
    source: Option<crate::model::Rect>,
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
