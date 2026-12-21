//! `SudoVDA` Indirect Display Driver (IDD) IOCTL client.
//!
//! ABI matches `SudoMaker/SudoVDA/Common/Include/sudovda-ioctl.h` (protocol v0.2.1):
//! device interface GUID `{e5bcc234-1e0c-418a-a0d4-ef8b7501414d}` and `CTL_CODE`
//! buffered IOCTLs under `FILE_DEVICE_UNKNOWN` (`0x0000_0022`).
//!
//! Unlike the C++ reference helper in Apollo, handles are opened synchronously
//! (without `FILE_FLAG_OVERLAPPED`) because `DeviceIoControl` is invoked with a
//! null `OVERLAPPED` pointer, and all `HDEVINFO` / `HANDLE` resources are owned
//! by RAII drop guards.

use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;

/// Hardware ID reported by `SudoVDA`'s INF (`root\sudomaker\sudovda`).
pub const HARDWARE_ID: &str = r"root\sudomaker\sudovda";

/// Build a Windows `CTL_CODE(device_type, function, method, access)` value.
pub const fn ctl_code(device_type: u32, function: u32, method: u32, access: u32) -> u32 {
    (device_type << 16) | (access << 14) | (function << 2) | method
}

const FILE_DEVICE_UNKNOWN: u32 = 0x0000_0022;
const METHOD_BUFFERED: u32 = 0;
const FILE_ANY_ACCESS: u32 = 0;

pub const IOCTL_ADD_VIRTUAL_DISPLAY: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x800, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_REMOVE_VIRTUAL_DISPLAY: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x801, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_SET_RENDER_ADAPTER: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x802, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_GET_WATCHDOG: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x803, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_DRIVER_PING: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x888, METHOD_BUFFERED, FILE_ANY_ACCESS);
pub const IOCTL_GET_PROTOCOL_VERSION: u32 =
    ctl_code(FILE_DEVICE_UNKNOWN, 0x8FF, METHOD_BUFFERED, FILE_ANY_ACCESS);

/// Windows `GUID` ABI (`16` bytes, 4-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WinGuid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl WinGuid {
    pub const fn from_uuid_bytes(bytes: [u8; 16]) -> Self {
        Self {
            data1: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            data2: u16::from_be_bytes([bytes[4], bytes[5]]),
            data3: u16::from_be_bytes([bytes[6], bytes[7]]),
            data4: [
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ],
        }
    }

    /// Generate a fresh v4 monitor GUID for a new Agent Display.
    pub fn random_v4() -> Self {
        Self::from_uuid_bytes(*uuid::Uuid::new_v4().as_bytes())
    }
}

/// `{4d36e968-e325-11ce-bfc1-08002be10318}` (`GUID_DEVCLASS_DISPLAY`).
pub const CLASS_GUID: WinGuid = WinGuid {
    data1: 0x4d36_e968,
    data2: 0xe325,
    data3: 0x11ce,
    data4: [0xbf, 0xc1, 0x08, 0x00, 0x2b, 0xe1, 0x03, 0x18],
};

/// `{e5bcc234-1e0c-418a-a0d4-ef8b7501414d}` (`SUVDA_INTERFACE_GUID`).
pub const INTERFACE_GUID: WinGuid = WinGuid {
    data1: 0xe5bc_c234,
    data2: 0x1e0c,
    data3: 0x418a,
    data4: [0xa0, 0xd4, 0xef, 0x8b, 0x75, 0x01, 0x41, 0x4d],
};

/// Windows `LUID` ABI (`8` bytes, 4-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AdapterLuid {
    pub low_part: u32,
    pub high_part: i32,
}

/// Wire protocol version header (`4` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolVersion {
    pub major: u8,
    pub minor: u8,
    pub incremental: u8,
    pub test_build: u8,
}

/// Minimum `SudoVDA` protocol version spoken by this client (`0.2.1`).
pub const EXPECTED_PROTOCOL: ProtocolVersion = ProtocolVersion {
    major: 0,
    minor: 2,
    incremental: 1,
    test_build: 1,
};

impl ProtocolVersion {
    /// Mirror `SudoVDA`'s `isProtocolCompatible`: same major, driver minor >= client minor.
    pub const fn is_compatible_with(self, driver: Self) -> bool {
        self.major == driver.major && driver.minor >= self.minor
    }
}

/// `VIRTUAL_DISPLAY_ADD_PARAMS` (`56` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplayAddParams {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
    pub monitor_guid: WinGuid,
    pub device_name: [u8; 14],
    pub serial_number: [u8; 14],
}

