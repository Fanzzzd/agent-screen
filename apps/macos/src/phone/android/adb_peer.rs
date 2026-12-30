//! Verifying the macOS process identity of a local ADB daemon TCP peer.
//!
//! Uses macOS `libproc` (`proc_listallpids`, `proc_pidinfo`, `proc_pidfdinfo`)
//! to map a connected loopback TCP 4-tuple to its owning `(pid, start_time)`.
//! This proves an upstream proxy connection reached the exact daemon process
//! that answered our `host:track-devices` anchor, even if a replacement daemon
//! binds the port while the old tracker socket is still open.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

// Frozen macOS `sys/proc_info.h` ABI constants (LP64 arm64 & x86_64).
const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
const SOCKET_FDINFO_SIZE: usize = 792;
const SOCKINFO_TCP: i32 = 2;
const TSI_S_ESTABLISHED: i32 = 4;
const INI_IPV4: u8 = 1;
const INI_IPV6: u8 = 2;

const OFF_SOI_KIND: usize = 256;
const OFF_INI_FPORT: usize = 264;
const OFF_INI_LPORT: usize = 268;
const OFF_INI_VFLAG: usize = 288;
const OFF_INI_FADDR_V6: usize = 296;
const OFF_INI_FADDR_V4: usize = 308;
const OFF_INI_LADDR_V6: usize = 312;
const OFF_INI_LADDR_V4: usize = 324;
const OFF_TCPSI_STATE: usize = 344;

/// Unique identity of a local macOS process across PID reuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DaemonProcessId {
    pub(super) pid: i32,
    start_sec: u64,
    start_usec: u64,
}

#[repr(C, align(8))]
struct SocketFdInfoBuf([u8; SOCKET_FDINFO_SIZE]);

/// Read `(pid, start_sec, start_usec)` for `pid`, or `None` if it is no longer
/// running or inaccessible.
pub(super) fn process_identity(pid: i32) -> Option<DaemonProcessId> {
    if pid <= 0 {
        return None;
    }
    let mut info: libc::proc_bsdinfo = unsafe {
        // SAFETY: `proc_bsdinfo` is a plain C struct; zero-initialization is valid.
        std::mem::zeroed()
    };
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
    let read = unsafe {
        // SAFETY: `info` is valid and aligned for `size` bytes of `PROC_PIDTBSDINFO`.
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    if read != size {
        return None;
    }
    Some(DaemonProcessId {
        pid,
        start_sec: info.pbi_start_tvsec,
        start_usec: info.pbi_start_tvusec,
    })
}

/// Identify the local process that accepted `stream`, retrying briefly while
/// the server drains its kernel accept queue.
pub(super) fn identify_stream_peer(
    stream: &TcpStream,
    timeout: Duration,
) -> Result<DaemonProcessId, String> {
    let server_addr = stream
        .peer_addr()
        .map_err(|e| format!("could not read ADB daemon peer address: {e}"))?;
    let client_addr = stream
        .local_addr()
        .map_err(|e| format!("could not read ADB tracker local address: {e}"))?;
    let deadline = Instant::now() + timeout;
    let mut sleep = Duration::from_millis(2);
    loop {
        if let Some(owner) = find_tcp_peer_owner(server_addr, client_addr) {
            return Ok(owner);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "could not identify local ADB daemon process for {server_addr}"
            ));
        }
        std::thread::sleep(sleep.min(deadline.saturating_duration_since(now)));
        sleep = (sleep * 2).min(Duration::from_millis(10));
    }
}

/// Verify that `stream`'s accepted peer socket is owned by `expected`, failing
/// immediately if another process owns it or `still_valid` becomes false.
pub(super) fn verify_stream_peer(
    stream: &TcpStream,
    expected: DaemonProcessId,
    timeout: Duration,
    still_valid: impl Fn() -> bool,
) -> bool {
    let Ok(server_addr) = stream.peer_addr() else {
        return false;
    };
    let Ok(client_addr) = stream.local_addr() else {
        return false;
    };
    if !still_valid() || process_identity(expected.pid) != Some(expected) {
        return false;
    }
    if process_owns_tcp_peer(expected.pid, server_addr, client_addr) {
        return still_valid() && process_identity(expected.pid) == Some(expected);
    }
    let deadline = Instant::now() + timeout;
    let mut sleep = Duration::from_millis(2);
    loop {
        if !still_valid() || process_identity(expected.pid) != Some(expected) {
            return false;
        }
        if process_owns_tcp_peer(expected.pid, server_addr, client_addr) {
            return still_valid() && process_identity(expected.pid) == Some(expected);
        }
        if let Some(owner) = find_tcp_peer_owner(server_addr, client_addr) {
            return owner == expected
                && still_valid()
                && process_identity(expected.pid) == Some(expected);
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(sleep.min(deadline.saturating_duration_since(now)));
        sleep = (sleep * 2).min(Duration::from_millis(10));
    }
}

fn find_tcp_peer_owner(
    server_addr: SocketAddr,
    client_addr: SocketAddr,
) -> Option<DaemonProcessId> {
    for pid in list_all_pids() {
        let Some(before) = process_identity(pid) else {
            continue;
        };
        if process_owns_tcp_peer(pid, server_addr, client_addr)
            && process_identity(pid) == Some(before)
        {
            return Some(before);
        }
    }
    None
}

fn list_all_pids() -> Vec<i32> {
    let needed = unsafe {
        // SAFETY: Passing null/0 queries the required byte buffer size.
        libc::proc_listallpids(std::ptr::null_mut(), 0)
    };
    if needed <= 0 {
        return Vec::new();
    }
    let cap = usize::try_from(needed).unwrap_or(0).saturating_add(64);
    let mut pids = vec![0i32; cap];
    let Ok(bytes) = i32::try_from(pids.len().saturating_mul(std::mem::size_of::<i32>())) else {
        return Vec::new();
    };
    let count = unsafe {
        // SAFETY: `pids` is a valid mutable buffer of `bytes` bytes.
        libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes)
    };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    pids.truncate(count.min(pids.len()));
    pids
}

