// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Minimal subset of the UFFD service binary protocol.

use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use sendfd::RecvWithFd;

pub const UFFD_PROTOCOL_VERSION: u16 = 1;

pub const COMMAND_HANDSHAKE: u16 = 0x0a;
pub const COMMAND_STAT: u16 = 0x0b;
pub const COMMAND_FETCH: u16 = 0x0c;
pub const COMMAND_PROBE: u16 = 0x0d;
pub const COMMAND_FETCH_LEGACY: u16 = 0x0e;

pub const STATUS_OK: u16 = 1;
pub const STATUS_ERROR: u16 = 2;

pub const REPLY_LEGACY: u16 = 0;
pub const REPLY_FD_RANGES: u16 = 1;
pub const REPLY_STAT: u16 = 2;

pub const FD_RANGES_FLAG_MORE: u16 = 1 << 0;

pub const HANDSHAKE_FLAG_COPY: u16 = 1 << 0;
pub const HANDSHAKE_FLAG_PREFAULT: u16 = 1 << 1;

pub const HEADER_SIZE: usize = 16;
pub const REGION_SIZE: usize = 40;
pub const RANGE_SIZE: usize = 24;
pub const FETCH_REQUEST_SIZE: usize = 16;
pub const STAT_RESPONSE_SIZE: usize = size_of::<u64>() + 2 * size_of::<u32>();

const MAX_RECV_FDS: usize = 64;

