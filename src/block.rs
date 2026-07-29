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
    decode_stat_response, encode_fetch_legacy_request, encode_fetch_request, encode_handshake,
    encode_probe_request, encode_stat_request, recv_frame, recv_legacy_response,
    recv_range_response, BlobRange, FaultPolicy, StatResponse, VmaRegion, REPLY_STAT, STATUS_OK,
    UFFD_PROTOCOL_VERSION,
};
use crate::uffd;

/// UFFD-backed client for service-managed page fault resolution.
///
/// The client sends the userfaultfd and VMA layout to the service. In
/// [`FaultPolicy::Copy`] mode, the service resolves faults directly with
/// UFFDIO_COPY. In [`FaultPolicy::Zerocopy`] mode, the client handles
/// RANGE_RESPONSE messages by mapping returned file ranges over the faulting VMA
/// and waking the blocked faulting thread.
pub struct UffdBlock {
    sock_path: PathBuf,
    sock: UnixStream,
    uffd: Option<OwnedFd>,
    regions: Vec<VmaRegion>,
}

impl fmt::Debug for UffdBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UffdBlock")
            .field("sock_path", &self.sock_path)
            .field("sock_fd", &self.sock.as_raw_fd())
            .field("uffd_fd", &self.uffd.as_ref().map(|fd| fd.as_raw_fd()))
            .field("regions", &self.regions)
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
        })
    }

    /// Query the flattened device size and block size from the service.
    ///
    /// Call this before adding [`UffdBlock::sock_fd`] to epoll or otherwise
    /// listening for zerocopy RANGE_RESPONSE events.
    pub fn stat(&self) -> io::Result<StatResponse> {
        stat(&self.sock, true)
    }

    /// Perform the binary protocol handshake with the UFFD service.
    ///
    /// The `uffd` fd is passed with SCM_RIGHTS. `regions` describes how the
    /// flattened backend address space maps onto the client's VMAs. `policy`
    /// chooses copy or zerocopy fault handling, and `prefault` asks the service
    /// to send already-ready ranges during handshake when supported.
    pub fn handshake(
        &mut self,
        uffd: OwnedFd,
        regions: Vec<VmaRegion>,
        policy: FaultPolicy,
        prefault: bool,
    ) -> io::Result<()> {
        let request = encode_handshake(UFFD_PROTOCOL_VERSION, policy, prefault, &regions);
        self.sock.send_with_fd(&request, &[uffd.as_raw_fd()])?;
        self.sock.set_nonblocking(true)?;
        self.uffd = Some(uffd);
        self.regions = regions;
        Ok(())
    }

    /// Handle one RANGE_RESPONSE by mmapping returned fds in a zero-copy manner.
    ///
    /// This is only needed for [`FaultPolicy::Zerocopy`]. In
    /// [`FaultPolicy::Copy`] mode, the service resolves faults with
    /// UFFDIO_COPY and does not send RANGE_RESPONSE messages to the client.
    ///
    /// Returns `Ok(false)` when the socket is non-blocking and no response is
    /// currently available. Returns `Ok(true)` after a response has been
    /// received, mapped into the registered VMA, and woken via UFFDIO_WAKE.
    pub fn handle_response(&self) -> io::Result<bool> {
        let Some((header, payload, fds)) = recv_frame(&self.sock, true)? else {
            return Ok(false);
        };
        let (_, ranges, fds) = recv_range_response(header, payload, fds)?;

        self.zerocopy_ranges(&ranges, &fds)?;
        Ok(true)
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
        self.fetch_each(offset, len, |mut ranges, fds| {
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
        F: FnMut(Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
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
        self.probe_each(|mut ranges, fds| {
            all_ranges.append(&mut ranges);
            all_fds.extend(fds);
            Ok(())
        })?;
        Ok((all_ranges, all_fds))
    }

    /// Probe ready ranges and process each RANGE_RESPONSE batch as it arrives.
    pub fn probe_each<F>(&self, mut f: F) -> io::Result<()>
    where
        F: FnMut(Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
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
        F: FnMut(Vec<BlobRange>, Vec<OwnedFd>) -> io::Result<()>,
    {
        loop {
            let (header, payload, fds) = recv_frame(&self.sock, false)?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::WouldBlock, "RANGE_RESPONSE is not available")
            })?;
            let (has_next, ranges, fds) = recv_range_response(header, payload, fds)?;
            f(ranges, fds)?;
            if !has_next {
                break;
            }
        }
        Ok(())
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
        COMMAND_STAT, FD_RANGES_FLAG_MORE, FETCH_REQUEST_SIZE, HEADER_SIZE, RANGE_SIZE,
        REGION_SIZE, REPLY_FD_RANGES, REPLY_LEGACY, STATUS_ERROR,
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
            .handshake(owned_dev_null(), vec![region()], FaultPolicy::Copy, true)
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
        let flags = u16::from_le_bytes(header.command_headers[2..4].try_into().unwrap());
        assert_eq!(
            flags & crate::protocol::HANDSHAKE_FLAG_COPY,
            crate::protocol::HANDSHAKE_FLAG_COPY
        );
        assert_eq!(
            flags & crate::protocol::HANDSHAKE_FLAG_PREFAULT,
            crate::protocol::HANDSHAKE_FLAG_PREFAULT
        );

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
            .probe_each(|ranges, fds| {
                assert_eq!(ranges.len(), 1);
                assert_eq!(fds.len(), 1);
                batches.push(ranges[0].device_offset);
                Ok(())
            })
            .unwrap();
        server.join().unwrap();

        assert_eq!(batches, vec![0x1000, 0x4000]);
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
