//! Headless Wayland frame capture (`ext-image-copy-capture-v1` with
//! `zwlr_screencopy_manager_v1` fallback), PNG/JPEG encoding, region zoom,
//! and display settle detection.

use super::wayland_io;
use super::{EncodedImage, RawFrame};
use anyhow::{Context, Result};
use base64::Engine as _;
use image::ImageEncoder as _;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use memmap2::MmapMut;
use parking_lot::Mutex;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::tempfile;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_output, wl_registry, wl_shm, wl_shm_pool,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1, ext_output_image_capture_source_manager_v1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1, ext_image_copy_capture_manager_v1,
    ext_image_copy_capture_session_v1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1, zwlr_screencopy_manager_v1,
};

/// Shared latest captured frame per display, used by both MCP screenshots and
/// Web Preview MJPEG feeds.
pub(crate) struct CaptureHandle {
    wayland_socket: PathBuf,
    latest: Mutex<Option<Arc<RawFrame>>>,
}

impl CaptureHandle {
    pub(crate) fn new(wayland_socket: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            wayland_socket,
            latest: Mutex::new(None),
        })
    }

    /// Capture a fresh RGB frame synchronously from the display's Wayland socket.
    pub(crate) fn capture_now(&self) -> Result<Arc<RawFrame>> {
        let (width, height, rgb) = capture_wayland_frame(&self.wayland_socket)?;
        let frame = Arc::new(RawFrame { width, height, rgb });
        *self.latest.lock() = Some(frame.clone());
        Ok(frame)
    }

    /// Return the most recently captured frame, or capture one if none exists yet.
    #[expect(dead_code, reason = "used by preview stream fast path")]
    pub(crate) fn latest_or_capture(&self) -> Result<Arc<RawFrame>> {
        if let Some(frame) = self.latest.lock().clone() {
            return Ok(frame);
        }
        self.capture_now()
    }

    /// Wait briefly until two consecutive frames hash identically (max 600 ms).
    pub(crate) fn settle(&self) -> Result<Arc<RawFrame>> {
        let deadline = Instant::now() + Duration::from_millis(600);
        let mut prev_hash: Option<u64> = None;
        loop {
            let frame = self.capture_now()?;
            let hash = hash_rgb(&frame.rgb);
            if prev_hash == Some(hash) || Instant::now() >= deadline {
                return Ok(frame);
            }
            prev_hash = Some(hash);
            std::thread::sleep(Duration::from_millis(80));
        }
    }
}

fn hash_rgb(rgb: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    // Sample every 16th byte for sub-millisecond change detection on 1080p frames.
    for chunk in rgb.chunks(64) {
        if let Some(&b) = chunk.first() {
            b.hash(&mut hasher);
        }
    }
    rgb.len().hash(&mut hasher);
    hasher.finish()
}

/// Encode a full frame as PNG (with `shot_scale` downscaling when larger than Claude's budget).
pub(crate) fn encode_screenshot_png(frame: &RawFrame) -> Result<EncodedImage> {
    let scale =
        agent_screen_model::model::shot_scale((f64::from(frame.width), f64::from(frame.height)));
    let (out_w, out_h, rgb) = if scale < 0.999 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "scaled screenshot dimensions are positive and within u32"
        )]
        let tw = (f64::from(frame.width) * scale).round().max(1.0) as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "scaled screenshot dimensions are positive and within u32"
        )]
        let th = (f64::from(frame.height) * scale).round().max(1.0) as u32;
        let resized = resize_rgb(&frame.rgb, frame.width, frame.height, tw, th)?;
        (tw, th, resized)
    } else {
        (frame.width, frame.height, frame.rgb.clone())
    };
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(&rgb, out_w, out_h, image::ExtendedColorType::Rgb8)?;
    Ok(EncodedImage {
        width: out_w,
        height: out_h,
        mime_type: "image/png",
        data_base64: base64::engine::general_purpose::STANDARD.encode(png),
    })
}

