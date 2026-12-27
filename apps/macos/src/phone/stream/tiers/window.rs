//! Tier `sc-window`: a native zero-copy window-level `SCStream` of the macOS
//! window showing the phone (`iPhone Mirroring` or `Simulator.app`), straight
//! to GPU-backed 420f `CVPixelBuffer`s. Self-contained so it can move beside
//! the phone window code.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode};
use crate::mac::cg;
use crate::model::{DisplayId, Rect};
use crate::phone::stream::WARN;
use crate::phone::stream::slot::FrameSink;
use crate::phone::{ios_mirroring, ios_sim};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use screencapturekit::cm::{CMTime, SCFrameStatus};
use screencapturekit::prelude::*;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const WINDOW_CHECK_INTERVAL: Duration = Duration::from_millis(800);

fn window_stream_config(rect: Rect, mode: SurfaceMode) -> SCStreamConfiguration {
    let (w, h) = target_window_pixels(rect, mode);
    let mut config = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, window_fps(mode)))
        .with_shows_cursor(false)
        .with_queue_depth(4);
    if let Err(err) = config.set_ignores_shadows_single_window(true) {
        tracing::warn!("phone window stream: set_ignores_shadows_single_window failed: {err}");
    }
    if let Err(err) = config.set_capture_resolution_type(
        screencapturekit::stream::configuration::SCCaptureResolutionType::Best,
    ) {
        tracing::warn!("phone window stream: set_capture_resolution_type(Best) failed: {err}");
    }
    config.set_background_color(0.0, 0.0, 0.0);
    config.set_source_rect(CGRect::new(rect.x, rect.y, rect.width, rect.height));
    config
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sides are clamped to at most 1680 and at least 2"
)]
fn target_window_pixels(source_rect: Rect, mode: SurfaceMode) -> (u32, u32) {
    let src_w = source_rect.width.max(2.0);
    let src_h = source_rect.height.max(2.0);
    let (scale, max_dim) = match mode {
        SurfaceMode::Viewer => (2.0, 1680.0),
        SurfaceMode::Peek => (1.0, 480.0),
    };
    let mut w = src_w * scale;
    let mut h = src_h * scale;
    let longest = w.max(h);
    if longest > max_dim {
        let factor = max_dim / longest;
        w *= factor;
        h *= factor;
    }
    (
        ((w.round() as u32) & !1).max(2),
        ((h.round() as u32) & !1).max(2),
    )
}

