# Changelog

## Unreleased

- Add the initial `UffdBlock` and `DirectBlock` client helpers.
- Add encode/decode helpers for the on-demand block wire protocol.
- Add `DirectBlock::fetch_legacy` for inline data and shared backing responses.
- Add handshake acknowledgements, effective UFFD modes, and optional backing
  file descriptors.
- Add synchronous managed-mode region updates.
- Add customized response handlers and an explicit default zero-copy handler.
- Add minimal Linux userfaultfd libc wrappers used by UFFD-backed clients.