/// Crop a region `[x1, y1, x2, y2]` in screenshot pixels and encode as PNG.
pub(crate) fn encode_crop_png(
    frame: &RawFrame,
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
) -> Result<EncodedImage> {
    let left = x1.min(frame.width.saturating_sub(1));
    let top = y1.min(frame.height.saturating_sub(1));
    let right = x2.clamp(left + 1, frame.width);
    let bottom = y2.clamp(top + 1, frame.height);
    let cw = right - left;
    let ch = bottom - top;
    let mut cropped = Vec::with_capacity((cw * ch * 3) as usize);
    let row_bytes = (frame.width * 3) as usize;
    let start_col = (left * 3) as usize;
    let span = (cw * 3) as usize;
    for y in top..bottom {
        let row_start = (y as usize) * row_bytes + start_col;
        cropped.extend_from_slice(&frame.rgb[row_start..row_start + span]);
    }
    let mut png = Vec::new();
    PngEncoder::new(&mut png).write_image(&cropped, cw, ch, image::ExtendedColorType::Rgb8)?;
    Ok(EncodedImage {
        width: cw,
        height: ch,
        mime_type: "image/png",
        data_base64: base64::engine::general_purpose::STANDARD.encode(png),
    })
}

/// Encode a frame as JPEG for Web Preview (downscaled to `MAX_PREVIEW_WIDTH`).
pub(crate) fn encode_preview_jpeg(frame: &RawFrame, quality: u8) -> Result<Vec<u8>> {
    let (tw, th) = agent_screen_model::web_preview::preview_size((frame.width, frame.height));
    let rgb = if tw == frame.width && th == frame.height {
        frame.rgb.clone()
    } else {
        resize_rgb(&frame.rgb, frame.width, frame.height, tw, th)?
    };
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality).write_image(
        &rgb,
        tw,
        th,
        image::ExtendedColorType::Rgb8,
    )?;
    Ok(out)
}

fn resize_rgb(src: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Result<Vec<u8>> {
    let img = image::RgbImage::from_raw(w, h, src.to_vec())
        .context("invalid raw RGB buffer dimensions")?;
    let resized = image::imageops::resize(&img, tw, th, image::imageops::FilterType::Triangle);
    Ok(resized.into_raw())
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum FrameOutcome {
    #[default]
    Pending,
    Ready,
    Failed,
}

#[derive(Default)]
struct CaptureState {
    shm: Option<wl_shm::WlShm>,
    output: Option<wl_output::WlOutput>,
    screencopy: Option<zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1>,
    ext_capture: Option<ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1>,
    ext_source_mgr:
        Option<ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1>,

    sc_fmt: Option<(wl_shm::Format, u32, u32, u32)>,
    sc_outcome: FrameOutcome,

    ext_size: Option<(u32, u32)>,
    ext_formats: Vec<wl_shm::Format>,
    ext_session_ready: bool,
    ext_outcome: FrameOutcome,
    sync_done: bool,
}

impl Dispatch<wl_callback::WlCallback, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.sync_done = true;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for CaptureState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_output" if state.output.is_none() => {
                    state.output = Some(reg.bind(name, version.min(4), qh, ()));
                }
                "zwlr_screencopy_manager_v1" => {
                    state.screencopy = Some(reg.bind(name, version.min(3), qh, ()));
                }
                "ext_image_copy_capture_manager_v1" => {
                    state.ext_capture = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "ext_output_image_capture_source_manager_v1" => {
                    state.ext_source_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

macro_rules! noop_capture_dispatch {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for CaptureState {
                fn event(
                    _: &mut Self,
                    _: &$ty,
                    _: <$ty as wayland_client::Proxy>::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {}
            }
        )*
    };
}

noop_capture_dispatch!(
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
    wl_output::WlOutput,
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
);

impl Dispatch<zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format: WEnum::Value(fmt),
                width,
                height,
                stride,
            } => state.sc_fmt = Some((fmt, width, height, stride)),
            zwlr_screencopy_frame_v1::Event::Ready { .. } => state.sc_outcome = FrameOutcome::Ready,
            zwlr_screencopy_frame_v1::Event::Failed => state.sc_outcome = FrameOutcome::Failed,
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()>
    for CaptureState
{
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_session_v1::Event::BufferSize { width, height } => {
                state.ext_size = Some((width, height));
            }
            ext_image_copy_capture_session_v1::Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => state.ext_formats.push(fmt),
            ext_image_copy_capture_session_v1::Event::Done => state.ext_session_ready = true,
            _ => {}
        }
    }
}

impl Dispatch<ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1, ()> for CaptureState {
    fn event(
        state: &mut Self,
        _: &ext_image_copy_capture_frame_v1::ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_image_copy_capture_frame_v1::Event::Ready => {
                state.ext_outcome = FrameOutcome::Ready;
            }
            ext_image_copy_capture_frame_v1::Event::Failed { .. } => {
                state.ext_outcome = FrameOutcome::Failed;
            }
            _ => {}
        }
    }
}

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(3);