fn process_owns_tcp_peer(pid: i32, server_addr: SocketAddr, client_addr: SocketAddr) -> bool {
    let fds = list_process_fds(pid);
    let fd_info_size = i32::try_from(SOCKET_FDINFO_SIZE).unwrap_or(0);
    for fd in fds {
        if i32::try_from(fd.proc_fdtype) != Ok(libc::PROX_FDTYPE_SOCKET) {
            continue;
        }
        let mut buf = SocketFdInfoBuf([0u8; SOCKET_FDINFO_SIZE]);
        let read = unsafe {
            // SAFETY: `buf` is 8-byte aligned and `SOCKET_FDINFO_SIZE` bytes wide.
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDSOCKETINFO,
                (&raw mut buf).cast(),
                fd_info_size,
            )
        };
        if read == fd_info_size && socket_matches_tcp_peer(&buf.0, server_addr, client_addr) {
            return true;
        }
    }
    false
}

fn list_process_fds(pid: i32) -> Vec<libc::proc_fdinfo> {
    let bytes = unsafe {
        // SAFETY: Passing null/0 queries the required byte size for `PROC_PIDLISTFDS`.
        libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0)
    };
    let Ok(bytes) = usize::try_from(bytes) else {
        return Vec::new();
    };
    let entry_size = std::mem::size_of::<libc::proc_fdinfo>();
    if bytes == 0 || entry_size == 0 {
        return Vec::new();
    }
    let count = bytes / entry_size + 16;
    let mut fds = vec![
        libc::proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0,
        };
        count
    ];
    let Ok(buf_bytes) = i32::try_from(fds.len().saturating_mul(entry_size)) else {
        return Vec::new();
    };
    let read = unsafe {
        // SAFETY: `fds` is valid for `buf_bytes` bytes of `proc_fdinfo` entries.
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            buf_bytes,
        )
    };
    let Ok(read) = usize::try_from(read) else {
        return Vec::new();
    };
    fds.truncate((read / entry_size).min(fds.len()));
    fds
}

fn read_i32_ne(buf: &[u8], off: usize) -> Option<i32> {
    Some(i32::from_ne_bytes(buf.get(off..off + 4)?.try_into().ok()?))
}

fn read_be_port(buf: &[u8], off: usize) -> Option<u16> {
    let raw = read_i32_ne(buf, off)?;
    let low = u16::try_from(raw & 0xffff).ok()?;
    Some(u16::from_be(low))
}

fn addr_matches(buf: &[u8], vflag: u8, v4_off: usize, v6_off: usize, want: IpAddr) -> bool {
    if (vflag & INI_IPV4) != 0
        && let Ok(octets) = <[u8; 4]>::try_from(&buf[v4_off..v4_off + 4])
        && IpAddr::V4(Ipv4Addr::from(octets)) == want
    {
        return true;
    }
    if (vflag & INI_IPV6) != 0
        && let Ok(octets) = <[u8; 16]>::try_from(&buf[v6_off..v6_off + 16])
    {
        let v6 = Ipv6Addr::from(octets);
        if IpAddr::V6(v6) == want {
            return true;
        }
        if let Some(mapped) = v6.to_ipv4_mapped()
            && IpAddr::V4(mapped) == want
        {
            return true;
        }
    }
    false
}

fn socket_matches_tcp_peer(
    buf: &[u8; SOCKET_FDINFO_SIZE],
    server_addr: SocketAddr,
    client_addr: SocketAddr,
) -> bool {
    if read_i32_ne(buf, OFF_SOI_KIND) != Some(SOCKINFO_TCP) {
        return false;
    }
    if read_i32_ne(buf, OFF_TCPSI_STATE) != Some(TSI_S_ESTABLISHED) {
        return false;
    }
    if read_be_port(buf, OFF_INI_LPORT) != Some(server_addr.port())
        || read_be_port(buf, OFF_INI_FPORT) != Some(client_addr.port())
    {
        return false;
    }
    let vflag = buf[OFF_INI_VFLAG];
    addr_matches(
        buf,
        vflag,
        OFF_INI_LADDR_V4,
        OFF_INI_LADDR_V6,
        server_addr.ip(),
    ) && addr_matches(
        buf,
        vflag,
        OFF_INI_FADDR_V4,
        OFF_INI_FADDR_V6,
        client_addr.ip(),
    )
}