impl VirtualDisplayAddParams {
    pub fn new(
        width: u32,
        height: u32,
        refresh_rate: u32,
        monitor_guid: WinGuid,
        device_name: &str,
        serial_number: &str,
    ) -> Self {
        Self {
            width,
            height,
            refresh_rate,
            monitor_guid,
            device_name: encode_fixed_ascii_14(device_name),
            serial_number: encode_fixed_ascii_14(serial_number),
        }
    }
}

/// `VIRTUAL_DISPLAY_ADD_OUT` (`12` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayAddOut {
    pub adapter_luid: AdapterLuid,
    pub target_id: u32,
}

/// `VIRTUAL_DISPLAY_REMOVE_PARAMS` (`16` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplayRemoveParams {
    pub monitor_guid: WinGuid,
}

/// `VIRTUAL_DISPLAY_SET_RENDER_ADAPTER_PARAMS` (`8` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplaySetRenderAdapterParams {
    pub adapter_luid: AdapterLuid,
}

/// `VIRTUAL_DISPLAY_GET_WATCHDOG_OUT` (`8` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualDisplayWatchdog {
    pub timeout: u32,
    pub countdown: u32,
}

/// `VIRTUAL_DISPLAY_GET_PROTOCOL_VERSION_OUT` (`4` bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplayProtocolVersionOut {
    pub version: ProtocolVersion,
}

/// Encode up to 13 printable ASCII bytes followed by a mandatory NUL byte.
pub fn encode_fixed_ascii_14(text: &str) -> [u8; 14] {
    let mut out = [0u8; 14];
    let mut written = 0usize;
    for byte in text.bytes() {
        if written == 13 {
            break;
        }
        if byte.is_ascii_graphic() || byte == b' ' {
            out[written] = byte;
            written += 1;
        }
    }
    out
}

