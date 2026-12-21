//! Windows Graphics Capture (WGC) + `Direct3D11` frame capture backend.
//!
//! Uses `IGraphicsCaptureItemInterop` (`CreateForMonitor` / `CreateForWindow`),
//! `Direct3D11CaptureFramePool::CreateFreeThreaded`, and a CPU-readable D3D11
//! staging texture so Agent Displays can be captured off-screen without moving
//! the user's cursor or activating windows.

use crate::win::ccd::ScreenRect;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Raw 32-bit BGRA frame tightly packed (`width * 4` bytes per row).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CapturedFrame {
    /// Convert tightly packed BGRA8 pixels to RGBA8 (e.g., for PNG/JPEG encoders).
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.bgra.len());
        let (chunks, _) = self.bgra.as_chunks::<4>();
        for px in chunks {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        out
    }

    /// Crop a sub-rectangle `(x, y, width, height)` within this frame.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<Self, CaptureError> {
        let Some(x_end) = x.checked_add(width) else {
            return Err(CaptureError::InvalidDimensions { width, height });
        };
        let Some(y_end) = y.checked_add(height) else {
            return Err(CaptureError::InvalidDimensions { width, height });
        };
        if width == 0 || height == 0 || x_end > self.width || y_end > self.height {
            return Err(CaptureError::InvalidDimensions { width, height });
        }
        let src_row_bytes =
            (self.width as usize)
                .checked_mul(4)
                .ok_or(CaptureError::InvalidDimensions {
                    width: self.width,
                    height: self.height,
                })?;
        let dst_row_bytes = (width as usize)
            .checked_mul(4)
            .ok_or(CaptureError::InvalidDimensions { width, height })?;
        let total = dst_row_bytes
            .checked_mul(height as usize)
            .ok_or(CaptureError::InvalidDimensions { width, height })?;
        let mut bgra = Vec::with_capacity(total);
        let col_offset = (x as usize) * 4;
        for row in y..y_end {
            let start = (row as usize) * src_row_bytes + col_offset;
            let end = start + dst_row_bytes;
            let slice = self.bgra.get(start..end).ok_or(CaptureError::ShortBuffer {
                expected: end,
                actual: self.bgra.len(),
            })?;
            bgra.extend_from_slice(slice);
        }
        Ok(Self {
            width,
            height,
            bgra,
        })
    }

    /// Encode this captured frame as an 8-bit RGBA PNG byte buffer.
    pub fn encode_png(&self) -> Result<Vec<u8>, CaptureError> {
        if self.width == 0 || self.height == 0 {
            return Err(CaptureError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        let rgba = self.to_rgba();
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or(CaptureError::InvalidDimensions {
                width: self.width,
                height: self.height,
            })?;
        if rgba.len() != expected {
            return Err(CaptureError::ShortBuffer {
                expected,
                actual: rgba.len(),
            });
        }
        let mut buf = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut buf, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder
                .write_header()
                .map_err(|e| CaptureError::Backend(format!("PNG header: {e}")))?;
            writer
                .write_image_data(&rgba)
                .map_err(|e| CaptureError::Backend(format!("PNG encode: {e}")))?;
        }
        Ok(buf)
    }
}

/// Unpack a pitched GPU staging surface (`row_pitch >= width * 4`) into tightly
/// packed BGRA8 rows (`width * height * 4` bytes).
pub fn unpack_bgra_rows(
    src: &[u8],
    width: u32,
    height: u32,
    row_pitch: usize,
) -> Result<CapturedFrame, CaptureError> {
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or(CaptureError::InvalidDimensions { width, height })?;
    let total_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or(CaptureError::InvalidDimensions { width, height })?;
    if width == 0 || height == 0 || row_pitch < row_bytes {
        return Err(CaptureError::InvalidDimensions { width, height });
    }
    let min_src = (height as usize - 1)
        .checked_mul(row_pitch)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or(CaptureError::InvalidDimensions { width, height })?;
    if src.len() < min_src {
        return Err(CaptureError::ShortBuffer {
            expected: min_src,
            actual: src.len(),
        });
    }
    let mut bgra = Vec::with_capacity(total_bytes);
    for row in 0..height as usize {
        let start = row * row_pitch;
        bgra.extend_from_slice(&src[start..start + row_bytes]);
    }
    Ok(CapturedFrame {
        width,
        height,
        bgra,
    })
}

