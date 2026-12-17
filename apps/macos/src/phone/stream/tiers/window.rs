//! Tier `sc-window`: a native zero-copy window-level `SCStream` of the macOS
//! window showing the phone (`iPhone Mirroring` or `Simulator.app`), straight
//! to GPU-backed 420f `CVPixelBuffer`s. Self-contained so it can move beside
//! the phone window code.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode};
use crate::phone::stream::WARN;
use crate::phone::stream::slot::FrameSink;
use crate::phone::{ios_mirroring, ios_sim};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use core_foundation::base::TCFType;
use core_video::pixel_buffer::CVPixelBuffer;
use screencapturekit::cm::{CMTime, SCFrameStatus};
use screencapturekit::prelude::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const WINDOW_CHECK_INTERVAL: Duration = Duration::from_millis(800);

/// Capture rectangle `(x, y, width, height)` inside the window, in points.
type SourceRect = (f64, f64, f64, f64);

fn window_stream_config(
    pixels: (u32, u32),
    source_rect: SourceRect,
    fps: i32,
) -> SCStreamConfiguration {
    let w = (pixels.0 & !1).max(2);
    let h = (pixels.1 & !1).max(2);
    let mut config = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, fps.clamp(1, 60)))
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
    let (sx, sy, sw, sh) = source_rect;
    if sw > 20.0 && sh > 20.0 {
        config.set_source_rect(CGRect::new(sx, sy, sw, sh));
    }
    config
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "sides are clamped to at most 1680 and at least 2"
)]
fn target_window_pixels(source_rect: SourceRect, mode: SurfaceMode) -> (u32, u32) {
    let src_w = source_rect.2.max(2.0);
    let src_h = source_rect.3.max(2.0);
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

enum StreamWindow {
    Unique(u32, SourceRect),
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

fn source_rect_changed(a: SourceRect, b: SourceRect) -> bool {
    (a.0 - b.0).abs() > 1.0
        || (a.1 - b.1).abs() > 1.0
        || (a.2 - b.2).abs() > 1.0
        || (a.3 - b.3).abs() > 1.0
}

fn window_cap_action(
    broken: bool,
    current_wid: u32,
    current_rect: SourceRect,
    lookup: &StreamWindow,
) -> WindowCapAction {
    match lookup {
        StreamWindow::Unique(wid, rect) if !broken && *wid == current_wid => {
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

fn lookup_stream_window(info: &PhoneInfo) -> StreamWindow {
    match info.route {
        PhoneRoute::IphoneMirroring => match ios_mirroring::stream_window() {
            Some((wid, rect)) => StreamWindow::Unique(wid, rect),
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
                    StreamWindow::Unique(wid, (0.0, inset, w, (h - inset).max(2.0)))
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
    window_id: u32,
    source_rect: SourceRect,
    broken: Arc<AtomicBool>,
    stopped: AtomicBool,
    sink: FrameSink,
}

impl WindowCapture {
    fn start(
        window_id: u32,
        source_rect: SourceRect,
        mode: SurfaceMode,
        sink: FrameSink,
    ) -> Result<Self, String> {
        let content = SCShareableContent::create()
            .with_on_screen_windows_only(true)
            .get()
            .map_err(|e| format!("could not list windows for phone stream: {e}"))?;
        let window = content
            .windows()
            .into_iter()
            .find(|w| w.window_id() == window_id)
            .ok_or_else(|| format!("phone window {window_id} is not capturable"))?;

        let filter = SCContentFilter::create()
            .with_window(&window)
            .build()
            .map_err(|e| e.to_string())?;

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

        let config = window_stream_config(
            target_window_pixels(source_rect, mode),
            source_rect,
            window_fps(mode),
        );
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
                    if raw.is_null() {
                        return;
                    }
                    // SAFETY: `raw` is a non-null CVPixelBuffer borrowed from
                    // the sample; the get rule retains it for the wrapper.
                    let buffer = unsafe { CVPixelBuffer::wrap_under_get_rule(raw.cast()) };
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
            window_id,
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
                self.window_id
            );
        }
    }

    fn reconfigure(&mut self, source_rect: SourceRect, mode: SurfaceMode) -> Result<(), String> {
        let config = window_stream_config(
            target_window_pixels(source_rect, mode),
            source_rect,
            window_fps(mode),
        );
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
    fn refit(&mut self, source_rect: SourceRect) -> StreamHealth {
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
    fn retarget(&mut self, window_id: u32, source_rect: SourceRect) -> StreamHealth {
        self.cap.stop("");
        match WindowCapture::start(window_id, source_rect, self.mode, self.sink.clone()) {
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
            window_cap_action(broken, self.cap.window_id, self.cap.source_rect, &lookup),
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
                if self.cap.is_broken() || self.cap.window_id != wid {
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
        let portrait = (9.0, 39.0, 428.0, 930.0);
        let jitter = (9.5, 39.4, 428.5, 929.5);
        let landscape = (9.0, 39.0, 930.0, 428.0);
        let action =
            |broken, lookup: StreamWindow| window_cap_action(broken, 42, portrait, &lookup);
        assert_eq!(
            action(false, StreamWindow::Unique(42, portrait)),
            WindowCapAction::Healthy
        );
        assert_eq!(
            action(false, StreamWindow::Unique(42, jitter)),
            WindowCapAction::Healthy
        );
        assert_eq!(
            action(false, StreamWindow::Unique(42, landscape)),
            WindowCapAction::Reconfigure
        );
        assert_eq!(
            action(false, StreamWindow::Unique(99, portrait)),
            WindowCapAction::Start
        );
        assert_eq!(
            action(true, StreamWindow::Unique(42, portrait)),
            WindowCapAction::Start
        );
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
    fn target_window_pixels_caps_the_longest_side_per_mode_and_keeps_sides_even() {
        let rect = (0.0, 0.0, 430.0, 932.0);
        assert_eq!(target_window_pixels(rect, SurfaceMode::Viewer), (774, 1680));
        assert_eq!(target_window_pixels(rect, SurfaceMode::Peek), (220, 480));
        assert_eq!(
            target_window_pixels((0.0, 0.0, 1.0, 1.0), SurfaceMode::Peek),
            (2, 2)
        );
    }
}
