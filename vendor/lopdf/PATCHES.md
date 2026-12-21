# Local lopdf patch

Source: crates.io `lopdf` 0.43.0 (MIT; see LICENSE).
The source, examples and tests are copied unchanged except for the patches below.

In `src/parser/mod.rs`, `stream()` now accepts PDF whitespace between the
`/Length`-delimited payload and `endstream`, instead of only one optional EOL.
Scanner PDFs can indent `endstream` with a tab. Previously stream recognition
failed, the indirect-object parser accepted just the dictionary, and pdq copied
an object without its drawing commands. The operation succeeded with blank pages.

The declared payload length is still authoritative: no payload bytes are trimmed
or scanned for keywords. `tests/split_merge.rs` in pdq verifies preservation of
stream bytes and rendered output, including direct and indirect lengths.

The parser also exposes `Content::decode_strict_for_each` so pdq can scan
resource names one operation at a time without retaining a full operation
list. The registry version of lopdf 0.43.0 lacks this method. The direct
path dependency keeps this API available to Git and path consumers, whose
workspace roots do not inherit pdq's `[patch.crates-io]` table.

Remove the direct path and patch override when adopting an upstream release
with both changes.
