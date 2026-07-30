// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Client-side block helpers for the on-demand block protocol.

use std::fmt;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use sendfd::SendWithFd;

use crate::protocol::{
    decode_stat_response, encode_add_region, encode_fetch_legacy_request, encode_fetch_request,
    encode_handshake, encode_probe_request, encode_remove_region, encode_stat_request, recv_frame,
    recv_legacy_response, recv_range_response, BlobRange, StatResponse, VmaRegion,
    HANDSHAKE_FLAG_ACK_REQUIRED, HANDSHAKE_FLAG_BACKING_FDS, HANDSHAKE_FLAG_MANAGED, REPLY_STAT,
    STATUS_OK, UFFD_PROTOCOL_VERSION,
};
use crate::uffd;

/// UFFD-backed client for external-service-assisted page fault resolution.
///
/// The client sends the userfaultfd and VMA layout to the service. With
/// [`HANDSHAKE_FLAG_MANAGED`], the service handles faults directly; the current
/// implementation uses UFFDIO_COPY. Otherwise the client handles
/// RANGE_RESPONSE messages; the current implementation maps returned file
/// ranges over the faulting VMA and wakes the blocked faulting thread.
pub struct UffdBlock {
    sock_path: PathBuf,
    sock: UnixStream,
    uffd: Option<OwnedFd>,
    regions: Vec<VmaRegion>,
    handshake_flags: Option<u8>,
}

impl fmt::Debug for UffdBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UffdBlock")
            .field("sock_path", &self.sock_path)
            .field("sock_fd", &self.sock.as_raw_fd())
            .field("uffd_fd", &self.uffd.as_ref().map(|fd| fd.as_raw_fd()))
            .field("regions", &self.regions)
            .field("handshake_flags", &self.handshake_flags)
            .finish()
    }
}

impl UffdBlock {
    /// Create a new UffdBlock and connect to the service at `sock_path`.
    ///
    /// Call [`UffdBlock::handshake`] before handling responses.
    pub fn new(sock_path: impl AsRef<Path>) -> io::Result<Self> {
        let sock_path = sock_path.as_ref().to_path_buf();
        let sock = UnixStream::connect(&sock_path)?;
        Ok(Self {
            sock_path,
            sock,
            uffd: None,
            regions: Vec::new(),
            handshake_flags: None,
        })
    }

    /// Query the flattened device size and block size from the service.
    ///
    /// Call this before adding [`UffdBlock::sock_fd`] to epoll or otherwise
    /// listening for customized RANGE_RESPONSE events.
    pub fn stat(&self) -> io::Result<StatResponse> {
        stat(&self.sock, true)
    }