/// Errors returned while opening or driving `SudoVDA`.
#[derive(Debug, Error)]
pub enum SudoVdaError {
    #[error("SudoVDA virtual display driver is not installed or enabled on this system")]
    DriverUnavailable,
    #[error("SudoVDA driver protocol {driver:?} is incompatible with client {expected:?}")]
    IncompatibleProtocol {
        expected: ProtocolVersion,
        driver: ProtocolVersion,
    },
    #[error("SudoVDA IOCTL returned {actual} bytes, expected {expected}")]
    ShortIoctlOutput { expected: usize, actual: u32 },
    #[error("SudoVDA IOCTL failed: {0}")]
    Io(#[from] io::Error),
    #[error("SudoVDA is only available on Windows")]
    UnsupportedPlatform,
}

/// Live handle to the `SudoVDA` virtual display driver.
#[cfg(windows)]
pub struct SudoVdaDevice {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
// SAFETY: A Win32 device handle opened for synchronous IOCTLs can be sent across
// threads; external synchronization (e.g. a Mutex) serializes calls when shared.
unsafe impl Send for SudoVdaDevice {}

#[cfg(windows)]
impl Drop for SudoVdaDevice {
    fn drop(&mut self) {
        if !self.handle.is_null()
            && self.handle != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
        {
            // SAFETY: `self.handle` was returned by `CreateFileW` and owned exclusively here.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(windows)]
impl SudoVdaDevice {
    /// Open the first present `SudoVDA` device interface and verify protocol compatibility.
    pub fn open() -> Result<Self, SudoVdaError> {
        let handle = win_impl::open_interface(&INTERFACE_GUID)?;
        let device = Self { handle };
        let version = device.protocol_version()?;
        if !EXPECTED_PROTOCOL.is_compatible_with(version) {
            return Err(SudoVdaError::IncompatibleProtocol {
                expected: EXPECTED_PROTOCOL,
                driver: version,
            });
        }
        Ok(device)
    }

    pub fn protocol_version(&self) -> Result<ProtocolVersion, SudoVdaError> {
        let mut out = VirtualDisplayProtocolVersionOut {
            version: ProtocolVersion {
                major: 0,
                minor: 0,
                incremental: 0,
                test_build: 0,
            },
        };
        win_impl::ioctl::<(), _>(
            self.handle,
            IOCTL_GET_PROTOCOL_VERSION,
            None,
            Some(&mut out),
        )?;
        Ok(out.version)
    }

    pub fn watchdog(&self) -> Result<VirtualDisplayWatchdog, SudoVdaError> {
        let mut out = VirtualDisplayWatchdog::default();
        win_impl::ioctl::<(), _>(self.handle, IOCTL_GET_WATCHDOG, None, Some(&mut out))?;
        Ok(out)
    }

    pub fn ping(&self) -> Result<(), SudoVdaError> {
        win_impl::ioctl::<(), ()>(self.handle, IOCTL_DRIVER_PING, None, None)?;
        Ok(())
    }

    pub fn add_display(
        &self,
        params: &VirtualDisplayAddParams,
    ) -> Result<VirtualDisplayAddOut, SudoVdaError> {
        let mut out = VirtualDisplayAddOut::default();
        win_impl::ioctl(
            self.handle,
            IOCTL_ADD_VIRTUAL_DISPLAY,
            Some(params),
            Some(&mut out),
        )?;
        Ok(out)
    }

    pub fn remove_display(&self, monitor_guid: WinGuid) -> Result<(), SudoVdaError> {
        let params = VirtualDisplayRemoveParams { monitor_guid };
        win_impl::ioctl::<_, ()>(
            self.handle,
            IOCTL_REMOVE_VIRTUAL_DISPLAY,
            Some(&params),
            None,
        )?;
        Ok(())
    }

    pub fn set_render_adapter(&self, adapter_luid: AdapterLuid) -> Result<(), SudoVdaError> {
        let params = VirtualDisplaySetRenderAdapterParams { adapter_luid };
        win_impl::ioctl::<_, ()>(self.handle, IOCTL_SET_RENDER_ADAPTER, Some(&params), None)?;
        Ok(())
    }
}

/// Probe whether `SudoVDA` is reachable on this host and return its protocol version.
pub fn probe_driver() -> Result<ProtocolVersion, SudoVdaError> {
    #[cfg(windows)]
    {
        let device = SudoVdaDevice::open()?;
        device.protocol_version()
    }
    #[cfg(not(windows))]
    {
        Err(SudoVdaError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{SudoVdaError, WinGuid};
    use std::io;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::core::GUID;

    struct DevInfoGuard(HDEVINFO);

    impl Drop for DevInfoGuard {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != -1 {
                // SAFETY: `self.0` was returned by `SetupDiGetClassDevsW`.
                unsafe {
                    SetupDiDestroyDeviceInfoList(self.0);
                }
            }
        }
    }

    fn to_sys_guid(g: &WinGuid) -> GUID {
        GUID {
            data1: g.data1,
            data2: g.data2,
            data3: g.data3,
            data4: g.data4,
        }
    }

    pub(super) fn open_interface(interface_guid: &WinGuid) -> Result<HANDLE, SudoVdaError> {
        let sys_guid = to_sys_guid(interface_guid);
        // SAFETY: `sys_guid` is valid for the call; returned `HDEVINFO` is owned by `DevInfoGuard`.
        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                &raw const sys_guid,
                null(),
                null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if dev_info == 0 || dev_info == -1 {
            return Err(SudoVdaError::DriverUnavailable);
        }
        let _guard = DevInfoGuard(dev_info);

        let mut index = 0u32;
        loop {
            let mut iface = SP_DEVICE_INTERFACE_DATA {
                cbSize: u32::try_from(size_of::<SP_DEVICE_INTERFACE_DATA>()).unwrap_or(0),
                InterfaceClassGuid: GUID::from_u128(0),
                Flags: 0,
                Reserved: 0,
            };
            // SAFETY: `dev_info` is live and `iface.cbSize` is initialized.
            let enumerated = unsafe {
                SetupDiEnumDeviceInterfaces(
                    dev_info,
                    null(),
                    &raw const sys_guid,
                    index,
                    &raw mut iface,
                )
            };
            if enumerated == 0 {
                break;
            }
            index = index.saturating_add(1);

            let mut required = 0u32;
            // SAFETY: Querying required buffer size with null output pointer.
            unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &raw const iface,
                    null_mut(),
                    0,
                    &raw mut required,
                    null_mut(),
                );
            }
            let last = io::Error::last_os_error();
            if required == 0 || last.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed())
            {
                continue;
            }

            let words = (required as usize).div_ceil(size_of::<u32>());
            let mut buffer = vec![0u32; words];
            let detail = buffer
                .as_mut_ptr()
                .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            // SAFETY: `buffer` is 4-byte aligned and at least `required` bytes long;
            // `SP_DEVICE_INTERFACE_DETAIL_DATA_W::cbSize` is the struct's fixed size (8 on x64).
            unsafe {
                (*detail).cbSize =
                    u32::try_from(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>()).unwrap_or(0);
            }
            // SAFETY: `detail` points to a valid `required`-byte buffer.
            let ok = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &raw const iface,
                    detail,
                    required,
                    &raw mut required,
                    null_mut(),
                )
            };
            if ok == 0 {
                continue;
            }

            // SAFETY: `SetupDiGetDeviceInterfaceDetailW` populates `DevicePath` with a NUL-terminated UTF-16 path.
            let path_ptr = unsafe { std::ptr::addr_of!((*detail).DevicePath).cast::<u16>() };
            // SAFETY: Synchronous open (`FILE_FLAG_OVERLAPPED` intentionally omitted for sync `DeviceIoControl`).
            let handle = unsafe {
                CreateFileW(
                    path_ptr,
                    GENERIC_READ | GENERIC_WRITE,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH,
                    null_mut(),
                )
            };
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                return Ok(handle);
            }
        }
        Err(SudoVdaError::DriverUnavailable)
    }

