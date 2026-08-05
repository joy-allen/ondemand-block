# Changelog

## Unreleased

- Add the initial `UffdBlock` client helper.
- Add encode/decode helpers for the stateful on-demand block wire protocol.
- Add handshake acknowledgements, effective UFFD modes, and optional backing
  file descriptors.
- Add synchronous managed-mode region updates.
- Add customized response handlers and an explicit default zero-copy handler.
- Add minimal Linux userfaultfd libc wrappers used by UFFD-backed clients.
