// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Small libc-based userfaultfd helpers for client-side setup.

use std::fs::OpenOptions;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};

#[cfg(target_env = "musl")]
type IoctlRequest = libc::c_int;
#[cfg(not(target_env = "musl"))]
type IoctlRequest = libc::c_ulong;

pub const UFFD_USER_MODE_ONLY: i32 = 1;

pub const UFFD_API: u64 = 0xaa;
pub const UFFD_FEATURE_PAGEFAULT_FLAG_WP: u64 = 1 << 0;
pub const UFFD_FEATURE_EVENT_FORK: u64 = 1 << 1;
pub const UFFD_FEATURE_EVENT_REMAP: u64 = 1 << 2;
pub const UFFD_FEATURE_EVENT_REMOVE: u64 = 1 << 3;
pub const UFFD_FEATURE_MISSING_HUGETLBFS: u64 = 1 << 4;
pub const UFFD_FEATURE_MISSING_SHMEM: u64 = 1 << 5;
pub const UFFD_FEATURE_EVENT_UNMAP: u64 = 1 << 6;
pub const UFFD_FEATURE_SIGBUS: u64 = 1 << 7;
pub const UFFD_FEATURE_THREAD_ID: u64 = 1 << 8;

pub const UFFDIO_REGISTER_MODE_MISSING: u64 = 1 << 0;
pub const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;

const USERFAULTFD_IOC_NEW: u64 = 0x0000_aa00;
const UFFDIO_API: u64 = 0xc018aa3f;
const UFFDIO_REGISTER: u64 = 0xc020aa00;
const UFFDIO_WAKE: u64 = 0x8010aa02;
const UFFDIO_COPY: u64 = 0xc028aa03;

#[repr(C)]
struct UffdioApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioRange {
    start: u64,
    len: u64,
}

#[repr(C)]
struct UffdioRegister {
    range: UffdioRange,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioCopy {
    dst: u64,
    src: u64,
    len: u64,
    mode: u64,
    copy: i64,
}

fn try_dev_userfaultfd(flags: i32) -> io::Result<OwnedFd> {
    let dev = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/userfaultfd")?;
    // SAFETY: USERFAULTFD_IOC_NEW on a valid /dev/userfaultfd descriptor
    // returns a new userfaultfd.
    let fd = unsafe { libc::ioctl(dev.as_raw_fd(), USERFAULTFD_IOC_NEW as IoctlRequest, flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the ioctl returned a new owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn create(flags: i32, features: u64) -> io::Result<RawFd> {
    let fd = match try_dev_userfaultfd(flags) {
        Ok(fd) => fd,
        Err(_) => {
            // SAFETY: userfaultfd accepts the caller-supplied creation flags.
            let fd = unsafe { libc::syscall(libc::SYS_userfaultfd, flags) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the syscall returned a new owned descriptor.
            unsafe { OwnedFd::from_raw_fd(fd as RawFd) }
        }
    };

    let mut api = UffdioApi {
        api: UFFD_API,
        features,
        ioctls: 0,
    };
    // SAFETY: api is a valid uffdio_api structure and fd is a userfaultfd.
    if unsafe { libc::ioctl(fd.as_raw_fd(), UFFDIO_API as IoctlRequest, &mut api) } < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(fd.into_raw_fd())
}

pub fn register(uffd_fd: RawFd, addr: u64, len: u64) -> io::Result<()> {
    let mut arg = UffdioRegister {
        range: UffdioRange { start: addr, len },
        mode: UFFDIO_REGISTER_MODE_MISSING,
        ioctls: 0,
    };
    // SAFETY: arg is a valid uffdio_register structure and fd is a
    // userfaultfd.
    if unsafe { libc::ioctl(uffd_fd, UFFDIO_REGISTER as IoctlRequest, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn wake(uffd_fd: RawFd, addr: u64, len: u64) -> io::Result<()> {
    let mut arg = UffdioRange { start: addr, len };
    // SAFETY: arg is a valid uffdio_range structure and fd is a userfaultfd.
    if unsafe { libc::ioctl(uffd_fd, UFFDIO_WAKE as IoctlRequest, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn copy(uffd_fd: RawFd, dst: u64, src: u64, len: u64) -> io::Result<()> {
    let mut arg = UffdioCopy {
        dst,
        src,
        len,
        mode: 0,
        copy: 0,
    };
    // SAFETY: arg is a valid uffdio_copy structure and fd is a userfaultfd.
    if unsafe { libc::ioctl(uffd_fd, UFFDIO_COPY as IoctlRequest, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