/// Capture target: either an `HMONITOR` or an `HWND` handle encoded as `u64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "handle", rename_all = "lowercase")]
pub enum CaptureTarget {
    Monitor(u64),
    Window(u64),
}

/// WGC runtime availability summary for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureCapabilities {
    pub wgc_supported: bool,
    pub d3d11_available: bool,
    pub detail: String,
}

#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("invalid capture dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("staging buffer too short: need {expected} bytes, got {actual}")]
    ShortBuffer { expected: usize, actual: usize },
    #[error("Windows Graphics Capture is not supported on this host: {0}")]
    Unavailable(String),
    #[error("WGC capture failed: {0}")]
    Backend(String),
    #[error("Windows Graphics Capture is only available on Windows")]
    UnsupportedPlatform,
}

/// Pin the process-wide COM / `WinRT` MTA for the process lifetime on Windows.
///
/// `windows-rs` caches `WinRT` activation factories in process-global statics
/// (`FactoryCache`). Keeping the process MTA pinned via `CoIncrementMTAUsage`
/// prevents scoped `RoUninitialize` / `CoUninitialize` calls on worker threads
/// from tearing down the MTA and leaving dangling factory pointers.
#[cfg(windows)]
pub(crate) fn pin_process_mta() -> Result<(), String> {
    win_impl::pin_process_mta()
}

/// Probe whether WGC and D3D11 are available on this machine.
pub fn probe_capabilities() -> CaptureCapabilities {
    #[cfg(windows)]
    {
        win_impl::probe_capabilities()
    }
    #[cfg(not(windows))]
    {
        CaptureCapabilities {
            wgc_supported: false,
            d3d11_available: false,
            detail: "not running on Windows".into(),
        }
    }
}

/// Capture one BGRA frame from a monitor or window using WGC + D3D11.
pub fn capture_single_frame(
    target: CaptureTarget,
    timeout: std::time::Duration,
) -> Result<CapturedFrame, CaptureError> {
    #[cfg(windows)]
    {
        win_impl::capture_single_frame(target, timeout)
    }
    #[cfg(not(windows))]
    {
        let _ = (target, timeout);
        Err(CaptureError::UnsupportedPlatform)
    }
}

/// Resolve the `HMONITOR` covering `bounds` and capture one BGRA frame from it.
pub fn capture_display_rect(
    bounds: ScreenRect,
    timeout: std::time::Duration,
) -> Result<CapturedFrame, CaptureError> {
    #[cfg(windows)]
    {
        win_impl::capture_display_rect(bounds, timeout)
    }
    #[cfg(not(windows))]
    {
        let _ = (bounds, timeout);
        Err(CaptureError::UnsupportedPlatform)
    }
}

/// Validate WGC `frame.ContentSize()` against the backing D3D11 texture size so
/// shrinking windows never expose undefined pixels outside the content bounds.
pub fn clamp_content_size(
    content_width: i32,
    content_height: i32,
    texture_width: u32,
    texture_height: u32,
) -> Result<(u32, u32), CaptureError> {
    if content_width <= 0 || content_height <= 0 || texture_width == 0 || texture_height == 0 {
        return Err(CaptureError::InvalidDimensions {
            width: u32::try_from(content_width).unwrap_or(0),
            height: u32::try_from(content_height).unwrap_or(0),
        });
    }
    let width = u32::try_from(content_width).unwrap_or(0).min(texture_width);
    let height = u32::try_from(content_height)
        .unwrap_or(0)
        .min(texture_height);
    if width == 0 || height == 0 {
        return Err(CaptureError::InvalidDimensions { width, height });
    }
    Ok((width, height))
}

