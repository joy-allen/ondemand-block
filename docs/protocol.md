# On-demand Block Protocol

The on-demand block protocol lets a client obtain fd-backed ranges from an
external service. It is designed for block-like address spaces that are
restored, fetched, or mapped lazily.

The transport is an `AF_UNIX`, `SOCK_STREAM` socket. File descriptors are
transferred with `SCM_RIGHTS` on the same socket as the binary protocol
messages. All multi-byte fields are little-endian.

Stateful clients transfer a registered userfaultfd and receive asynchronous
file-backed ranges. Stateless clients query metadata or explicitly fetch
ranges. These are client usage models; the server accepts valid requests in
any order.

## Common headers

| Offset | Size | Request field | Response field |
|---:|---:|---|---|
| 0 | 2 | `command: u16` | `status: u16` |
| 2 | 2 | command-specific | `reply_type: u16` |
| 4 | 4 | command-specific | reply-specific |
| 8 | 8 | `length: u64` | `length: u64` |

`length` is the payload length and excludes the header and FDs.

| Value | Command |
|---:|---|
| `0x0a` | `Handshake` |
| `0x0b` | `Stat` |
| `0x0c` | `Fetch` |
| `0x0d` | `Probe` |
| `0x0e` | `FetchLegacy` |
| `0x0f` | `AddRegion` |
| `0x10` | `RemoveRegion` |

| Value | Reply type |
|---:|---|
| `0` | `Legacy` |
| `1` | `FdRanges` |
| `2` | `Stat` |

## Address model

The service exposes a flattened block address space. `FdRanges` responses use
`device_offset` to identify the offset in this flattened address space.

For fd-backed data, each returned range also carries:

- `file_offset`: offset inside the attached FD.
- `length`: byte length of the range.

The number of attached FDs must match the number of returned ranges. Each FD
corresponds to the range at the same index.

## Handshake

| Request offset | Size | Field |
|---:|---:|---|
| 0 | 2 | `command = Handshake` |
| 2 | 2 | `version: u16` |
| 4 | 1 | `flags: u8` |
| 5 | 1 | `uffd_modes: u8` |
| 6 | 2 | `region_count: u16` |
| 8 | 8 | `length = region_count * 48` |

| Flag bit | Name | Meaning |
|---:|---|---|
| 0 | `MANAGED` | Server handles UFFD faults directly |
| 1 | `PREFAULT` | Server may proactively prepare ranges |
| 2 | `ACK_REQUIRED` | Server returns an empty Legacy response |
| 3 | `BACKING_FDS` | The request carries one backing FD per region |
| 4–7 | Reserved | Zero |

| UFFD mode bit | Name | Meaning |
|---:|---|---|
| 0 | `MISSING` | Regions are registered in UFFD missing mode |
| 1 | `WP` | Regions are registered in UFFD write-protect mode |
| 2 | `WP_ASYNC` | UFFD write protection operates asynchronously |
| 3–7 | Reserved | Zero |

`uffd_modes` describes the effective UFFD configuration established by the
client. It does not negotiate Linux UFFD features. `WP_ASYNC` is used with
`WP`.

Each 48-byte payload entry describes one registered region.

| Offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `host_addr: u64` |
| 8 | 8 | `length: u64` |
| 16 | 8 | `device_offset: u64` |
| 24 | 8 | `fault_size: u64` |
| 32 | 4 | `prot: i32` |
| 36 | 4 | `flags: i32` |
| 40 | 8 | `backing_offset: u64` |

The first attached FD is the userfaultfd. When `BACKING_FDS` is set, it is
followed by `region_count` backing FDs. Backing FD `i` corresponds to region
`i`, even when multiple regions use the same underlying file.

`backing_offset` is the start of the region in its corresponding backing FD.
For an address in the client VMA, the file offset is:

| Value | Calculation |
|---|---|
| Backing file offset | `backing_offset + address - host_addr` |

`backing_offset` is ignored when `BACKING_FDS` is clear.

