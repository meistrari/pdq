# Changelog

## Unreleased

- Added `PdfBytesDocument` for repeated page extraction from a borrowed PDF
  using a single page index. Documented ownership, ordering, decryption,
  repair and memory use for the [Rust byte APIs](README.md#working-with-pdf-bytes).
- Standardized count and split source labels on `<memory:0>`, matching the
  first merge input. In-memory split and merge reject individual outputs
  of 4 GiB or more to prevent invalid cross-reference offsets.
- Removed the file mapping dependency from targets without a mapping
  backend, including `wasm32-unknown-unknown`.
- Fixed builds that use pdq as a Git or path dependency outside this
  workspace by resolving the bundled lopdf parser directly.
- Byte readers retry damaged metadata and out-of-bounds object offsets.
  They reject inconsistent encrypted cross-references that could otherwise
  silently drop a page or its contents.
