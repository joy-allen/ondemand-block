# ondemand-block

`ondemand-block` provides lightweight Rust client helpers for an external
on-demand block service.

The protocol uses Unix sockets and SCM_RIGHTS to return fd-backed ranges. It is
intended for VMMs, userfaultfd handlers, and block backends that want to fetch
or map data lazily from an external process.

## Client modes

- `UffdBlock`: sends a userfaultfd to the service and lets the service resolve
  page faults. In zerocopy mode, the client handles range responses by mapping
  returned fds into the registered VMA.
- `DirectBlock`: does not transfer a userfaultfd. The caller requests ranges
  with `fetch` or `probe` and consumes returned fds directly.

## Status

Experimental. The existing request semantics are intended to remain stable, but
the wire format may still evolve before a community-owned protocol is finalized.

## Documentation

- [`docs/protocol.md`](docs/protocol.md) describes the on-demand block protocol.
- Rust API documentation is available through `cargo doc`.

## License

Apache-2.0.