pub(crate) type Frame = (ResponseHeader, Vec<u8>, Vec<OwnedFd>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum FaultPolicy {
    #[default]
    Zerocopy = 0,
    Copy = 1,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VmaRegion {
    pub virt_addr: u64,
    pub size: u64,
    pub offset: u64,
    pub fault_size: u64,
    pub prot: i32,
    pub flags: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobRange {
    pub device_offset: u64,
    pub blob_offset: u64,
    pub len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatResponse {
    pub size: u64,
    pub block_size: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct RequestHeader {
    pub command: u16,
    pub command_headers: [u8; 6],
    pub len: u64,
}

impl RequestHeader {
    pub fn new(command: u16, payload_len: u64) -> Self {
        Self {
            command,
            command_headers: [0; 6],
            len: payload_len,
        }
    }

    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut buf = [0u8; HEADER_SIZE];
        buf[0..2].copy_from_slice(&self.command.to_le_bytes());
        buf[2..8].copy_from_slice(&self.command_headers);
        buf[8..16].copy_from_slice(&self.len.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8; HEADER_SIZE]) -> Self {
        Self {
            command: u16::from_le_bytes(buf[0..2].try_into().unwrap()),
            command_headers: buf[2..8].try_into().unwrap(),
            len: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ResponseHeader {
    pub status: u16,
    pub reply_type: u16,
    pub reply_headers: [u8; 4],
    pub len: u64,
}

impl ResponseHeader {
    pub fn new(status: u16, reply_type: u16, payload_len: u64) -> Self {
        Self {
            status,
            reply_type,
            reply_headers: [0; 4],
            len: payload_len,
        }
    }

    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut buf = [0u8; HEADER_SIZE];
        buf[0..2].copy_from_slice(&self.status.to_le_bytes());
        buf[2..4].copy_from_slice(&self.reply_type.to_le_bytes());
        buf[4..8].copy_from_slice(&self.reply_headers);
        buf[8..16].copy_from_slice(&self.len.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8; HEADER_SIZE]) -> Self {
        Self {
            status: u16::from_le_bytes(buf[0..2].try_into().unwrap()),
            reply_type: u16::from_le_bytes(buf[2..4].try_into().unwrap()),
            reply_headers: buf[4..8].try_into().unwrap(),
            len: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
        }
    }
}

pub fn encode_handshake(
    ver: u16,
    policy: FaultPolicy,
    enable_prefault: bool,
    regions: &[VmaRegion],
) -> Vec<u8> {
    let region_count = regions.len() as u16;
    let payload_len = regions.len() * REGION_SIZE;
    let mut header = RequestHeader::new(COMMAND_HANDSHAKE, payload_len as u64);
    let mut flags = 0u16;
    if policy == FaultPolicy::Copy {
        flags |= HANDSHAKE_FLAG_COPY;
    }
    if enable_prefault {
        flags |= HANDSHAKE_FLAG_PREFAULT;
    }
    header.command_headers[0..2].copy_from_slice(&ver.to_le_bytes());
    header.command_headers[2..4].copy_from_slice(&flags.to_le_bytes());
    header.command_headers[4..6].copy_from_slice(&region_count.to_le_bytes());

    let mut buf = Vec::with_capacity(HEADER_SIZE + payload_len);
    buf.extend_from_slice(&header.to_bytes());
    for r in regions {
        buf.extend_from_slice(&r.virt_addr.to_le_bytes());
        buf.extend_from_slice(&r.size.to_le_bytes());
        buf.extend_from_slice(&r.offset.to_le_bytes());
        buf.extend_from_slice(&r.fault_size.to_le_bytes());
        buf.extend_from_slice(&r.prot.to_le_bytes());
        buf.extend_from_slice(&r.flags.to_le_bytes());
    }
    buf
}

pub fn encode_stat_request() -> Vec<u8> {
    RequestHeader::new(COMMAND_STAT, 0).to_bytes().to_vec()
}

pub fn decode_stat_response(payload: &[u8]) -> Option<StatResponse> {
    if payload.len() != STAT_RESPONSE_SIZE {
        return None;
    }
    Some(StatResponse {
        size: u64::from_le_bytes(payload[0..8].try_into().unwrap()),
        block_size: u32::from_le_bytes(payload[8..12].try_into().unwrap()),
        flags: u32::from_le_bytes(payload[12..16].try_into().unwrap()),
    })
}

pub fn encode_fetch_request(offset: u64, len: u64) -> Vec<u8> {
    encode_range_request(COMMAND_FETCH, offset, len)
}

pub fn encode_fetch_legacy_request(offset: u64, len: u64) -> Vec<u8> {
    encode_range_request(COMMAND_FETCH_LEGACY, offset, len)
}

fn encode_range_request(command: u16, offset: u64, len: u64) -> Vec<u8> {
    let header = RequestHeader::new(command, FETCH_REQUEST_SIZE as u64);
    let mut buf = Vec::with_capacity(HEADER_SIZE + FETCH_REQUEST_SIZE);
    buf.extend_from_slice(&header.to_bytes());
    buf.extend_from_slice(&offset.to_le_bytes());
    buf.extend_from_slice(&len.to_le_bytes());
    buf
}

pub fn encode_probe_request() -> Vec<u8> {
    RequestHeader::new(COMMAND_PROBE, 0).to_bytes().to_vec()
}

pub fn decode_range_response(payload: &[u8]) -> Option<Vec<BlobRange>> {
    if !payload.len().is_multiple_of(RANGE_SIZE) {
        return None;
    }
    let mut ranges = Vec::with_capacity(payload.len() / RANGE_SIZE);
    for entry in payload.chunks_exact(RANGE_SIZE) {
        ranges.push(BlobRange {
            device_offset: u64::from_le_bytes(entry[0..8].try_into().unwrap()),
            blob_offset: u64::from_le_bytes(entry[8..16].try_into().unwrap()),
            len: u64::from_le_bytes(entry[16..24].try_into().unwrap()),
        });
    }
    Some(ranges)
}

pub(crate) fn recv_range_response(
    header: ResponseHeader,
    payload: Vec<u8>,
    fds: Vec<OwnedFd>,
) -> io::Result<(bool, Vec<BlobRange>, Vec<OwnedFd>)> {
    if header.status != STATUS_OK {
        return Err(io::Error::other("on-demand block server returned an error"));
    }
    if header.reply_type != REPLY_FD_RANGES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected reply type 0x{:04x}", header.reply_type),
        ));
    }
    let flags = u16::from_le_bytes(header.reply_headers[0..2].try_into().unwrap());
    let fd_count = u16::from_le_bytes(header.reply_headers[2..4].try_into().unwrap());
    let ranges = decode_range_response(&payload)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid FdRanges payload"))?;
    if ranges.len() != usize::from(fd_count) || ranges.len() != fds.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "FdRanges count mismatch: header={}, ranges={}, fds={}",
                fd_count,
                ranges.len(),
                fds.len()
            ),
        ));
    }
    Ok((flags & FD_RANGES_FLAG_MORE != 0, ranges, fds))
}

pub(crate) fn recv_legacy_response(sock: &UnixStream, buffer: &mut [u8]) -> io::Result<u64> {
    let (header, fds) = recv_response_header(sock, false)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "FETCH_LEGACY response is not available",
        )
    })?;
    if header.status != STATUS_OK {
        return Err(io::Error::other("on-demand block server returned an error"));
    }
    if header.reply_type != REPLY_LEGACY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected reply type 0x{:04x}", header.reply_type),
        ));
    }
    if !fds.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FETCH_LEGACY response must not carry file descriptors",
        ));
    }
    if header.len > buffer.len() as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FETCH_LEGACY response does not fit in buffer",
        ));
    }
    recv_exact(sock, &mut buffer[..header.len as usize], false)?;
    Ok(header.len)
}