    pub(super) fn ioctl<In, Out>(
        handle: HANDLE,
        code: u32,
        input: Option<&In>,
        output: Option<&mut Out>,
    ) -> Result<u32, SudoVdaError> {
        let (in_ptr, in_len) = match input {
            Some(v) => (
                std::ptr::from_ref(v).cast(),
                u32::try_from(size_of::<In>()).unwrap_or(0),
            ),
            None => (null(), 0),
        };
        let (out_ptr, out_len) = match output {
            Some(v) => (
                std::ptr::from_mut(v).cast(),
                u32::try_from(size_of::<Out>()).unwrap_or(0),
            ),
            None => (null_mut(), 0),
        };
        let mut returned = 0u32;
        // SAFETY: `handle` is open for synchronous IOCTLs; `in_ptr` and `out_ptr` match `in_len` and `out_len`.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                code,
                in_ptr,
                in_len,
                out_ptr,
                out_len,
                &raw mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(SudoVdaError::Io(io::Error::last_os_error()));
        }
        if out_len > 0 && returned != out_len {
            return Err(SudoVdaError::ShortIoctlOutput {
                expected: out_len as usize,
                actual: returned,
            });
        }
        Ok(returned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_codes_match_sudovda_header() {
        assert_eq!(IOCTL_ADD_VIRTUAL_DISPLAY, 0x0022_2000);
        assert_eq!(IOCTL_REMOVE_VIRTUAL_DISPLAY, 0x0022_2004);
        assert_eq!(IOCTL_SET_RENDER_ADAPTER, 0x0022_2008);
        assert_eq!(IOCTL_GET_WATCHDOG, 0x0022_200C);
        assert_eq!(IOCTL_DRIVER_PING, 0x0022_2220);
        assert_eq!(IOCTL_GET_PROTOCOL_VERSION, 0x0022_23FC);
    }

    #[test]
    fn abi_struct_sizes_match_c_layout() {
        assert_eq!(size_of::<WinGuid>(), 16);
        assert_eq!(size_of::<AdapterLuid>(), 8);
        assert_eq!(size_of::<ProtocolVersion>(), 4);
        assert_eq!(size_of::<VirtualDisplayAddParams>(), 56);
        assert_eq!(size_of::<VirtualDisplayAddOut>(), 12);
        assert_eq!(size_of::<VirtualDisplayRemoveParams>(), 16);
        assert_eq!(size_of::<VirtualDisplaySetRenderAdapterParams>(), 8);
        assert_eq!(size_of::<VirtualDisplayWatchdog>(), 8);
        assert_eq!(size_of::<VirtualDisplayProtocolVersionOut>(), 4);
    }

    #[test]
    fn fixed_ascii_buffer_truncates_and_nul_terminates() {
        let short = encode_fixed_ascii_14("AgentScreen");
        assert_eq!(&short[..11], b"AgentScreen");
        assert_eq!(short[11], 0);
        assert_eq!(short[13], 0);

        let long = encode_fixed_ascii_14("AgentScreenVirtualDisplay99");
        assert_eq!(&long[..13], b"AgentScreenVi");
        assert_eq!(long[13], 0);
    }

    #[test]
    fn protocol_compatibility_matches_sudovda_rules() {
        let v021 = EXPECTED_PROTOCOL;
        assert!(v021.is_compatible_with(ProtocolVersion {
            major: 0,
            minor: 2,
            incremental: 0,
            test_build: 0,
        }));
        assert!(v021.is_compatible_with(ProtocolVersion {
            major: 0,
            minor: 3,
            incremental: 0,
            test_build: 0,
        }));
        assert!(!v021.is_compatible_with(ProtocolVersion {
            major: 0,
            minor: 1,
            incremental: 9,
            test_build: 0,
        }));
        assert!(!v021.is_compatible_with(ProtocolVersion {
            major: 1,
            minor: 2,
            incremental: 1,
            test_build: 0,
        }));
    }

    #[cfg(windows)]
    #[test]
    fn probe_reports_driver_unavailable_cleanly_when_sudovda_absent() {
        // Standard CI runners do not install SudoVDA; probing must return
        // a clean typed error and never crash or leak handles.
        let res = probe_driver();
        assert!(
            matches!(res, Ok(_) | Err(SudoVdaError::DriverUnavailable)),
            "unexpected probe result: {res:?}"
        );
    }
}