    /// Perform the binary protocol handshake with the UFFD service.
    ///
    /// The `uffd` fd is passed with SCM_RIGHTS. `regions` describes how the
    /// flattened backend address space maps onto the client's VMAs. `flags`
    /// controls session behavior and `uffd_modes` describes the effective UFFD
    /// configuration.
    ///
    /// `backing_fds` contains one FD per region when
    /// [`HANDSHAKE_FLAG_BACKING_FDS`] is set, and is empty otherwise. The FDs
    /// are borrowed for the transfer and remain owned by the caller.
    pub fn handshake(
        &mut self,
        uffd: OwnedFd,
        regions: Vec<VmaRegion>,
        flags: u8,
        uffd_modes: u8,
        backing_fds: &[RawFd],
    ) -> io::Result<()> {
        let has_backing_fds = flags & HANDSHAKE_FLAG_BACKING_FDS != 0;
        let invalid_backing_fds = if has_backing_fds {
            backing_fds.len() != regions.len()
        } else {
            !backing_fds.is_empty()
        };
        if invalid_backing_fds {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "backing FDs do not match handshake flags and regions",
            ));
        }

        let request = encode_handshake(UFFD_PROTOCOL_VERSION, flags, uffd_modes, &regions);
        let mut fds = Vec::with_capacity(1 + backing_fds.len());
        fds.push(uffd.as_raw_fd());
        fds.extend_from_slice(backing_fds);
        self.sock.send_with_fd(&request, &fds)?;

        if flags & HANDSHAKE_FLAG_ACK_REQUIRED != 0 {
            recv_legacy_response(&self.sock, &mut [])?;
        }

        self.sock
            .set_nonblocking(flags & HANDSHAKE_FLAG_MANAGED == 0)?;
        self.uffd = Some(uffd);
        self.regions = regions;
        self.handshake_flags = Some(flags);
        Ok(())
    }

    /// Handle one RANGE_RESPONSE frame with a caller-provided strategy.
    ///
    /// This is only available when [`HANDSHAKE_FLAG_MANAGED`] is clear. In
    /// managed mode, the service currently resolves faults with UFFDIO_COPY
    /// and does not send RANGE_RESPONSE messages to the client.
    ///
    /// The handler receives the frame's `MORE` state, ranges, and attached FDs.
    /// It may retain the FDs by taking ownership of them.
    ///
    /// Returns `Ok(false)` when the socket is non-blocking and no response is
    /// currently available. Returns `Ok(true)` after the handler accepts one
    /// response frame.
    pub fn handle_response<F>(&self, handler: F) -> io::Result<bool>
    where
        F: FnOnce(bool, Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
    {
        if self
            .handshake_flags
            .is_none_or(|flags| flags & HANDSHAKE_FLAG_MANAGED != 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "asynchronous responses require customized mode",
            ));
        }
        let Some((has_next, ranges, fds)) = recv_range_response(&self.sock, true)? else {
            return Ok(false);
        };
        handler(has_next, ranges, fds)?;
        Ok(true)
    }

    /// Handle one RANGE_RESPONSE with the default zero-copy strategy.
    ///
    /// Returned file ranges are mapped over the registered VMA and the
    /// corresponding UFFD range is woken. This is the recommended handler for
    /// customized clients that can use fd-backed mappings.
    pub fn handle_response_zerocopy(&self) -> io::Result<bool> {
        self.handle_response(|_, ranges, fds| self.zerocopy_ranges(&ranges, &fds))
    }

    /// Add or update a region.
    ///
    /// This is available only for a synchronous managed session.
    pub fn add_region(&mut self, region: VmaRegion, backing_fd: Option<RawFd>) -> io::Result<()> {
        if self
            .handshake_flags
            .is_none_or(|flags| flags & HANDSHAKE_FLAG_MANAGED == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "AddRegion requires managed mode",
            ));
        }
        let backing_fds = self
            .handshake_flags
            .is_some_and(|flags| flags & HANDSHAKE_FLAG_BACKING_FDS != 0);
        if backing_fds != backing_fd.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "backing FD does not match the handshake",
            ));
        }

        let request = encode_add_region(&region);
        if let Some(fd) = backing_fd {
            self.sock.send_with_fd(&request, &[fd])?;
        } else {
            let mut sock = &self.sock;
            sock.write_all(&request)?;
        }
        recv_legacy_response(&self.sock, &mut [])?;

        if let Some(existing) = self
            .regions
            .iter_mut()
            .find(|existing| existing.virt_addr == region.virt_addr)
        {
            *existing = region;
        } else {
            self.regions.push(region);
        }
        Ok(())
    }

    /// Remove a region.
    ///
    /// This is available only for a synchronous managed session. `host_addr`
    /// and `len` identify one complete registered region; partial removal is
    /// not currently supported.
    pub fn remove_region(&mut self, host_addr: u64, len: u64) -> io::Result<()> {
        if self
            .handshake_flags
            .is_none_or(|flags| flags & HANDSHAKE_FLAG_MANAGED == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "RemoveRegion requires managed mode",
            ));
        }
        let mut sock = &self.sock;
        sock.write_all(&encode_remove_region(host_addr, len))?;
        recv_legacy_response(&self.sock, &mut [])?;
        self.regions
            .retain(|region| region.virt_addr != host_addr || region.size != len);
        Ok(())
    }

    pub fn sock_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    fn zerocopy_ranges(&self, ranges: &[BlobRange], fds: &[OwnedFd]) -> io::Result<()> {
        let uffd_fd = self
            .uffd
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "handshake not called"))?
            .as_raw_fd();

        for (range, fd) in ranges.iter().zip(fds.iter()) {
            let region = self
                .regions
                .iter()
                .find(|region| {
                    range.device_offset >= region.offset
                        && range.device_offset < region.offset.saturating_add(region.size)
                })
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "range device offset 0x{:x} is outside registered regions",
                            range.device_offset
                        ),
                    )
                })?;
            let target_addr = region
                .virt_addr
                .checked_add(range.device_offset - region.offset)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "range host address overflow")
                })?;
            let len = usize::try_from(range.len)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "range too large"))?;

            let mapped = unsafe {
                libc::mmap(
                    target_addr as *mut libc::c_void,
                    len,
                    region.prot,
                    region.flags | libc::MAP_FIXED,
                    fd.as_raw_fd(),
                    range.blob_offset as libc::off_t,
                )
            };
            if mapped == libc::MAP_FAILED {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENOMEM) {
                    self.copy_fallback(uffd_fd, target_addr, fd.as_raw_fd(), range)?;
                } else {
                    return Err(err);
                }
            } else {
                uffd::wake(uffd_fd, target_addr, range.len)?;
            }
        }

        Ok(())
    }

    /// Fallback when mmap hits vm.max_map_count: read from the returned fd,
    /// then resolve the fault with UFFDIO_COPY.
    ///
    /// This uses an intermediate buffer + UFFDIO_COPY for Linux 5.10
    /// compatibility. UFFDIO_CONTINUE (zero-copy: pread directly into guest
    /// memory + continue) requires Linux 5.13+. When all deployments upgrade to
    /// Linux 5.13+, this can be optimized to:
    /// 1. pread() directly into target_addr (guest memory)
    /// 2. UFFDIO_CONTINUE to resolve the fault
    ///
    /// The extra copy is acceptable because this path should only be used when
    /// the zero-copy mmap path is exhausted by VMA limits.
    fn copy_fallback(
        &self,
        uffd_fd: RawFd,
        target_addr: u64,
        fd: RawFd,
        range: &BlobRange,
    ) -> io::Result<()> {
        let len = usize::try_from(range.len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "range too large"))?;
        let mut buf = vec![0u8; len];
        let read = unsafe {
            libc::pread(
                fd,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                buf.len(),
                range.blob_offset as libc::off_t,
            )
        };
        if read < 0 {
            return Err(io::Error::last_os_error());
        }
        if read as usize != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short read from range fd",
            ));
        }
        uffd::copy(uffd_fd, target_addr, buf.as_ptr() as u64, range.len)
    }
}