pub(crate) fn recv_frame(sock: &UnixStream, nonblocking: bool) -> io::Result<Option<Frame>> {
    let Some((header, fds)) = recv_response_header(sock, nonblocking)? else {
        return Ok(None);
    };
    let mut payload = vec![0u8; header.len as usize];
    if !payload.is_empty() {
        recv_exact(sock, &mut payload, nonblocking)?;
    }
    Ok(Some((header, payload, fds)))
}

pub(crate) fn recv_response_header(
    sock: &UnixStream,
    nonblocking: bool,
) -> io::Result<Option<(ResponseHeader, Vec<OwnedFd>)>> {
    let mut header_buf = [0u8; HEADER_SIZE];
    let mut raw_fds = [0; MAX_RECV_FDS];
    let (read, fd_count) = match sock.recv_with_fd(&mut header_buf, &mut raw_fds) {
        Ok(v) => v,
        Err(err) if nonblocking && err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(err) => return Err(err),
    };
    let fds = raw_fds[..fd_count]
        .iter()
        .map(|fd| unsafe { OwnedFd::from_raw_fd(*fd) })
        .collect::<Vec<_>>();

    if read == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "UFFD peer closed while reading header",
        ));
    }
    if read < HEADER_SIZE {
        recv_exact(sock, &mut header_buf[read..], nonblocking)?;
    }

    Ok(Some((ResponseHeader::from_bytes(&header_buf), fds)))
}

fn recv_exact(sock: &UnixStream, buf: &mut [u8], nonblocking: bool) -> io::Result<()> {
    let mut offset = 0;
    while offset < buf.len() {
        let read = unsafe {
            libc::recv(
                sock.as_raw_fd(),
                buf[offset..].as_mut_ptr().cast::<libc::c_void>(),
                buf.len() - offset,
                0,
            )
        };
        if read < 0 {
            let err = io::Error::last_os_error();
            if nonblocking && err.kind() == io::ErrorKind::WouldBlock {
                std::thread::yield_now();
                continue;
            }
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "UFFD peer closed while reading frame",
            ));
        }
        offset += read as usize;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn encode_handshake_matches_wire_layout() {
        let frame = encode_handshake(UFFD_PROTOCOL_VERSION, FaultPolicy::Copy, true, &[region()]);
        let header = RequestHeader::from_bytes(frame[..HEADER_SIZE].try_into().unwrap());
        assert_eq!(header.command, COMMAND_HANDSHAKE);
        assert_eq!(header.len as usize, REGION_SIZE);
        assert_eq!(
            u16::from_le_bytes(header.command_headers[0..2].try_into().unwrap()),
            UFFD_PROTOCOL_VERSION
        );
        let flags = u16::from_le_bytes(header.command_headers[2..4].try_into().unwrap());
        assert_eq!(flags, HANDSHAKE_FLAG_COPY | HANDSHAKE_FLAG_PREFAULT);
        assert_eq!(
            u16::from_le_bytes(header.command_headers[4..6].try_into().unwrap()),
            1
        );
        assert_eq!(
            u64::from_le_bytes(frame[HEADER_SIZE..HEADER_SIZE + 8].try_into().unwrap()),
            0x1000
        );
    }

    #[test]
    fn decode_stat_response_payload() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0x1234_5678_u64.to_le_bytes());
        payload.extend_from_slice(&4096_u32.to_le_bytes());
        payload.extend_from_slice(&7_u32.to_le_bytes());

        let stat = decode_stat_response(&payload).unwrap();
        assert_eq!(stat.size, 0x1234_5678);
        assert_eq!(stat.block_size, 4096);
        assert_eq!(stat.flags, 7);
        assert!(decode_stat_response(&payload[..payload.len() - 1]).is_none());
    }

    #[test]
    fn decode_range_response_payload() {
        let mut payload = Vec::new();
        payload.extend_from_slice(&0x1000_u64.to_le_bytes());
        payload.extend_from_slice(&0x2000_u64.to_le_bytes());
        payload.extend_from_slice(&0x3000_u64.to_le_bytes());
        payload.extend_from_slice(&0x4000_u64.to_le_bytes());
        payload.extend_from_slice(&0x5000_u64.to_le_bytes());
        payload.extend_from_slice(&0x6000_u64.to_le_bytes());

        let ranges = decode_range_response(&payload).unwrap();
        assert_eq!(ranges.len(), 2);
        assert_eq!(ranges[0].device_offset, 0x1000);
        assert_eq!(ranges[0].blob_offset, 0x2000);
        assert_eq!(ranges[0].len, 0x3000);
        assert_eq!(ranges[1].device_offset, 0x4000);
        assert_eq!(ranges[1].blob_offset, 0x5000);
        assert_eq!(ranges[1].len, 0x6000);
        assert!(decode_range_response(&payload[..payload.len() - 1]).is_none());
    }
}
