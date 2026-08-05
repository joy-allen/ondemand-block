// Copyright (C) 2026 Ant Group. All rights reserved.
//
// SPDX-License-Identifier: Apache-2.0

//! Lightweight client helpers for an external on-demand block service.
//!
//! This crate intentionally has no dependency on Nydus or Lepton internals. It
//! implements the Unix-socket + SCM_RIGHTS protocol, plus the tiny subset of
//! Linux userfaultfd operations needed by UFFD-backed clients.
//!
//! It provides [`UffdBlock`] for external-service-assisted userfaultfd page
//! faults.
//!
//! # Usage
//!
//! For UFFD-backed page faults:
//!
//! 1. Create an [`UffdBlock`] with the service Unix socket path.
//! 2. Create a userfaultfd and register the guest memory VMAs.
//! 3. Call [`UffdBlock::handshake`] with the userfaultfd, VMA regions,
//!    handshake flags, effective UFFD modes, and optional backing FDs.
//! 4. In customized mode, poll [`UffdBlock::sock_fd`] and call
//!    [`UffdBlock::handle_response`] with a custom handler, or use
//!    [`UffdBlock::handle_response_zerocopy`].
//!
mod block;
mod protocol;
pub mod uffd;

pub use block::UffdBlock;
pub use protocol::{
    decode_range_response, encode_add_region, encode_handshake, encode_remove_region, BlobRange,
    RequestHeader, ResponseHeader, VmaRegion, COMMAND_ADD_REGION, COMMAND_HANDSHAKE,
    COMMAND_REMOVE_REGION, FD_RANGES_FLAG_MORE, HANDSHAKE_FLAG_ACK_REQUIRED,
    HANDSHAKE_FLAG_BACKING_FDS, HANDSHAKE_FLAG_MANAGED, HANDSHAKE_FLAG_PREFAULT, REPLY_FD_RANGES,
    REPLY_LEGACY, STATUS_ERROR, STATUS_OK, UFFD_MODE_MISSING, UFFD_MODE_WP, UFFD_MODE_WP_ASYNC,
    UFFD_PROTOCOL_VERSION,
};
