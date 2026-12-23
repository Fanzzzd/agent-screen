//! Linux OS bridge: headless Wayland compositor (Sway), isolated D-Bus & AT-SPI2,
//! SHM screen capture, virtual pointer/keyboard input, and isolated app launching.
//!
//! Pure protocol/format submodules (`sway_ipc`, `keymap`, `atspi_format`, `launcher`)
//! compile on all targets so workspace checks pass on macOS as well as Linux.

#[cfg(any(target_os = "linux", test))]
pub(crate) mod atspi_format;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod keymap;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod sway_ipc;

#[cfg(target_os = "linux")]
pub(crate) mod activation;
#[cfg(target_os = "linux")]
pub(crate) mod atspi;
#[cfg(target_os = "linux")]
pub(crate) mod capture;
#[cfg(target_os = "linux")]
pub(crate) mod clipboard;
#[cfg(target_os = "linux")]
pub(crate) mod compositor;
#[cfg(target_os = "linux")]
pub(crate) mod dbus;
#[cfg(target_os = "linux")]
pub(crate) mod elements;
#[cfg(any(target_os = "linux", test))]
pub(crate) mod launcher;
#[cfg(target_os = "linux")]
pub(crate) mod notify;
#[cfg(target_os = "linux")]
pub(crate) mod tray;

#[cfg(target_os = "linux")]
pub(crate) mod input;
#[cfg(target_os = "linux")]
pub(crate) mod sway_query;
#[cfg(target_os = "linux")]
pub(crate) mod wayland_io;

#[cfg(target_os = "linux")]
use std::path::PathBuf;

/// Environment paths that isolate one Agent Display from the user's host desktop.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(crate) struct DisplayEnv {
    pub runtime_dir: PathBuf,
    pub wayland_display: String,
    pub wayland_socket: PathBuf,
    pub sway_socket: PathBuf,
    pub dbus_address: String,
    pub atspi_address: String,
    pub x11_display: Option<String>,
}

/// One captured RGB frame from a headless Agent Display.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(crate) struct RawFrame {
    pub width: u32,
    pub height: u32,
    /// Packed 24-bit RGB pixels (`width * height * 3` bytes).
    pub rgb: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl RawFrame {
    /// Convert packed RGB8 pixels into opaque BGRA8 pixels for GPUI `ImageFrame::from_bgra`.
    pub(crate) fn to_bgra(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity((self.width as usize) * (self.height as usize) * 4);
        for &[r, g, b] in self.rgb.as_chunks::<3>().0 {
            out.extend_from_slice(&[b, g, r, 0xff]);
        }
        out
    }

    /// Return `true` when two frames have identical dimensions and RGB pixel payloads.
    pub(crate) fn same_pixels(&self, other: &Self) -> bool {
        self.width == other.width && self.height == other.height && self.rgb == other.rgb
    }
}

/// Encoded image ready to return over the control socket.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub(crate) struct EncodedImage {
    pub width: u32,
    pub height: u32,
    pub mime_type: &'static str,
    pub data_base64: String,
}

/// Stable identifier for an accessible node inside one display's private AT-SPI2 bus.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AtspiRef {
    pub bus_name: String,
    pub path: String,
}
