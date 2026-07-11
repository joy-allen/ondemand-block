# On-demand Block Protocol

The on-demand block protocol lets a client obtain fd-backed ranges from an
external service. It is designed for block-like address spaces that are restored,
fetched, or mapped lazily.

The transport is a Unix stream socket. File descriptors are transferred with
SCM_RIGHTS on the same socket as the binary protocol messages.

## Common frame

Every message starts with a fixed-size header:

- `magic`: protocol magic.
- `flags`: message flags.
- `msg_type`: request or response type.
- `cookie`: reserved for future correlation or extension.
- `len`: payload length in bytes.

Unknown non-zero `flags` or `cookie` values should be treated as protocol
extensions unless the message type explicitly defines stricter validation.

## Address model

The service exposes a flattened block address space. Range responses use
`device_offset` to identify the offset in this flattened address space.

For fd-backed data, each returned range also carries:

- `blob_offset`: offset inside the attached fd.
- `len`: byte length of the range.

The number of attached fds must match the number of returned ranges. Each fd
corresponds to the range at the same index.

## UFFD handshake

`HANDSHAKE` is used by clients that want the service to participate in
userfaultfd-based fault handling.

The client sends:

- protocol version.
- fault policy.
- prefault option.
- VMA regions.
- the userfaultfd through SCM_RIGHTS.

Each VMA region describes:

- `virt_addr`: host virtual address of the mapped VMA.
- `size`: VMA size.
- `offset`: flattened device offset represented by the VMA start.
- `fault_size`: expected fault granularity.
- `prot`: mmap protection flags.
- `flags`: mmap flags used by zerocopy clients.

In copy mode, the service resolves faults itself. In zerocopy mode, the service
sends `RANGE_RESPONSE` messages and the client maps the returned fd ranges into
the registered VMA.

## Stateless requests

Stateless requests are useful when the client wants to resolve reads or
userfaultfd events by itself.

### STAT

`STAT` has an empty payload.

The service replies with `STAT_RESPONSE`:

- `size`: total flattened device size.
- `block_size`: preferred block size.
- `flags`: reserved service flags.

### FETCH

`FETCH` requests the ranges backing a specific flattened address interval.

Payload:

- `offset`: flattened device offset.
- `len`: requested byte length.

The service replies with one or more `RANGE_RESPONSE` messages. A response with
the `NEXT` flag means more batches follow. A response without `NEXT` terminates
the request.

### PROBE

`PROBE` has an empty payload and asks the service for ranges that are already
locally available.

The response batching rules are the same as `FETCH`.

## RANGE_RESPONSE

`RANGE_RESPONSE` returns a batch of fd-backed ranges.

Payload:

- `range_count`: number of range entries.
- repeated range entries:
  - `device_offset`
  - `blob_offset`
  - `len`

The response may carry zero ranges. For multi-batch responses, `NEXT` indicates
that the client should continue receiving subsequent `RANGE_RESPONSE` messages.
