# ondemand-block

`ondemand-block` provides lightweight Rust client helpers for an external
on-demand block service.

The protocol uses Unix sockets to transfer a userfaultfd and optionally return
fd-backed ranges. It is intended for VMMs that delegate userfaultfd handling
to an external process.

`UffdBlock` sends a userfaultfd to the service. In managed mode, the service
handles faults directly, currently with UFFDIO_COPY. In customized mode, the
client handles range responses, currently by mapping returned fds into the
registered VMA for zero-copy access.

## Usage

### Userfaultfd fault handling

`UffdBlock` is used when the service should participate in userfaultfd fault
handling. The caller creates and registers the userfaultfd, then sends it to the
service during handshake.

```rust,ignore
use ondemand_block::{
    UffdBlock, VmaRegion, UFFD_MODE_MISSING,
};

let mut block = UffdBlock::new("/run/ondemand-block.sock")?;

// Caller-created userfaultfd and registered VMA layout.
let uffd = create_and_register_userfaultfd(&guest_memory)?;
let regions = vec![VmaRegion {
    virt_addr,
    size,
    offset: 0,
    fault_size: 4096,
    prot,
    flags,
    backing_offset: 0,
}];

block.handshake(uffd, regions, 0, UFFD_MODE_MISSING, &[])?;

// In customized mode, poll block.sock_fd() and handle range responses when
// the socket becomes readable.
while wait_for_readable(block.sock_fd())? {
    block.handle_response_zerocopy()?;
}
```

When `HANDSHAKE_FLAG_MANAGED` is set, the service handles faults directly,
currently with UFFDIO_COPY, and the client does not handle asynchronous
responses.

For a different customized strategy, pass a handler to `handle_response()`:

```rust,ignore
block.handle_response(|has_next, ranges, fds| {
    process_ranges(has_next, ranges, fds)
})?;
```

Handshake behavior is selected directly with protocol flags:

```rust,ignore
use ondemand_block::{
    HANDSHAKE_FLAG_ACK_REQUIRED, HANDSHAKE_FLAG_BACKING_FDS,
    HANDSHAKE_FLAG_MANAGED,
};

block.handshake(
    uffd,
    regions,
    HANDSHAKE_FLAG_MANAGED
        | HANDSHAKE_FLAG_ACK_REQUIRED
        | HANDSHAKE_FLAG_BACKING_FDS,
    UFFD_MODE_MISSING,
    &backing_fds,
)?;
```

Each raw fd in `backing_fds` corresponds to the region at the same index.
`VmaRegion::backing_offset` identifies where that region begins in its backing
file.

Managed sessions can update their registered layout with
`add_region(region, backing_fd)` and `remove_region(host_addr, length)`. These
methods wait for a Legacy acknowledgement and are unavailable in customized
mode, where asynchronous range responses share the socket. The current
customized handler implements a zero-copy mmap path.

## Status

Experimental. The existing request semantics are intended to remain stable, but
the wire format may still evolve before a community-owned protocol is finalized.

## Documentation

- [`docs/protocol.md`](docs/protocol.md) describes the on-demand block protocol.
- Rust API documentation is available through `cargo doc`.

## License

Apache-2.0.
