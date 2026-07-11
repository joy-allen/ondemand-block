// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Small libc-based userfaultfd helpers for client-side setup.

use std::io;
use std::os::fd::RawFd;

#[cfg(target_env = "musl")]
type IoctlRequest = libc::c_int;
#[cfg(not(target_env = "musl"))]
type IoctlRequest = libc::c_ulong;

#[cfg(target_arch = "x86_64")]
const SYS_USERFAULTFD: libc::c_long = 323;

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

pub fn create(flags: i32, features: u64) -> io::Result<RawFd> {
    #[cfg(not(target_arch = "x86_64"))]
    compile_error!("ondemand-block currently defines userfaultfd syscall number for x86_64 only");

    let fd = unsafe { libc::syscall(SYS_USERFAULTFD, flags) } as RawFd;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    let mut api = UffdioApi {
        api: UFFD_API,
        features,
        ioctls: 0,
    };
    if unsafe { libc::ioctl(fd, UFFDIO_API as IoctlRequest, &mut api) } < 0 {
        let err = io::Error::last_os_error();
        unsafe {
            libc::close(fd);
        }
        return Err(err);
    }

    Ok(fd)
}

pub fn register(uffd_fd: RawFd, addr: u64, len: u64) -> io::Result<()> {
    let mut arg = UffdioRegister {
        range: UffdioRange { start: addr, len },
        mode: UFFDIO_REGISTER_MODE_MISSING,
        ioctls: 0,
    };
    if unsafe { libc::ioctl(uffd_fd, UFFDIO_REGISTER as IoctlRequest, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn wake(uffd_fd: RawFd, addr: u64, len: u64) -> io::Result<()> {
    let mut arg = UffdioRange { start: addr, len };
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
    if unsafe { libc::ioctl(uffd_fd, UFFDIO_COPY as IoctlRequest, &mut arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