fn dispatch_once_until(
    conn: &Connection,
    eq: &mut wayland_client::EventQueue<CaptureState>,
    state: &mut CaptureState,
    deadline: Instant,
) -> Result<()> {
    wayland_io::dispatch_once_until(conn, eq, state, deadline, "Wayland capture")
}

/// Perform a deadline-bounded Wayland display sync roundtrip.
fn roundtrip_until(
    conn: &Connection,
    eq: &mut wayland_client::EventQueue<CaptureState>,
    qh: &QueueHandle<CaptureState>,
    state: &mut CaptureState,
    deadline: Instant,
) -> Result<()> {
    state.sync_done = false;
    let _cb = conn.display().sync(qh, ());
    while !state.sync_done {
        if Instant::now() >= deadline {
            anyhow::bail!("Wayland capture roundtrip timed out");
        }
        dispatch_once_until(conn, eq, state, deadline)?;
    }
    Ok(())
}

fn capture_wayland_frame(wayland_socket: &PathBuf) -> Result<(u32, u32, Vec<u8>)> {
    let stream = UnixStream::connect(wayland_socket)
        .with_context(|| format!("connect wayland socket {}", wayland_socket.display()))?;
    stream.set_read_timeout(Some(CAPTURE_TIMEOUT)).ok();
    stream.set_write_timeout(Some(CAPTURE_TIMEOUT)).ok();
    let deadline = Instant::now() + CAPTURE_TIMEOUT;
    let conn = Connection::from_socket(stream)?;
    let mut eq = conn.new_event_queue();
    let qh = eq.handle();
    let mut state = CaptureState::default();
    let _registry = conn.display().get_registry(&qh, ());
    roundtrip_until(&conn, &mut eq, &qh, &mut state, deadline)?;
    roundtrip_until(&conn, &mut eq, &qh, &mut state, deadline)?;

    let shm = state.shm.clone().context("compositor missing wl_shm")?;
    let output = state
        .output
        .clone()
        .context("compositor missing wl_output")?;

    if let (Some(ext_cap), Some(ext_src)) =
        (state.ext_capture.clone(), state.ext_source_mgr.clone())
        && let Ok(frame) = capture_via_ext(
            &conn, &mut eq, &qh, &mut state, &shm, &output, &ext_cap, &ext_src, deadline,
        )
    {
        return Ok(frame);
    }

    let sc = state.screencopy.clone().context(
        "compositor supports neither ext-image-copy-capture-v1 nor zwlr_screencopy_manager_v1",
    )?;
    capture_via_screencopy(
        &conn, &mut eq, &qh, &mut state, &shm, &output, &sc, deadline,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "Wayland capture requires connection, bound protocol globals, and deadline"
)]
fn capture_via_ext(
    conn: &Connection,
    eq: &mut wayland_client::EventQueue<CaptureState>,
    qh: &QueueHandle<CaptureState>,
    state: &mut CaptureState,
    shm: &wl_shm::WlShm,
    output: &wl_output::WlOutput,
    ext_cap: &ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1,
    ext_src: &ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
    deadline: Instant,
) -> Result<(u32, u32, Vec<u8>)> {
    let source = ext_src.create_source(output, qh, ());
    let session = ext_cap.create_session(
        &source,
        ext_image_copy_capture_manager_v1::Options::PaintCursors,
        qh,
        (),
    );
    while !state.ext_session_ready {
        if Instant::now() >= deadline {
            session.destroy();
            source.destroy();
            anyhow::bail!("ext-image-copy-capture session timed out");
        }
        dispatch_once_until(conn, eq, state, deadline)?;
    }
    let (w, h) = state
        .ext_size
        .context("ext-image-copy-capture missing buffer size")?;
    let fmt = pick_shm_format(&state.ext_formats).unwrap_or(wl_shm::Format::Xrgb8888);
    let stride = w * 4;
    let (_pool, buf, mmap) = make_shm_buffer(shm, qh, w, h, stride, fmt)?;

    let frame = session.create_frame(qh, ());
    frame.attach_buffer(&buf);
    #[expect(
        clippy::cast_possible_wrap,
        reason = "Wayland damage_buffer takes i32 dimensions"
    )]
    frame.damage_buffer(0, 0, w as i32, h as i32);
    frame.capture();
    while state.ext_outcome == FrameOutcome::Pending {
        if Instant::now() >= deadline {
            frame.destroy();
            session.destroy();
            source.destroy();
            anyhow::bail!("ext-image-copy-capture frame timed out");
        }
        dispatch_once_until(conn, eq, state, deadline)?;
    }
    frame.destroy();
    session.destroy();
    source.destroy();
    if state.ext_outcome == FrameOutcome::Failed {
        anyhow::bail!("ext-image-copy-capture frame failed");
    }
    Ok((w, h, convert_to_rgb(&mmap, w, h, stride, fmt)))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Wayland capture requires connection, bound protocol globals, and deadline"
)]
fn capture_via_screencopy(
    conn: &Connection,
    eq: &mut wayland_client::EventQueue<CaptureState>,
    qh: &QueueHandle<CaptureState>,
    state: &mut CaptureState,
    shm: &wl_shm::WlShm,
    output: &wl_output::WlOutput,
    sc: &zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
    deadline: Instant,
) -> Result<(u32, u32, Vec<u8>)> {
    let frame = sc.capture_output(1, output, qh, ());
    while state.sc_fmt.is_none() && state.sc_outcome != FrameOutcome::Failed {
        if Instant::now() >= deadline {
            frame.destroy();
            anyhow::bail!("wlr-screencopy buffer advertisement timed out");
        }
        dispatch_once_until(conn, eq, state, deadline)?;
    }
    let (fmt, w, h, stride) = state
        .sc_fmt
        .context("screencopy did not advertise buffer")?;
    let (_pool, buf, mmap) = make_shm_buffer(shm, qh, w, h, stride, fmt)?;
    frame.copy(&buf);
    while state.sc_outcome == FrameOutcome::Pending {
        if Instant::now() >= deadline {
            frame.destroy();
            anyhow::bail!("wlr-screencopy frame timed out");
        }
        dispatch_once_until(conn, eq, state, deadline)?;
    }
    frame.destroy();
    if state.sc_outcome == FrameOutcome::Failed {
        anyhow::bail!("wlr-screencopy frame failed");
    }
    Ok((w, h, convert_to_rgb(&mmap, w, h, stride, fmt)))
}