/// Direct on-demand block client for callers that resolve reads themselves.
///
/// This mode does not transfer a userfaultfd to the service. It is useful when
/// the caller listens to userfaultfd events itself, or when there is no
/// userfaultfd at all, such as a virtio-blk backend serving device requests.
pub struct DirectBlock {
    sock_path: PathBuf,
    sock: UnixStream,
}

impl fmt::Debug for DirectBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DirectBlock")
            .field("sock_path", &self.sock_path)
            .field("sock_fd", &self.sock.as_raw_fd())
            .finish()
    }
}

impl DirectBlock {
    /// Create a new DirectBlock and connect to the service at `sock_path`.
    pub fn new(sock_path: impl AsRef<Path>) -> io::Result<Self> {
        let sock_path = sock_path.as_ref().to_path_buf();
        let sock = UnixStream::connect(&sock_path)?;
        Ok(Self { sock_path, sock })
    }

    /// Query the flattened device size and block size from the service.
    pub fn stat(&self) -> io::Result<StatResponse> {
        stat(&self.sock, false)
    }

    /// Fetch the file ranges that back `[offset, offset + len)`.
    ///
    /// The returned fds correspond one-to-one with the returned ranges.
    pub fn fetch(&self, offset: u64, len: u64) -> io::Result<(Vec<BlobRange>, Vec<OwnedFd>)> {
        let mut all_ranges = Vec::new();
        let mut all_fds = Vec::new();
        self.fetch_each(offset, len, |_, mut ranges, fds| {
            all_ranges.append(&mut ranges);
            all_fds.extend(fds);
            Ok(())
        })?;
        Ok((all_ranges, all_fds))
    }

