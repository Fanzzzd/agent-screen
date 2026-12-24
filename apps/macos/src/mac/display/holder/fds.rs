//! Open descriptors over a Unix socket (`SCM_RIGHTS`).

use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// The most in one message: far more than the agents' browsers have.
pub(super) const MOST: usize = 128;

fn space(count: usize) -> (libc::c_uint, libc::c_uint) {
    let bytes = libc::c_uint::try_from(count * size_of::<RawFd>()).expect("at most MOST");
    // SAFETY: both only compute a size.
    unsafe { (libc::CMSG_LEN(bytes), libc::CMSG_SPACE(bytes)) }
}

/// A message of the one byte `data` and `control`, aligned as `cmsghdr` needs.
fn message(data: &mut libc::iovec, control: &mut [u64], length: libc::c_uint) -> libc::msghdr {
    // SAFETY: msghdr is plain C data, for which all-zero bytes are a valid value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = data;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = length;
    message
}

pub(super) fn send(stream: &UnixStream, fds: &[BorrowedFd<'_>]) -> Result<()> {
    if fds.is_empty() {
        return Ok(());
    }
    if fds.len() > MOST {
        return Err(ErrorKind::InvalidInput.into());
    }
    let (length, room) = space(fds.len());
    let mut control = vec![0u64; (room as usize).div_ceil(8)];
    let mut byte = 0u8;
    let mut data = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    let message = message(&mut data, &mut control, room);
    // SAFETY: `control` has room for one header and `fds.len()` descriptors, so `CMSG_FIRSTHDR` points into it and
    // each write stays inside; `message` and what it points to live through `sendmsg`.
    let sent = unsafe {
        let header = libc::CMSG_FIRSTHDR(&raw const message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = length;
        let slots = libc::CMSG_DATA(header).cast::<RawFd>();
        for (at, fd) in fds.iter().enumerate() {
            slots.add(at).write_unaligned(fd.as_raw_fd());
        }
        libc::sendmsg(stream.as_raw_fd(), &raw const message, 0)
    };
    if sent == 1 {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

pub(super) fn receive(stream: &UnixStream, count: usize) -> Result<Vec<OwnedFd>> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MOST {
        return Err(ErrorKind::InvalidData.into());
    }
    let (_, room) = space(count);
    let mut control = vec![0u64; (room as usize).div_ceil(8)];
    let mut byte = 0u8;
    let mut data = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    let mut message = message(&mut data, &mut control, room);
    // SAFETY: `message` points to live buffers of the lengths it names, which `recvmsg` writes within.
    if unsafe { libc::recvmsg(stream.as_raw_fd(), &raw mut message, 0) } != 1 {
        return Err(Error::last_os_error());
    }
    let mut fds = Vec::new();
    // SAFETY: `recvmsg` filled `control` up to `msg_controllen`, and `CMSG_FIRSTHDR` is null when no header fits it.
    // The kernel opened each descriptor for this process, and each is owned once here.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&raw const message);
        if !header.is_null() && (*header).cmsg_type == libc::SCM_RIGHTS {
            let bytes = (*header).cmsg_len as usize - space(0).0 as usize;
            let slots = libc::CMSG_DATA(header).cast::<RawFd>();
            for at in 0..bytes / size_of::<RawFd>() {
                let fd = slots.add(at).read_unaligned();
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                fds.push(OwnedFd::from_raw_fd(fd));
            }
        }
    }
    if fds.len() == count {
        Ok(fds)
    } else {
        Err(ErrorKind::InvalidData.into())
    }
}