const fn window_fps(mode: SurfaceMode) -> i32 {
    match mode {
        SurfaceMode::Viewer => 60,
        SurfaceMode::Peek => 10,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowKey {
    id: u32,
    display: Option<DisplayId>,
}

impl WindowKey {
    fn independent(id: u32) -> Self {
        Self { id, display: None }
    }

    fn filter(self, content: &SCShareableContent) -> Result<SCContentFilter, String> {
        let window = content
            .windows()
            .into_iter()
            .find(|w| w.window_id() == self.id)
            .ok_or_else(|| format!("phone window {} is not capturable", self.id))?;
        let builder = SCContentFilter::create();
        let filter = if let Some(id) = self.display {
            let display = content
                .displays()
                .into_iter()
                .find(|d| d.display_id() == id)
                .ok_or_else(|| format!("phone display {id} is not capturable"))?;
            builder
                .with_display(&display)
                .with_including_windows(&[&window])
        } else {
            builder.with_window(&window)
        };
        filter.build().map_err(|e| e.to_string())
    }
}

enum StreamWindow {
    Unique(WindowKey, Rect),
    NotFound,
    /// Ambiguous match, failed peer check, or an iOS Simulator whose booted
    /// UDID/window is no longer verified: tear down any active `SCStream` and
    /// fall back to UDID-based polling immediately.
    Invalid(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowCapAction {
    Healthy,
    Reconfigure,
    Start,
    StopAndPoll,
}

fn source_rect_changed(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() > 1.0
        || (a.y - b.y).abs() > 1.0
        || (a.width - b.width).abs() > 1.0
        || (a.height - b.height).abs() > 1.0
}

fn window_cap_action(
    broken: bool,
    current_key: WindowKey,
    current_rect: Rect,
    lookup: &StreamWindow,
) -> WindowCapAction {
    match lookup {
        StreamWindow::Unique(wid, rect) if !broken && *wid == current_key => {
            if source_rect_changed(current_rect, *rect) {
                WindowCapAction::Reconfigure
            } else {
                WindowCapAction::Healthy
            }
        }
        StreamWindow::Unique(_, _) => WindowCapAction::Start,
        StreamWindow::Invalid(_) => WindowCapAction::StopAndPoll,
        StreamWindow::NotFound if broken => WindowCapAction::StopAndPoll,
        StreamWindow::NotFound => WindowCapAction::Healthy,
    }
}

// ScreenCaptureKit alternates two backgrounds for the independent
// iPhone Mirroring unlock window. The single-window inclusion filter
// composites a stable background but crops in display-local points.
fn mirror_source(
    id: u32,
    bounds: Rect,
    displays: impl Iterator<Item = (DisplayId, Rect)>,
) -> StreamWindow {
    let local = ios_mirroring::local_content_rect(bounds);
    let picture = local.offset(bounds.x, bounds.y);
    for (display, area) in displays {
        if picture.x >= area.x
            && picture.y >= area.y
            && picture.max_x() <= area.max_x()
            && picture.max_y() <= area.max_y()
        {
            return StreamWindow::Unique(
                WindowKey {
                    id,
                    display: Some(display),
                },
                picture.offset(-area.x, -area.y),
            );
        }
    }
    StreamWindow::Unique(WindowKey::independent(id), local)
}

fn lookup_stream_window(info: &PhoneInfo) -> StreamWindow {
    match info.route {
        PhoneRoute::IphoneMirroring => match ios_mirroring::stream_window(info) {
            Some((wid, bounds)) => mirror_source(
                wid,
                bounds,
                cg::active_displays()
                    .into_iter()
                    .map(|id| (id, cg::display_bounds(id))),
            ),
            None => StreamWindow::NotFound,
        },
        PhoneRoute::IosSimulator => {
            match ios_sim::stream_window_checked(
                &info.serial,
                &info.name,
                info.os_version.as_deref(),
            ) {
                Ok((wid, (w, h))) => {
                    let (w, h) = (f64::from(w), f64::from(h));
                    let inset = 28.0_f64.min(h * 0.10);
                    StreamWindow::Unique(
                        WindowKey::independent(wid),
                        Rect::new(0.0, inset, w, (h - inset).max(2.0)),
                    )
                }
                Err(err) => StreamWindow::Invalid(format!("{err:?}")),
            }
        }
        _ => StreamWindow::NotFound,
    }
}

/// Live window-level `SCStream` capturing a macOS phone window (`iPhone Mirroring`
/// or `Simulator.app`) straight to GPU-backed 420f `CVPixelBuffer`s.
struct WindowCapture {
    stream: SCStream,
    key: WindowKey,
    source_rect: Rect,
    broken: Arc<AtomicBool>,
    stopped: AtomicBool,
    sink: FrameSink,
}

impl WindowCapture {
    fn start(
        key: WindowKey,
        source_rect: Rect,
        mode: SurfaceMode,
        sink: FrameSink,
    ) -> Result<Self, String> {
        let content = SCShareableContent::create()
            .with_on_screen_windows_only(true)
            .get()
            .map_err(|e| format!("could not list windows for phone stream: {e}"))?;
        let filter = key.filter(&content)?;
        let window_id = key.id;

        let broken = Arc::new(AtomicBool::new(false));
        let broken_flag = broken.clone();
        let delegate =
            screencapturekit::stream::delegate_trait::StreamCallbacks::new().on_stop(move |err| {
                if let Some(err) = err {
                    tracing::warn!("phone window stream {window_id} stopped with error: {err}");
                } else {
                    tracing::debug!("phone window stream {window_id} stopped");
                }
                broken_flag.store(true, Ordering::Release);
            });

        let config = window_stream_config(source_rect, mode);
        let mut stream = SCStream::new_with_delegate(&filter, &config, delegate)
            .map_err(|e| format!("SCStream creation failed: {e}"))?;

        let broken_out = broken.clone();
        let sink_out = sink.clone();
        stream
            .add_output_handler(
                move |sample: CMSampleBuffer, kind: SCStreamOutputType| {
                    if broken_out.load(Ordering::Acquire)
                        || kind != SCStreamOutputType::Screen
                        || sample.frame_status() != Some(SCFrameStatus::Complete)
                    {
                        return;
                    }
                    let raw = sample.image_buffer_ptr_borrowed();
                    let Some(ptr) = NonNull::new(raw.cast::<CVPixelBuffer>()) else {
                        return;
                    };
                    // SAFETY: `raw` is a non-null CVPixelBuffer borrowed from
                    // the sample; `CFRetained::retain` retains it for the wrapper.
                    let buffer = unsafe { CFRetained::retain(ptr) };
                    sink_out.publish_if_not_broken(buffer, &broken_out);
                },
                SCStreamOutputType::Screen,
            )
            .map_err(|e| format!("add_output_handler failed: {e}"))?;

        stream
            .start_capture()
            .map_err(|e| format!("start_capture failed: {e}"))?;

        Ok(Self {
            stream,
            key,
            source_rect,
            broken,
            stopped: AtomicBool::new(false),
            sink,
        })
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    fn stop(&mut self, when: &str) {
        self.sink.halt_flag(&self.broken);
        if !self.stopped.swap(true, Ordering::AcqRel)
            && let Err(err) = self.stream.stop_capture()
        {
            tracing::warn!(
                "phone window stream {} stop_capture failed{when}: {err}",
                self.key.id
            );
        }
    }

    fn reconfigure(&mut self, source_rect: Rect, mode: SurfaceMode) -> Result<(), String> {
        let config = window_stream_config(source_rect, mode);
        self.stream
            .update_configuration(&config)
            .map_err(|e| format!("update_configuration failed: {e}"))?;
        self.source_rect = source_rect;
        Ok(())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        self.stop(" on drop");
    }
}

struct WindowTransport {
    info: PhoneInfo,
    cap: WindowCapture,
    sink: FrameSink,
    mode: SurfaceMode,
    last_check: Instant,
}

fn start_failed(info: &PhoneInfo, detail: String) -> StreamFault {
    WARN.warn_steady("window-start", || {
        format!(
            "phone stream {}: SCStream start failed ({detail}); falling back to polling",
            info.id
        )
    });
    StreamFault::plain(detail)
}

pub(super) fn open(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let (wid, source_rect) = match lookup_stream_window(info) {
        StreamWindow::Unique(wid, rect) => (wid, rect),
        StreamWindow::Invalid(why) => {
            return Err(start_failed(
                info,
                format!("phone window lookup unavailable or ambiguous ({why})"),
            ));
        }
        StreamWindow::NotFound => {
            return Err(start_failed(info, "phone window not found".to_string()));
        }
    };
    let cap = WindowCapture::start(wid, source_rect, ctx.mode, ctx.sink.clone())
        .map_err(|err| start_failed(info, err))?;
    Ok(Box::new(WindowTransport {
        info: info.clone(),
        cap,
        sink: ctx.sink,
        mode: ctx.mode,
        last_check: Instant::now(),
    }))
}

impl WindowTransport {
    /// Follow a resized or rotated window in place.
    fn refit(&mut self, source_rect: Rect) -> StreamHealth {
        match self.cap.reconfigure(source_rect, self.mode) {
            Ok(()) => StreamHealth::Live,
            Err(err) => {
                tracing::warn!(
                    "phone stream {}: SCStream reconfigure failed ({err}); tearing down to recover",
                    self.info.id
                );
                StreamHealth::Ended(StreamFault::plain(format!(
                    "SCStream reconfigure failed: {err}"
                )))
            }
        }
    }

    /// Move the capture to a new or restarted window.
    fn retarget(&mut self, key: WindowKey, source_rect: Rect) -> StreamHealth {
        self.cap.stop("");
        match WindowCapture::start(key, source_rect, self.mode, self.sink.clone()) {
            Ok(new_cap) => {
                self.cap = new_cap;
                StreamHealth::Live
            }
            Err(err) => {
                tracing::warn!(
                    "phone stream {}: SCStream retarget failed ({err}); falling back to polling",
                    self.info.id
                );
                StreamHealth::Ended(StreamFault::plain(err))
            }
        }
    }
}

impl StreamTransport for WindowTransport {
    fn health(&mut self) -> StreamHealth {
        let broken = self.cap.is_broken();
        if !broken && self.last_check.elapsed() < WINDOW_CHECK_INTERVAL {
            return StreamHealth::Live;
        }
        self.last_check = Instant::now();

        let lookup = lookup_stream_window(&self.info);
        match (
            window_cap_action(broken, self.cap.key, self.cap.source_rect, &lookup),
            lookup,
        ) {
            (WindowCapAction::Healthy, _) => StreamHealth::Live,
            (WindowCapAction::Reconfigure, StreamWindow::Unique(_, rect)) => self.refit(rect),
            (WindowCapAction::Start, StreamWindow::Unique(wid, rect)) => self.retarget(wid, rect),
            (WindowCapAction::Reconfigure, _) => StreamHealth::Live,
            (WindowCapAction::Start, _) => {
                StreamHealth::Ended(StreamFault::plain("SCStream window changed"))
            }
            (WindowCapAction::StopAndPoll, lookup) => {
                let reason = match lookup {
                    StreamWindow::Invalid(why) => why,
                    StreamWindow::NotFound => "window disappeared after SCStream broke".into(),
                    StreamWindow::Unique(_, _) => "window capture stopped".into(),
                };
                tracing::warn!(
                    "phone stream {}: stopping SCStream and falling back to polling ({reason})",
                    self.info.id
                );
                StreamHealth::Ended(StreamFault::plain(reason))
            }
        }
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        if self.mode == mode {
            return true;
        }
        self.mode = mode;
        match lookup_stream_window(&self.info) {
            StreamWindow::Unique(wid, source_rect) => {
                if self.cap.is_broken() || self.cap.key != wid {
                    return false;
                }
                if let Err(err) = self.cap.reconfigure(source_rect, mode) {
                    tracing::warn!(
                        "phone stream {}: live SCStream reconfigure failed ({err}); reopening",
                        self.info.id
                    );
                    return false;
                }
                true
            }
            StreamWindow::Invalid(reason) => {
                tracing::warn!(
                    "phone stream {}: window lookup became invalid during refit ({reason}); reopening",
                    self.info.id
                );
                false
            }
            StreamWindow::NotFound => true,
        }
    }
}

impl Drop for WindowTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.cap.stop("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_cap_action_reconfigures_on_resize_or_rotation_and_handles_ambiguity() {
        let portrait = Rect::new(9.0, 39.0, 428.0, 930.0);
        let jitter = Rect::new(9.5, 39.4, 428.5, 929.5);
        let landscape = Rect::new(9.0, 39.0, 930.0, 428.0);
        let key = WindowKey::independent(42);
        let action = |broken, lookup| window_cap_action(broken, key, portrait, &lookup);
        let same = |rect| StreamWindow::Unique(key, rect);
        assert_eq!(action(false, same(portrait)), WindowCapAction::Healthy);
        assert_eq!(action(false, same(jitter)), WindowCapAction::Healthy);
        assert_eq!(action(false, same(landscape)), WindowCapAction::Reconfigure);
        let replaced = StreamWindow::Unique(WindowKey::independent(99), portrait);
        assert_eq!(action(false, replaced), WindowCapAction::Start);
        assert_eq!(action(true, same(portrait)), WindowCapAction::Start);
        assert_eq!(
            action(false, StreamWindow::Invalid("ambiguous".into())),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            action(true, StreamWindow::Invalid("simctl".into())),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            action(true, StreamWindow::NotFound),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            action(false, StreamWindow::NotFound),
            WindowCapAction::Healthy
        );
    }

    #[test]
    fn mirroring_changes_crop_on_move_and_filter_on_display_change() {
        let left = (11, Rect::new(-1080., -600., 1080., 1400.));
        let right = (12, Rect::new(0., 0., 1728., 1117.));
        let at = |x, y| mirror_source(42, Rect::new(x, y, 446., 978.), [left, right].into_iter());
        let StreamWindow::Unique(key, rect) = at(-850., -500.) else {
            panic!("no window")
        };
        assert_eq!(key.display, Some(11));
        assert_eq!(rect, Rect::new(239., 139., 428., 930.));
        let action = |lookup| window_cap_action(false, key, rect, &lookup);
        assert_eq!(action(at(-850., -500.)), WindowCapAction::Healthy);
        assert_eq!(action(at(-840., -500.)), WindowCapAction::Reconfigure);
        assert_eq!(action(at(230., 100.)), WindowCapAction::Start);
        let StreamWindow::Unique(split, crop) = at(-80., 0.) else {
            panic!("no window")
        };
        assert_eq!(split, WindowKey::independent(42));
        assert_eq!(crop, Rect::new(9., 39., 428., 930.));
    }

    #[test]
    fn target_window_pixels_caps_the_longest_side_per_mode_and_keeps_sides_even() {
        let rect = Rect::new(0.0, 0.0, 430.0, 932.0);
        assert_eq!(target_window_pixels(rect, SurfaceMode::Viewer), (774, 1680));
        assert_eq!(target_window_pixels(rect, SurfaceMode::Peek), (220, 480));
        assert_eq!(
            target_window_pixels(Rect::new(0.0, 0.0, 1.0, 1.0), SurfaceMode::Peek),
            (2, 2)
        );
    }
}