    /// Fetch data using the legacy response format.
    ///
    /// A return value of zero means the server prepared an existing shared
    /// backing. Otherwise the return value is the number of bytes written to
    /// `buffer`.
    pub fn fetch_legacy(&self, offset: u64, len: u64, buffer: &mut [u8]) -> io::Result<u64> {
        let mut sock = &self.sock;
        sock.write_all(&encode_fetch_legacy_request(offset, len))?;
        recv_legacy_response(&self.sock, buffer)
    }

    /// Fetch ranges and process each RANGE_RESPONSE batch as it arrives.
    pub fn fetch_each<F>(&self, offset: u64, len: u64, mut f: F) -> io::Result<()>
    where
        F: FnMut(bool, Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
    {
        let mut sock = &self.sock;
        sock.write_all(&encode_fetch_request(offset, len))?;
        self.recv_range_responses_each(&mut f)
    }

    /// Probe file ranges that are already locally available.
    ///
    /// The returned fds correspond one-to-one with the returned ranges.
    pub fn probe(&self) -> io::Result<(Vec<BlobRange>, Vec<OwnedFd>)> {
        let mut all_ranges = Vec::new();
        let mut all_fds = Vec::new();
        self.probe_each(|_, mut ranges, fds| {
            all_ranges.append(&mut ranges);
            all_fds.extend(fds);
            Ok(())
        })?;
        Ok((all_ranges, all_fds))
    }

    /// Probe ready ranges and process each RANGE_RESPONSE batch as it arrives.
    pub fn probe_each<F>(&self, mut f: F) -> io::Result<()>
    where
        F: FnMut(bool, Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
    {
        let mut sock = &self.sock;
        sock.write_all(&encode_probe_request())?;
        self.recv_range_responses_each(&mut f)
    }

    pub fn sock_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    fn recv_range_responses_each<F>(&self, f: &mut F) -> io::Result<()>
    where
        F: FnMut(bool, Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
    {
        loop {
            let (has_next, ranges, fds) =
                recv_range_response(&self.sock, false)?.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::WouldBlock, "RANGE_RESPONSE is not available")
                })?;
            f(has_next, ranges, fds)?;
            if !has_next {
                return Ok(());
            }
        }
    }
}

