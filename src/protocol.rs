// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Minimal subset of the UFFD service binary protocol.

use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

use sendfd::RecvWithFd;

pub const UFFD_MAGIC: u32 = 0x5546_4644;
pub const UFFD_PROTOCOL_VERSION: u16 = 1;

pub const MSG_HANDSHAKE: u16 = 0x01;
pub const MSG_STAT_REQUEST: u16 = 0x02;
pub const MSG_FETCH_REQUEST: u16 = 0x03;
pub const MSG_PROBE_REQUEST: u16 = 0x04;

pub const MSG_RANGE_RESPONSE: u16 = 0x81;
pub const MSG_STAT_RESPONSE: u16 = 0x82;

pub const RANGE_RESPONSE_FLAG_NEXT: u16 = 1 << 0;

pub const HANDSHAKE_FLAG_COPY: u8 = 0x01;
pub const HANDSHAKE_FLAG_PREFAULT: u8 = 0x02;

pub const HEADER_SIZE: usize = 20;
pub const REGION_SIZE: usize = 40;
pub const RANGE_SIZE: usize = 24;
pub const FETCH_REQUEST_SIZE: usize = 16;
pub const STAT_RESPONSE_SIZE: usize = size_of::<u64>() + 2 * size_of::<u32>();

const HANDSHAKE_PREFIX_SIZE: usize = size_of::<u16>() + 2 * size_of::<u8>();
const RANGE_COUNT_SIZE: usize = size_of::<u32>();
const MAX_RECV_FDS: usize = 64;

pub(crate) type Frame = (Header, Vec<u8>, Vec<OwnedFd>);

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
pub struct Header {
    pub magic: u32,
    pub flags: u16,
    pub msg_type: u16,
    pub cookie: u64,
    pub len: u32,
}

impl Header {
    pub fn new(msg_type: u16, payload_len: u32) -> Self {
        Self {
            magic: UFFD_MAGIC,
            flags: 0,
            msg_type,
            cookie: 0,
            len: payload_len,
        }
    }

    pub fn to_bytes(&self) -> [u8; HEADER_SIZE] {
        let mut buf = [0u8; HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.magic.to_le_bytes());
        buf[4..6].copy_from_slice(&self.flags.to_le_bytes());
        buf[6..8].copy_from_slice(&self.msg_type.to_le_bytes());
        buf[8..16].copy_from_slice(&self.cookie.to_le_bytes());
        buf[16..20].copy_from_slice(&self.len.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8; HEADER_SIZE]) -> Self {
        Self {
            magic: u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            flags: u16::from_le_bytes(buf[4..6].try_into().unwrap()),
            msg_type: u16::from_le_bytes(buf[6..8].try_into().unwrap()),
            cookie: u64::from_le_bytes(buf[8..16].try_into().unwrap()),
            len: u32::from_le_bytes(buf[16..20].try_into().unwrap()),
        }
    }
}

pub fn encode_handshake(
    ver: u16,
    policy: FaultPolicy,
    enable_prefault: bool,
    regions: &[VmaRegion],
) -> Vec<u8> {
    let payload_len = HANDSHAKE_PREFIX_SIZE + regions.len() * REGION_SIZE;
    let header = Header::new(MSG_HANDSHAKE, payload_len as u32);

    let mut flags = 0u8;
    if policy == FaultPolicy::Copy {
        flags |= HANDSHAKE_FLAG_COPY;
    }
    if enable_prefault {
        flags |= HANDSHAKE_FLAG_PREFAULT;
    }

    let mut buf = Vec::with_capacity(HEADER_SIZE + payload_len);
    buf.extend_from_slice(&header.to_bytes());
    buf.extend_from_slice(&ver.to_le_bytes());
    buf.push(flags);
    buf.push(regions.len() as u8);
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
    Header::new(MSG_STAT_REQUEST, 0).to_bytes().to_vec()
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
    let header = Header::new(MSG_FETCH_REQUEST, FETCH_REQUEST_SIZE as u32);
    let mut buf = Vec::with_capacity(HEADER_SIZE + FETCH_REQUEST_SIZE);
    buf.extend_from_slice(&header.to_bytes());
    buf.extend_from_slice(&offset.to_le_bytes());
    buf.extend_from_slice(&len.to_le_bytes());
    buf
}

