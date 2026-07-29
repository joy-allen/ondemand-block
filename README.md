# ondemand-block

`ondemand-block` provides lightweight Rust client helpers for an external
on-demand block service.

The protocol uses Unix sockets to return fd-backed ranges or inline data. It is
intended for VMMs, userfaultfd handlers, and block backends that want to fetch
or map data lazily from an external process.

## Client modes

- `UffdBlock`: sends a userfaultfd to the service and lets the service resolve
  page faults. In zerocopy mode, the client handles range responses by mapping
  returned fds into the registered VMA.
- `DirectBlock`: does not transfer a userfaultfd. The caller can consume
  fd-backed ranges with `fetch` or `probe`, or fetch inline data with
  `fetch_legacy`.

## Usage

### Service-managed userfaultfd faults

`UffdBlock` is used when the service should participate in userfaultfd fault
handling. The caller creates and registers the userfaultfd, then sends it to the
service during handshake.

```rust,ignore
use ondemand_block::{FaultPolicy, UffdBlock, VmaRegion};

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
}];

block.handshake(uffd, regions, FaultPolicy::Zerocopy, false)?;

// In zerocopy mode, poll block.sock_fd() and handle range responses when the
// socket becomes readable.
while wait_for_readable(block.sock_fd())? {
    block.handle_response()?;
}
```

In `FaultPolicy::Copy` mode, the service resolves faults directly and the
client does not need to call `handle_response()`.

### Caller-managed range fetching

`DirectBlock` is used when the caller wants to resolve reads itself, for example
from its own userfaultfd handler or from a block device request path.

```rust,ignore
use ondemand_block::DirectBlock;

let block = DirectBlock::new("/run/ondemand-block.sock")?;
let stat = block.stat()?;

block.fetch_each(offset, len, |ranges, fds| {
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
