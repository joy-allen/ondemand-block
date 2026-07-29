// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Lightweight client helpers for an external on-demand block service.
//!
//! This crate intentionally has no dependency on Nydus or Lepton internals. It
//! implements the Unix-socket + SCM_RIGHTS protocol, plus the tiny subset of
//! Linux userfaultfd operations needed by UFFD-backed clients.
//!
//! It provides two client-side entry points:
//!
//! - [`UffdBlock`] for service-managed userfaultfd page faults.
//! - [`DirectBlock`] for callers that fetch or probe fd-backed ranges directly.
//!
//! # Usage
//!
//! For service-managed page faults:
//!
//! 1. Create an [`UffdBlock`] with the service Unix socket path.
//! 2. Create a userfaultfd and register the guest memory VMAs.
//! 3. Call [`UffdBlock::handshake`] with the userfaultfd, VMA regions, fault
//!    policy, and prefault option.
//! 4. In zerocopy mode, poll [`UffdBlock::sock_fd`] and call
//!    [`UffdBlock::handle_response`] when the socket becomes readable.
//!
//! For caller-managed reads:
//!
//! 1. Create a [`DirectBlock`] with the service Unix socket path.
//! 2. Call [`DirectBlock::stat`] to query the block device size.
//! 3. Call [`DirectBlock::fetch_each`] or [`DirectBlock::probe_each`] to
//!    receive fd-backed ranges and consume each response batch.

mod block;
mod protocol;
pub mod uffd;

pub use block::{DirectBlock, UffdBlock};
pub use protocol::{
    decode_range_response, decode_stat_response, encode_fetch_request, encode_handshake,
    encode_probe_request, encode_stat_request, BlobRange, FaultPolicy, RequestHeader,
    ResponseHeader, StatResponse, VmaRegion, COMMAND_FETCH, COMMAND_HANDSHAKE, COMMAND_PROBE,
    COMMAND_STAT, FD_RANGES_FLAG_MORE, REPLY_FD_RANGES, REPLY_LEGACY, REPLY_STAT, STATUS_ERROR,
    STATUS_OK, UFFD_PROTOCOL_VERSION,
};