pub fn encode_probe_request() -> Vec<u8> {
    Header::new(MSG_PROBE_REQUEST, 0).to_bytes().to_vec()
}

pub fn decode_range_response(payload: &[u8]) -> Option<Vec<BlobRange>> {
    if payload.len() < RANGE_COUNT_SIZE {
        return None;
    }

    let range_count = u32::from_le_bytes(payload[..RANGE_COUNT_SIZE].try_into().unwrap()) as usize;
    let expected_len = RANGE_COUNT_SIZE + range_count * RANGE_SIZE;
    if payload.len() != expected_len {
        return None;
    }

    let mut ranges = Vec::with_capacity(range_count);
    let mut off = RANGE_COUNT_SIZE;
    for _ in 0..range_count {
        ranges.push(BlobRange {
            device_offset: u64::from_le_bytes(payload[off..off + 8].try_into().unwrap()),
            blob_offset: u64::from_le_bytes(payload[off + 8..off + 16].try_into().unwrap()),
            len: u64::from_le_bytes(payload[off + 16..off + 24].try_into().unwrap()),
        });
        off += RANGE_SIZE;
    }
    Some(ranges)
}

pub(crate) fn recv_range_response(
    header: Header,
    payload: Vec<u8>,
    fds: Vec<OwnedFd>,
) -> io::Result<(Vec<BlobRange>, Vec<OwnedFd>)> {
    if header.msg_type != MSG_RANGE_RESPONSE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected UFFD response type 0x{:04x}", header.msg_type),
        ));
    }
    let ranges = decode_range_response(&payload)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid RANGE_RESPONSE"))?;
    if ranges.len() != fds.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "RANGE response fd count {} != range count {}",
                fds.len(),
                ranges.len()
            ),
        ));
    }
    Ok((ranges, fds))
}

pub(crate) fn recv_frame(sock: &UnixStream, nonblocking: bool) -> io::Result<Option<Frame>> {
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

    let header = Header::from_bytes(&header_buf);
    if header.magic != UFFD_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid UFFD magic 0x{:08x}", header.magic),
        ));
    }

    let mut payload = vec![0u8; header.len as usize];
    if !payload.is_empty() {
        recv_exact(sock, &mut payload, nonblocking)?;
    }
    Ok(Some((header, payload, fds)))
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
        let header = Header::from_bytes(frame[..HEADER_SIZE].try_into().unwrap());
        assert_eq!(header.magic, UFFD_MAGIC);
        assert_eq!(header.msg_type, MSG_HANDSHAKE);
        assert_eq!(header.len as usize, HANDSHAKE_PREFIX_SIZE + REGION_SIZE);

        let payload = &frame[HEADER_SIZE..];
        assert_eq!(
            u16::from_le_bytes(payload[0..2].try_into().unwrap()),
            UFFD_PROTOCOL_VERSION
        );
        assert_eq!(payload[2] & HANDSHAKE_FLAG_COPY, HANDSHAKE_FLAG_COPY);
        assert_eq!(
            payload[2] & HANDSHAKE_FLAG_PREFAULT,
            HANDSHAKE_FLAG_PREFAULT
        );
        assert_eq!(payload[3], 1);

        let region = &payload[HANDSHAKE_PREFIX_SIZE..];
        assert_eq!(u64::from_le_bytes(region[0..8].try_into().unwrap()), 0x1000);
        assert_eq!(
            u64::from_le_bytes(region[8..16].try_into().unwrap()),
            0x2000
        );
        assert_eq!(
            u64::from_le_bytes(region[16..24].try_into().unwrap()),
            0x3000
        );
        assert_eq!(
            u64::from_le_bytes(region[24..32].try_into().unwrap()),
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
        payload.extend_from_slice(&2_u32.to_le_bytes());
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