#[cfg(windows)]
mod win_impl {
    use super::{
        CaptureCapabilities, CaptureError, CaptureTarget, CapturedFrame, clamp_content_size,
        unpack_bgra_rows,
    };
    use crate::win::ccd::ScreenRect;
    use std::sync::{OnceLock, mpsc};
    use std::time::Duration;
    use windows::Foundation::TypedEventHandler;
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE};
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
        D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromRect};
    use windows::Win32::System::Com::CoIncrementMTAUsage;
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::Interface as _;

    pub(super) fn pin_process_mta() -> Result<(), String> {
        static PINNED: OnceLock<Result<usize, String>> = OnceLock::new();
        match PINNED.get_or_init(|| {
            // SAFETY: `CoIncrementMTAUsage` increments the process-wide MTA usage
            // count and returns an opaque cookie intentionally held until exit.
            unsafe { CoIncrementMTAUsage() }
                .map(|cookie| cookie.0 as usize)
                .map_err(|err| err.to_string())
        }) {
            Ok(_) => Ok(()),
            Err(err) => Err(err.clone()),
        }
    }

    /// Scoped RAII guard pairing every successful `RoInitialize` (`S_OK` or `S_FALSE`)
    /// with a matching `RoUninitialize` on drop, backed by [`pin_process_mta`].
    struct WinRtGuard {
        should_uninit: bool,
    }

    impl WinRtGuard {
        fn init() -> Result<Self, CaptureError> {
            pin_process_mta()
                .map_err(|err| CaptureError::Backend(format!("CoIncrementMTAUsage: {err}")))?;
            // SAFETY: `RoInitialize` initializes the WinRT apartment for the calling thread.
            match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
                Ok(()) => Ok(Self {
                    should_uninit: true,
                }),
                Err(err) if err.code() == RPC_E_CHANGED_MODE => Ok(Self {
                    should_uninit: false,
                }),
                Err(err) => Err(CaptureError::Backend(format!("RoInitialize: {err}"))),
            }
        }
    }

    impl Drop for WinRtGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Balances the matching successful `RoInitialize` on this thread.
                unsafe {
                    RoUninitialize();
                }
            }
        }
    }

    fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
        let levels = [D3D_FEATURE_LEVEL_11_0];
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut device = None;
            let mut context = None;
            // SAFETY: Standard D3D11 device creation with valid out-pointers.
            let hr = unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&raw mut device),
                    None,
                    Some(&raw mut context),
                )
            };
            if hr.is_ok()
                && let (Some(dev), Some(ctx)) = (device, context)
            {
                return Ok((dev, ctx));
            }
        }
        Err(CaptureError::Unavailable(
            "D3D11CreateDevice failed for both hardware and WARP adapters".into(),
        ))
    }

    pub(super) fn probe_capabilities() -> CaptureCapabilities {
        let _winrt = match WinRtGuard::init() {
            Ok(guard) => guard,
            Err(err) => {
                return CaptureCapabilities {
                    wgc_supported: false,
                    d3d11_available: create_d3d11_device().is_ok(),
                    detail: format!("WinRT unavailable: {err}"),
                };
            }
        };
        let wgc_supported = GraphicsCaptureSession::IsSupported().unwrap_or(false);
        let d3d11_available = create_d3d11_device().is_ok();
        let detail = match (wgc_supported, d3d11_available) {
            (true, true) => "WGC and D3D11 ready".into(),
            (false, true) => {
                "D3D11 ready; GraphicsCaptureSession::IsSupported() returned false".into()
            }
            (true, false) => "WGC supported; D3D11 device creation failed".into(),
            (false, false) => "neither WGC nor D3D11 is available".into(),
        };
        CaptureCapabilities {
            wgc_supported,
            d3d11_available,
            detail,
        }
    }

    fn create_capture_item(target: CaptureTarget) -> Result<GraphicsCaptureItem, CaptureError> {
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| CaptureError::Backend(format!("IGraphicsCaptureItemInterop: {e}")))?;
        match target {
            CaptureTarget::Monitor(raw) => {
                let hmon = HMONITOR(usize::try_from(raw).unwrap_or(0) as *mut std::ffi::c_void);
                // SAFETY: Caller supplies an active `HMONITOR`; WinRT validates the handle.
                unsafe { interop.CreateForMonitor(hmon) }
                    .map_err(|e| CaptureError::Backend(format!("CreateForMonitor: {e}")))
            }
            CaptureTarget::Window(raw) => {
                let hwnd = HWND(usize::try_from(raw).unwrap_or(0) as *mut std::ffi::c_void);
                // SAFETY: Caller supplies an active `HWND`; WinRT validates the handle.
                unsafe { interop.CreateForWindow(hwnd) }
                    .map_err(|e| CaptureError::Backend(format!("CreateForWindow: {e}")))
            }
        }
    }

    pub(super) fn capture_single_frame(
        target: CaptureTarget,
        timeout: Duration,
    ) -> Result<CapturedFrame, CaptureError> {
        let _winrt = WinRtGuard::init()?;
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err(CaptureError::Unavailable(
                "GraphicsCaptureSession::IsSupported() is false".into(),
            ));
        }
        let (d3d_device, d3d_context) = create_d3d11_device()?;
        let dxgi: IDXGIDevice = d3d_device
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast IDXGIDevice: {e}")))?;
        // SAFETY: `dxgi` is a live `IDXGIDevice` owned by `d3d_device`.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.map_err(|e| {
            CaptureError::Backend(format!("CreateDirect3D11DeviceFromDXGIDevice: {e}"))
        })?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| CaptureError::Backend(format!("cast IDirect3DDevice: {e}")))?;

        let item = create_capture_item(target)?;
        let size = item
            .Size()
            .map_err(|e| CaptureError::Backend(format!("item.Size(): {e}")))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(CaptureError::InvalidDimensions {
                width: size.Width.max(0).cast_unsigned(),
                height: size.Height.max(0).cast_unsigned(),
            });
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            1,
            size,
        )
        .map_err(|e| CaptureError::Backend(format!("CreateFreeThreaded: {e}")))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| CaptureError::Backend(format!("CreateCaptureSession: {e}")))?;

        let (tx, rx) = mpsc::sync_channel(1);
        let token = pool
            .FrameArrived(&TypedEventHandler::<Direct3D11CaptureFramePool, _>::new(
                move |pool_ref, _| {
                    if let Some(p) = pool_ref.as_ref()
                        && let Ok(frame) = p.TryGetNextFrame()
                    {
                        tx.try_send(frame).ok();
                    }
                    Ok(())
                },
            ))
            .map_err(|e| CaptureError::Backend(format!("FrameArrived: {e}")))?;

        session
            .StartCapture()
            .map_err(|e| CaptureError::Backend(format!("StartCapture: {e}")))?;

        let received = rx.recv_timeout(timeout);
        pool.RemoveFrameArrived(token).ok();
        session.Close().ok();
        pool.Close().ok();

        let frame = received.map_err(|_| {
            CaptureError::Backend(format!(
                "timed out after {} ms waiting for WGC frame",
                timeout.as_millis()
            ))
        })?;
        readback_frame_surface(&d3d_device, &d3d_context, &frame)
    }

    fn readback_frame_surface(
        d3d_device: &ID3D11Device,
        d3d_context: &ID3D11DeviceContext,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<CapturedFrame, CaptureError> {
        let content_size = frame
            .ContentSize()
            .map_err(|e| CaptureError::Backend(format!("frame.ContentSize(): {e}")))?;
        let surface = frame
            .Surface()
            .map_err(|e| CaptureError::Backend(format!("frame.Surface(): {e}")))?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
            CaptureError::Backend(format!("cast IDirect3DDxgiInterfaceAccess: {e}"))
        })?;
        // SAFETY: WGC frame surfaces back an `ID3D11Texture2D`.
        let src_tex: ID3D11Texture2D = unsafe { access.GetInterface() }
            .map_err(|e| CaptureError::Backend(format!("GetInterface<ID3D11Texture2D>: {e}")))?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Writes texture metadata into `desc`.
        unsafe { src_tex.GetDesc(&raw mut desc) };
        let (copy_w, copy_h) = clamp_content_size(
            content_size.Width,
            content_size.Height,
            desc.Width,
            desc.Height,
        )?;
        desc.Width = copy_w;
        desc.Height = copy_h;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0.cast_unsigned();
        desc.MiscFlags = 0;

        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: Creating a CPU-readable staging copy sized to `frame.ContentSize()`.
        unsafe { d3d_device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging)) }
            .map_err(|e| CaptureError::Backend(format!("CreateTexture2D(staging): {e}")))?;
        let staging =
            staging.ok_or_else(|| CaptureError::Backend("null staging texture".into()))?;

        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: copy_w,
            bottom: copy_h,
            back: 1,
        };
        // SAFETY: `region` is clamped to both `frame.ContentSize()` and `src_tex` bounds.
        unsafe {
            d3d_context.CopySubresourceRegion(
                &staging,
                0,
                0,
                0,
                0,
                &src_tex,
                0,
                Some(&raw const region),
            );
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: Mapping staging texture for synchronous CPU read; unmapped immediately below.
        unsafe { d3d_context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }
            .map_err(|e| CaptureError::Backend(format!("Map(staging): {e}")))?;

        let row_pitch = mapped.RowPitch as usize;
        let total = row_pitch.saturating_mul(copy_h as usize);
        let unpacked = if mapped.pData.is_null() {
            Err(CaptureError::Backend("Map returned null pData".into()))
        } else {
            // SAFETY: `pData` is readable for `RowPitch * copy_h` bytes until `Unmap`.
            let slice = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), total) };
            unpack_bgra_rows(slice, copy_w, copy_h, row_pitch)
        };
        // SAFETY: Pairs with the successful `Map` call above.
        unsafe {
            d3d_context.Unmap(&staging, 0);
        }
        unpacked
    }

    pub(super) fn capture_display_rect(
        bounds: ScreenRect,
        timeout: Duration,
    ) -> Result<CapturedFrame, CaptureError> {
        let rect = RECT {
            left: bounds.x,
            top: bounds.y,
            right: bounds.right(),
            bottom: bounds.bottom(),
        };
        // SAFETY: `rect` is a valid stack `RECT` describing the display desktop coordinates.
        let hmon = unsafe { MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONULL) };
        if hmon.0.is_null() {
            return Err(CaptureError::Backend(format!(
                "no HMONITOR matches display bounds ({}, {}, {}x{})",
                bounds.x, bounds.y, bounds.width, bounds.height
            )));
        }
        capture_single_frame(CaptureTarget::Monitor(hmon.0 as usize as u64), timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_bgra_strips_gpu_row_padding_and_converts_to_rgba() {
        // 2x2 image with row_pitch = 12 (8 bytes pixels + 4 bytes padding per row).
        let pitched = [
            // Row 0: (B=1, G=2, R=3, A=255), (B=4, G=5, R=6, A=255), pad(4)
            1, 2, 3, 255, 4, 5, 6, 255, 0xEE, 0xEE, 0xEE, 0xEE,
            // Row 1: (B=7, G=8, R=9, A=128), (B=10, G=11, R=12, A=64), pad(4)
            7, 8, 9, 128, 10, 11, 12, 64, 0xDD, 0xDD, 0xDD, 0xDD,
        ];
        let frame = unpack_bgra_rows(&pitched, 2, 2, 12).unwrap();
        assert_eq!(frame.width, 2);
        assert_eq!(frame.height, 2);
        assert_eq!(
            frame.bgra,
            vec![1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 128, 10, 11, 12, 64]
        );
        assert_eq!(
            frame.to_rgba(),
            vec![3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 128, 12, 11, 10, 64]
        );
    }

    #[test]
    fn unpack_bgra_rejects_short_or_zero_buffers() {
        assert!(matches!(
            unpack_bgra_rows(&[], 0, 2, 8),
            Err(CaptureError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            unpack_bgra_rows(&[0; 8], 2, 2, 8),
            Err(CaptureError::ShortBuffer { .. })
        ));
    }

    #[test]
    fn clamp_content_size_crops_shrunk_windows_and_rejects_empty() {
        assert_eq!(clamp_content_size(800, 600, 1024, 768).unwrap(), (800, 600));
        assert_eq!(
            clamp_content_size(1200, 900, 1024, 768).unwrap(),
            (1024, 768)
        );
        assert!(matches!(
            clamp_content_size(0, 600, 1024, 768),
            Err(CaptureError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            clamp_content_size(-10, 600, 1024, 768),
            Err(CaptureError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn crop_and_encode_png_produce_valid_image() {
        let frame = CapturedFrame {
            width: 3,
            height: 2,
            bgra: vec![
                10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 11, 21, 31, 255, 41, 51, 61,
                255, 71, 81, 91, 255,
            ],
        };
        let cropped = frame.crop(1, 0, 2, 2).unwrap();
        assert_eq!(cropped.width, 2);
        assert_eq!(cropped.height, 2);
        assert_eq!(
            cropped.bgra,
            vec![
                40, 50, 60, 255, 70, 80, 90, 255, 41, 51, 61, 255, 71, 81, 91, 255
            ]
        );
        assert!(frame.crop(2, 0, 2, 1).is_err());

        let png_bytes = cropped.encode_png().unwrap();
        assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n']));
    }

    #[cfg(windows)]
    #[test]
    fn probe_capabilities_runs_cleanly_on_windows_runner() {
        let caps = probe_capabilities();
        assert!(!caps.detail.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn probe_capabilities_survives_repeated_cross_thread_calls() {
        let first = std::thread::spawn(probe_capabilities).join().unwrap();
        let second = std::thread::spawn(probe_capabilities).join().unwrap();
        assert!(!first.detail.is_empty());
        assert!(!second.detail.is_empty());
    }
}