fn stat(sock: &UnixStream, nonblocking: bool) -> io::Result<StatResponse> {
    let mut sock = sock;
    sock.write_all(&encode_stat_request())?;

    let Some((header, payload, fds)) = recv_frame(sock, nonblocking)? else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "STAT response is not available",
        ));
    };
    if header.status != STATUS_OK || header.reply_type != REPLY_STAT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unexpected Stat response status={} type=0x{:04x}",
                header.status, header.reply_type
            ),
        ));
    }
    if !fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "STAT response must not carry file descriptors",
        ));
    }
    decode_stat_response(&payload)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid STAT_RESPONSE"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        RequestHeader, ResponseHeader, COMMAND_FETCH_LEGACY, COMMAND_HANDSHAKE, COMMAND_PROBE,
        COMMAND_STAT, FD_RANGES_FLAG_MORE, FETCH_REQUEST_SIZE, HANDSHAKE_FLAG_PREFAULT,
        HEADER_SIZE, RANGE_SIZE, REGION_SIZE, REPLY_FD_RANGES, REPLY_LEGACY, STATUS_ERROR,
        UFFD_MODE_MISSING,
    };
    use sendfd::{RecvWithFd, SendWithFd};
    use std::fs::{self, File};
    use std::io::Read;
    use std::os::fd::{FromRawFd, IntoRawFd};
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn sock_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ondemand-block-{name}-{}-{nanos}.sock",
            std::process::id()
        ))
    }

    fn region() -> VmaRegion {
        VmaRegion {
            virt_addr: 0x1000,
            size: 0x2000,
            offset: 0x3000,
            fault_size: 0x1000,
            prot: libc::PROT_READ,
            flags: libc::MAP_PRIVATE | libc::MAP_FIXED,
            backing_offset: 0x4000,
        }
    }

    fn owned_dev_null() -> OwnedFd {
        let fd = File::open("/dev/null").unwrap().into_raw_fd();
        unsafe { OwnedFd::from_raw_fd(fd) }
    }

    fn send_range_response(
        stream: &UnixStream,
        next: bool,
        device_offset: u64,
        blob_offset: u64,
        len: u64,
    ) {
        let flags = if next { FD_RANGES_FLAG_MORE } else { 0 };
        let mut header = ResponseHeader::new(STATUS_OK, REPLY_FD_RANGES, RANGE_SIZE as u64);
        header.reply_headers[0..2].copy_from_slice(&flags.to_le_bytes());
        header.reply_headers[2..4].copy_from_slice(&1_u16.to_le_bytes());
        let mut msg = Vec::with_capacity(HEADER_SIZE + RANGE_SIZE);
        msg.extend_from_slice(&header.to_bytes());
        msg.extend_from_slice(&device_offset.to_le_bytes());
        msg.extend_from_slice(&blob_offset.to_le_bytes());
        msg.extend_from_slice(&len.to_le_bytes());

        let file = File::open("/dev/null").unwrap();
        stream.send_with_fd(&msg, &[file.as_raw_fd()]).unwrap();
    }

    #[test]
    fn uffd_block_handshake_sends_binary_frame_and_fd() {
        let path = sock_path("handshake");
        let listener = UnixListener::bind(&path).unwrap();
        let mut block = UffdBlock::new(&path).unwrap();
        let (stream, _) = listener.accept().unwrap();

        block
            .handshake(
                owned_dev_null(),
                vec![region()],
                HANDSHAKE_FLAG_MANAGED | HANDSHAKE_FLAG_PREFAULT,
                UFFD_MODE_MISSING,
                &[],
            )
            .unwrap();

        let mut buf = vec![0u8; HEADER_SIZE + REGION_SIZE];
        let mut fds = [0; 1];
        let (read, fd_count) = stream.recv_with_fd(&mut buf, &mut fds).unwrap();
        if read < buf.len() {
            let mut reader = &stream;
            reader.read_exact(&mut buf[read..]).unwrap();
        }
        assert_eq!(fd_count, 1);
        unsafe {
            libc::close(fds[0]);
        }

        let header = RequestHeader::from_bytes(buf[..HEADER_SIZE].try_into().unwrap());
        assert_eq!(header.command, COMMAND_HANDSHAKE);
        assert_eq!(header.len as usize, REGION_SIZE);
        assert_eq!(
            u16::from_le_bytes(header.command_headers[0..2].try_into().unwrap()),
            UFFD_PROTOCOL_VERSION
        );
        let flags = header.command_headers[2];
        assert_eq!(
            flags & crate::protocol::HANDSHAKE_FLAG_MANAGED,
            crate::protocol::HANDSHAKE_FLAG_MANAGED
        );
        assert_eq!(
            flags & crate::protocol::HANDSHAKE_FLAG_PREFAULT,
            crate::protocol::HANDSHAKE_FLAG_PREFAULT
        );
        assert_eq!(header.command_headers[3], UFFD_MODE_MISSING);

        fs::remove_file(path).ok();
    }

    #[test]
    fn uffd_block_handshake_supports_ack_modes_and_backing_fds() {
        let path = sock_path("handshake-config");
        let listener = UnixListener::bind(&path).unwrap();
        let mut block = UffdBlock::new(&path).unwrap();
        let (mut stream, _) = listener.accept().unwrap();

        let server = thread::spawn(move || {
            let mut buf = vec![0u8; HEADER_SIZE + REGION_SIZE];
            let mut fds = [0; 2];
            let (read, fd_count) = stream.recv_with_fd(&mut buf, &mut fds).unwrap();
            if read < buf.len() {
                stream.read_exact(&mut buf[read..]).unwrap();
            }
            assert_eq!(fd_count, 2);
            for fd in &fds {
                unsafe {
                    libc::close(*fd);
                }
            }

            let header = RequestHeader::from_bytes(buf[..HEADER_SIZE].try_into().unwrap());
            let flags = header.command_headers[2];
            assert_ne!(flags & HANDSHAKE_FLAG_ACK_REQUIRED, 0);
            assert_ne!(flags & HANDSHAKE_FLAG_BACKING_FDS, 0);
            assert_eq!(
                header.command_headers[3],
                UFFD_MODE_MISSING
                    | crate::protocol::UFFD_MODE_WP
                    | crate::protocol::UFFD_MODE_WP_ASYNC
            );

            stream
                .write_all(&ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 0).to_bytes())
                .unwrap();
        });

        let backing = owned_dev_null();
        block
            .handshake(
                owned_dev_null(),
                vec![region()],
                HANDSHAKE_FLAG_MANAGED | HANDSHAKE_FLAG_ACK_REQUIRED | HANDSHAKE_FLAG_BACKING_FDS,
                UFFD_MODE_MISSING
                    | crate::protocol::UFFD_MODE_WP
                    | crate::protocol::UFFD_MODE_WP_ASYNC,
                &[backing.as_raw_fd()],
            )
            .unwrap();

        server.join().unwrap();
        fs::remove_file(path).ok();
    }

    #[test]
    fn uffd_block_updates_regions_in_copy_mode() {
        let path = sock_path("region-updates");
        let listener = UnixListener::bind(&path).unwrap();
        let mut block = UffdBlock::new(&path).unwrap();
        let (mut stream, _) = listener.accept().unwrap();

        let server = thread::spawn(move || {
            let mut handshake = vec![0u8; HEADER_SIZE + REGION_SIZE];
            let mut fds = [0; 1];
            let (read, fd_count) = stream.recv_with_fd(&mut handshake, &mut fds).unwrap();
            if read < handshake.len() {
                stream.read_exact(&mut handshake[read..]).unwrap();
            }
            assert_eq!(fd_count, 1);
            unsafe {
                libc::close(fds[0]);
            }
            stream
                .write_all(&ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 0).to_bytes())
                .unwrap();

            let mut add = vec![0u8; HEADER_SIZE + REGION_SIZE];
            stream.read_exact(&mut add).unwrap();
            assert_eq!(
                RequestHeader::from_bytes(add[..HEADER_SIZE].try_into().unwrap()).command,
                crate::protocol::COMMAND_ADD_REGION
            );
            stream
                .write_all(&ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 0).to_bytes())
                .unwrap();

            let mut remove = vec![0u8; HEADER_SIZE + crate::protocol::REMOVE_REGION_SIZE];
            stream.read_exact(&mut remove).unwrap();
            assert_eq!(
                RequestHeader::from_bytes(remove[..HEADER_SIZE].try_into().unwrap()).command,
                crate::protocol::COMMAND_REMOVE_REGION
            );
            stream
                .write_all(&ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 0).to_bytes())
                .unwrap();
        });

        block
            .handshake(
                owned_dev_null(),
                vec![region()],
                HANDSHAKE_FLAG_MANAGED | HANDSHAKE_FLAG_ACK_REQUIRED,
                UFFD_MODE_MISSING,
                &[],
            )
            .unwrap();

        let mut added = region();
        added.virt_addr = 0x8000;
        block.add_region(added, None).unwrap();
        block.remove_region(added.virt_addr, added.size).unwrap();
        assert!(!block
            .regions
            .iter()
            .any(|region| { region.virt_addr == added.virt_addr && region.size == added.size }));

        server.join().unwrap();
        fs::remove_file(path).ok();
    }

    #[test]
    fn uffd_block_dispatches_customized_response_handler() {
        let path = sock_path("customized-handler");
        let listener = UnixListener::bind(&path).unwrap();
        let mut block = UffdBlock::new(&path).unwrap();
        let (stream, _) = listener.accept().unwrap();

        block
            .handshake(owned_dev_null(), vec![region()], 0, UFFD_MODE_MISSING, &[])
            .unwrap();

        let mut handshake = vec![0u8; HEADER_SIZE + REGION_SIZE];
        let mut fds = [0; 1];
        let (read, fd_count) = stream.recv_with_fd(&mut handshake, &mut fds).unwrap();
        if read < handshake.len() {
            let mut reader = &stream;
            reader.read_exact(&mut handshake[read..]).unwrap();
        }
        assert_eq!(fd_count, 1);
        unsafe {
            libc::close(fds[0]);
        }

        send_range_response(&stream, true, 0x1000, 0x2000, 0x3000);
        let mut handled = None;
        assert!(block
            .handle_response(|has_next, ranges, fds| {
                handled = Some((has_next, ranges[0].device_offset, fds.len()));
                Ok(())
            })
            .unwrap());
        assert_eq!(handled, Some((true, 0x1000, 1)));

        fs::remove_file(path).ok();
    }

    #[test]
    fn direct_block_probe_each_streams_range_batches() {
        let path = sock_path("probe");
        let listener = UnixListener::bind(&path).unwrap();
        let block = DirectBlock::new(&path).unwrap();
        let (stream, _) = listener.accept().unwrap();

        let server = thread::spawn(move || {
            let mut req = [0u8; HEADER_SIZE];
            let mut reader = &stream;
            reader.read_exact(&mut req).unwrap();
            let header = RequestHeader::from_bytes(&req);
            assert_eq!(header.command, COMMAND_PROBE);

            send_range_response(&stream, true, 0x1000, 0x2000, 0x3000);
            send_range_response(&stream, false, 0x4000, 0x5000, 0x6000);
        });

        let mut batches = Vec::new();
        block
            .probe_each(|has_next, ranges, fds| {
                assert_eq!(ranges.len(), 1);
                assert_eq!(fds.len(), 1);
                batches.push((has_next, ranges[0].device_offset));
                Ok(())
            })
            .unwrap();
        server.join().unwrap();

        assert_eq!(batches, vec![(true, 0x1000), (false, 0x4000)]);
        fs::remove_file(path).ok();
    }

    #[test]
    fn stat_accepts_extended_reply_headers() {
        let (client, mut server) = UnixStream::pair().unwrap();
        let server_thread = thread::spawn(move || {
            let mut request = [0u8; HEADER_SIZE];
            server.read_exact(&mut request).unwrap();
            assert_eq!(RequestHeader::from_bytes(&request).command, COMMAND_STAT);

            let mut header = ResponseHeader::new(STATUS_OK, REPLY_STAT, 16);
            header.reply_headers = [1, 2, 3, 4];
            server.write_all(&header.to_bytes()).unwrap();
            server.write_all(&0x10_0000_u64.to_le_bytes()).unwrap();
            server.write_all(&4096_u32.to_le_bytes()).unwrap();
            server.write_all(&0_u32.to_le_bytes()).unwrap();
        });

        let response = stat(&client, false).unwrap();
        server_thread.join().unwrap();
        assert_eq!(response.size, 0x10_0000);
        assert_eq!(response.block_size, 4096);
    }

    #[test]
    fn fetch_legacy_handles_inline_shared_and_error_responses() {
        let path = sock_path("fetch-legacy");
        let listener = UnixListener::bind(&path).unwrap();
        let block = DirectBlock::new(&path).unwrap();
        let (mut stream, _) = listener.accept().unwrap();

        let server = thread::spawn(move || {
            for response in [
                ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 4),
                ResponseHeader::new(STATUS_OK, REPLY_LEGACY, 0),
                ResponseHeader::new(STATUS_ERROR, REPLY_LEGACY, 0),
            ] {
                let mut request = [0u8; HEADER_SIZE + FETCH_REQUEST_SIZE];
                stream.read_exact(&mut request).unwrap();
                let header = RequestHeader::from_bytes(request[..HEADER_SIZE].try_into().unwrap());
                assert_eq!(header.command, COMMAND_FETCH_LEGACY);
                assert_eq!(
                    u64::from_le_bytes(request[HEADER_SIZE..HEADER_SIZE + 8].try_into().unwrap()),
                    0x1000
                );
                assert_eq!(
                    u64::from_le_bytes(request[HEADER_SIZE + 8..].try_into().unwrap()),
                    4
                );

                stream.write_all(&response.to_bytes()).unwrap();
                if response.len != 0 {
                    stream.write_all(&[1, 2, 3, 4]).unwrap();
                }
            }
        });

        let mut buffer = [0u8; 4];
        assert_eq!(block.fetch_legacy(0x1000, 4, &mut buffer).unwrap(), 4);
        assert_eq!(buffer, [1, 2, 3, 4]);
        assert_eq!(block.fetch_legacy(0x1000, 4, &mut buffer).unwrap(), 0);
        assert!(block.fetch_legacy(0x1000, 4, &mut buffer).is_err());

        server.join().unwrap();
        fs::remove_file(path).ok();
    }
}
