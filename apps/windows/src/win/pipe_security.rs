//! Current-user-only Windows security descriptor for the Named Pipe control server,
//! plus peer process-ID queries (`GetNamedPipeClientProcessId` / `GetNamedPipeServerProcessId`).
//!
//! Restricting the pipe's DACL to `D:P(A;;GA;;;<current-user-sid>)` mirrors the
//! Unix socket's `0700`/`0600` boundary: other local accounts cannot open the
//! control pipe even when they know its name.

use std::io;

/// Format a protected SDDL DACL granting Generic All exclusively to `sid`.
///
/// Rejects malformed SIDs so no SDDL syntax can ever be injected.
pub fn sddl_for_user_sid(sid: &str) -> Option<String> {
    if !is_valid_sid(sid) {
        return None;
    }
    Some(format!("D:P(A;;GA;;;{sid})"))
}

fn is_valid_sid(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-") else {
        return false;
    };
    let mut parts = rest.split('-');
    let Some(authority) = parts.next() else {
        return false;
    };
    if authority.is_empty() || !authority.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut sub_count = 0usize;
    for part in parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        sub_count += 1;
    }
    sub_count >= 1
}

/// Owned Windows `SECURITY_DESCRIPTOR` backed by `LocalAlloc` (`LocalFree` on drop).
#[cfg(windows)]
pub struct OwnedSecurityDescriptor {
    raw: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
}

#[cfg(windows)]
// SAFETY: A self-relative `SECURITY_DESCRIPTOR` allocated by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is immutable after creation
// and safe to pass across threads until `LocalFree`.
unsafe impl Send for OwnedSecurityDescriptor {}
#[cfg(windows)]
// SAFETY: Same as `Send` — read-only descriptor bytes.
unsafe impl Sync for OwnedSecurityDescriptor {}

#[cfg(windows)]
impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: `self.raw` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.raw);
            }
        }
    }
}

#[cfg(windows)]
impl OwnedSecurityDescriptor {
    /// Build a `SECURITY_DESCRIPTOR` allowing only the current process token's user SID.
    pub fn current_user_only() -> io::Result<Self> {
        let sid = current_user_sid_string()?;
        let sddl = sddl_for_user_sid(&sid).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected Windows user SID format: {sid}"),
            )
        })?;
        Self::from_sddl(&sddl)
    }

    /// Parse an SDDL string into an owned `SECURITY_DESCRIPTOR`.
    pub fn from_sddl(sddl: &str) -> io::Result<Self> {
        use std::ptr::null_mut;
        use windows_sys::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };

        let wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        let mut raw = null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16; `raw` receives a `LocalAlloc`'d descriptor.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &raw mut raw,
                null_mut(),
            )
        };
        if ok == 0 || raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { raw })
    }

    /// Build a `SECURITY_ATTRIBUTES` pointing into this descriptor (non-inheritable).
    pub fn security_attributes(&self) -> windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
        windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: u32::try_from(size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>())
                .unwrap_or(0),
            lpSecurityDescriptor: self.raw,
            bInheritHandle: 0,
        }
    }
}

/// Return the current process token user's string SID (`S-1-5-21-...`).
#[cfg(windows)]
pub fn current_user_sid_string() -> io::Result<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `OpenProcessToken`.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    let mut token: HANDLE = null_mut();
    // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for this process.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let _token_guard = HandleGuard(token);

    let mut needed = 0u32;
    // SAFETY: First call queries required buffer size with null output pointer.
    let first = unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &raw mut needed) };
    if first != 0 || needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let last = io::Error::last_os_error();
    if last.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER.cast_signed()) {
        return Err(last);
    }

    let mut buffer = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buffer` is 8-byte aligned and at least `needed` bytes long.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `GetTokenInformation(TokenUser)` initializes a `TOKEN_USER` header at offset 0.
    let sid_ptr = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut wide_sid: *mut u16 = null_mut();
    // SAFETY: `sid_ptr` points into `buffer` which stays alive across the call.
    let ok = unsafe { ConvertSidToStringSidW(sid_ptr, &raw mut wide_sid) };
    if ok == 0 || wide_sid.is_null() {
        return Err(io::Error::last_os_error());
    }

    let result = {
        let mut len = 0usize;
        // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
        unsafe {
            while *wide_sid.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(wide_sid, len);
            String::from_utf16_lossy(slice)
        }
    };
    // SAFETY: `wide_sid` was allocated by `ConvertSidToStringSidW` and freed with `LocalFree`.
    unsafe {
        LocalFree(wide_sid.cast());
    }
    Ok(result)
}

/// Query the client process ID connected to a Windows Named Pipe server handle.
#[cfg(windows)]
pub fn client_process_id(handle: std::os::windows::io::BorrowedHandle<'_>) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle as _;

    let mut pid = 0u32;
    // SAFETY: `handle` is a live borrowed server-side named pipe handle and `pid` is writable.
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId(
            handle.as_raw_handle(),
            &raw mut pid,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Query the server process ID hosting a Windows Named Pipe client handle.
#[cfg(windows)]
pub fn server_process_id(handle: std::os::windows::io::BorrowedHandle<'_>) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle as _;

    let mut pid = 0u32;
    // SAFETY: `handle` is a live borrowed client-side named pipe handle and `pid` is writable.
    let ok = unsafe {
        windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(
            handle.as_raw_handle(),
            &raw mut pid,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

#[cfg(not(windows))]
pub fn sddl_unavailable_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Windows security descriptors are only available on Windows",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sddl_formats_valid_user_sids_and_rejects_injection() {
        assert_eq!(
            sddl_for_user_sid("S-1-5-21-3623811015-3361044348-30300820-1013").as_deref(),
            Some("D:P(A;;GA;;;S-1-5-21-3623811015-3361044348-30300820-1013)")
        );
        assert_eq!(
            sddl_for_user_sid("S-1-5-18").as_deref(),
            Some("D:P(A;;GA;;;S-1-5-18)")
        );
        for bad in [
            "",
            "S-1-5",
            "S-2-5-18",
            "S-1-5-18)(A;;GA;;;WD",
            "WD",
            "S-1-5-abc",
        ] {
            assert_eq!(sddl_for_user_sid(bad), None, "should reject {bad:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn current_user_descriptor_builds_on_windows() {
        let sid = current_user_sid_string().expect("current user SID");
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");
        let desc = OwnedSecurityDescriptor::current_user_only().expect("security descriptor");
        let sa = desc.security_attributes();
        assert!(!sa.lpSecurityDescriptor.is_null());
        assert_eq!(sa.bInheritHandle, 0);
    }
}