fn pick_shm_format(formats: &[wl_shm::Format]) -> Option<wl_shm::Format> {
    for preferred in [
        wl_shm::Format::Xrgb8888,
        wl_shm::Format::Argb8888,
        wl_shm::Format::Xbgr8888,
        wl_shm::Format::Abgr8888,
    ] {
        if formats.contains(&preferred) {
            return Some(preferred);
        }
    }
    formats.first().copied()
}

fn make_shm_buffer(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<CaptureState>,
    w: u32,
    h: u32,
    stride: u32,
    fmt: wl_shm::Format,
) -> Result<(wl_shm_pool::WlShmPool, wl_buffer::WlBuffer, MmapMut)> {
    let size = (stride as usize) * (h as usize);
    let file = tempfile()?;
    file.set_len(size as u64)?;
    // SAFETY: `file` is a freshly created private temporary file of exact `size` bytes,
    // exclusively owned by this function and mapped for Wayland SHM writes.
    let mmap = unsafe { MmapMut::map_mut(&file)? };
    let size_i32 = i32::try_from(size).context("SHM buffer exceeds i32 size")?;
    let w_i32 = i32::try_from(w).context("frame width exceeds i32")?;
    let h_i32 = i32::try_from(h).context("frame height exceeds i32")?;
    let stride_i32 = i32::try_from(stride).context("frame stride exceeds i32")?;
    let pool = shm.create_pool(file.as_fd(), size_i32, qh, ());
    let buf = pool.create_buffer(0, w_i32, h_i32, stride_i32, fmt, qh, ());
    Ok((pool, buf, mmap))
}

fn convert_to_rgb(src: &[u8], w: u32, h: u32, stride: u32, fmt: wl_shm::Format) -> Vec<u8> {
    let is_bgrx = matches!(fmt, wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888);
    let width = w as usize;
    let height = h as usize;
    let stride = stride as usize;
    let mut rgb = vec![0u8; width * height * 3];
    for y in 0..height {
        let row = &src[y * stride..y * stride + width * 4];
        let dst = &mut rgb[y * width * 3..(y + 1) * width * 3];
        for x in 0..width {
            if is_bgrx {
                // Little-endian R, G, B, X/A
                dst[x * 3] = row[x * 4];
                dst[x * 3 + 1] = row[x * 4 + 1];
                dst[x * 3 + 2] = row[x * 4 + 2];
            } else {
                // Wayland Xrgb8888 / Argb8888 is little-endian B, G, R, X/A
                dst[x * 3] = row[x * 4 + 2];
                dst[x * 3 + 1] = row[x * 4 + 1];
                dst[x * 3 + 2] = row[x * 4];
            }
        }
    }
    rgb
}
