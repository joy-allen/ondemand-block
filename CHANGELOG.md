# Changelog

## Unreleased

- Add the initial `UffdBlock` and `DirectBlock` client helpers.
- Add encode/decode helpers for the on-demand block wire protocol.
- Add `DirectBlock::fetch_legacy` for inline data and shared backing responses.
- Add minimal Linux userfaultfd libc wrappers used by UFFD-backed clients.