When `ACK_REQUIRED` is clear, a successful handshake has no response and the
server closes the socket on failure. When it is set, the server returns an
empty Legacy `Ok` after it has accepted the FDs and is ready to handle the
session. It returns an empty Legacy `Error`, or closes the socket, on failure.
The acknowledgement precedes any asynchronous `FdRanges` response.

When `MANAGED` is set, the server handles UFFD faults directly; the current
implementation uses `UFFDIO_COPY`. When it is clear, the server sends
asynchronous `FdRanges` responses for customized client processing; the
current client maps those ranges to provide a zero-copy path.

## AddRegion

AddRegion has zeroed command headers and one 48-byte Region payload using the
Handshake layout.

| Session flag | Attached FDs |
|---|---|
| `BACKING_FDS` clear | None |
| `BACKING_FDS` set | One backing FD for the added region |

The region is keyed by `host_addr`. The server returns an empty Legacy `Ok`
after adding or updating the region. It returns an empty Legacy `Error`, or
closes the socket, on failure.

## RemoveRegion

RemoveRegion has zeroed command headers, no FDs, and a 16-byte payload.

| Payload offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `host_addr: u64` |
| 8 | 8 | `length: u64` |

The server removes the region matching `host_addr` and `length`, and closes its
backing FD, if any. Partial region removal is not currently supported; the
length field leaves room for that extension. Removing an unknown region is
successful, making the request idempotent. The server returns an empty Legacy
`Ok` on success and an empty Legacy `Error`, or closes the socket, on failure.

## Stat

The Stat request has zeroed command headers, no payload, and no FDs.

| Response offset | Size | Field |
|---:|---:|---|
| 0 | 2 | `status = Ok` |
| 2 | 2 | `reply_type = Stat` |
| 4 | 4 | Reserved, zero |
| 8 | 8 | `length = 16` |

| Payload offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `size: u64` |
| 8 | 4 | `block_size: u32` |
| 12 | 4 | `flags: u32` |

## Fetch

The Fetch request has zeroed command headers and a 16-byte payload.

| Payload offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `device_offset: u64` |
| 8 | 8 | `length: u64` |

The server makes the complete requested range locally available and returns
one or more `FdRanges` responses.

## Probe

The Probe request has zeroed command headers, no payload, and no FDs. It
returns ranges already available locally without fetching missing data. An
empty `FdRanges` result is valid.

## FetchLegacy

FetchLegacy uses the same 16-byte payload as Fetch and returns one Legacy
response. An empty successful response means the data is ready in an existing
shared backing.

## Legacy

Legacy responses have zeroed reply headers and carry no FDs.

| Response | Meaning |
|---|---|
| `Ok`, non-empty payload | Inline data |
| `Ok`, empty payload | Success without inline data |
| `Error`, empty payload | Request failed |

## FdRanges

| Response offset | Size | Field |
|---:|---:|---|
| 0 | 2 | `status = Ok` |
| 2 | 2 | `reply_type = FdRanges` |
| 4 | 2 | `flags: u16` |
| 6 | 2 | `fd_count: u16` |
| 8 | 8 | `length = fd_count * 24` |

| Flag bit | Name | Meaning |
|---:|---|---|
| 0 | `MORE` | Another batch for the same logical result follows |
| 1–15 | Reserved | Zero |

Each 24-byte payload entry corresponds to the FD at the same index.

| Payload offset | Size | Field |
|---:|---:|---|
| 0 | 8 | `device_offset: u64` |
| 8 | 8 | `file_offset: u64` |
| 16 | 8 | `length: u64` |

The entry count, `fd_count`, and SCM_RIGHTS FD count must match. `MORE=0`
marks the final batch.

## Errors and client usage

| Field | Stateless error value |
|---|---|
| `status` | `Error` |
| `reply_type` | `Legacy` |
| `reply_headers` | Zero |
| `length` | Zero |

The server does not enforce stateful or stateless connection modes. Stat can
be queried at any time because it has a distinct reply type. Clients should
not mix asynchronous stateful ranges with Fetch or Probe, or pipeline multiple
range-returning requests, because `FdRanges` has no request identifier.
