# ondemand-block

`ondemand-block` provides lightweight Rust client helpers for an external
on-demand block service.

The protocol uses Unix sockets to return fd-backed ranges or inline data. It is
intended for VMMs, userfaultfd handlers, and block backends that want to fetch
or map data lazily from an external process.

## Client modes

- `UffdBlock`: sends a userfaultfd to the service. In managed mode, the service
  handles faults directly, currently with UFFDIO_COPY. In customized mode, the
  client handles range responses, currently by mapping returned fds into the
  registered VMA for zero-copy access.
- `DirectBlock`: does not transfer a userfaultfd. The caller can consume
  fd-backed ranges with `fetch` or `probe`, or fetch inline data with
  `fetch_legacy`.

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

// Optional: query the flattened block device size before handing the socket to
// an event loop.
let stat = block.stat()?;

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

### Caller-managed range fetching

`DirectBlock` is used when the caller wants to resolve reads itself, for example
from its own userfaultfd handler or from a block device request path.

```rust,ignore
use ondemand_block::DirectBlock;

let block = DirectBlock::new("/run/ondemand-block.sock")?;
let stat = block.stat()?;

block.fetch_each(offset, len, |_has_next, ranges, fds| {
    for (range, fd) in ranges.iter().zip(fds.iter()) {
        // Read from `fd` at `range.blob_offset`, or mmap the returned fd-backed
        // range into the caller-managed address space.
        consume_range(range, fd)?;
    }
    Ok(())
})?;
```

`probe_each()` has the same batching behavior as `fetch_each()`, but only
returns ranges that are already locally available.

For a service that returns inline data or prepares an existing shared backing:

```rust,ignore
let mut data = vec![0; len as usize];
let received = block.fetch_legacy(offset, len, &mut data)?;
if received == 0 {
    consume_shared_backing(offset, len)?;
} else {
    consume_inline(&data[..received as usize])?;
}
```

## Status

Experimental. The existing request semantics are intended to remain stable, but
the wire format may still evolve before a community-owned protocol is finalized.

## Documentation

- [`docs/protocol.md`](docs/protocol.md) describes the on-demand block protocol.
- Rust API documentation is available through `cargo doc`.

## License

Apache-2.0.
