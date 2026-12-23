# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.1.3] - 2026-12-23

### Changed

- The type-13 layout and inline stored LZBITMAP blocks are confirmed against
  files macOS 26.3 wrote; their PROVISIONAL notes are lifted

## [0.1.2] - 2026-12-18

### Added

- Decode LZBITMAP, decmpfs types 13 and 14, with `apple-lzbitmap`, instead of
  reporting `Unsupported`. Slack after a stream's end chunk is ignored; a
  stored block opens with a byte whose low nibble is `0xf`. Type 14 is checked
  against two real cryptexes; type 13's layout is provisional, no fixture holds
  one

## [0.1.1] - 2026-12-04

### Fixed

- Cap buffers pre-sized from the header's `uncompressed_size`. The inline zlib,
  LZVN and LZFSE paths and the resource-fork readers allocated
  `vec![0u8; n]` / `Vec::with_capacity(n)` straight from the untrusted size
  field, so a crafted header forced a multi-gigabyte allocation before any byte
  was decoded. Buffers now start from a capped hint and grow to the size the
  decoder actually produces.
- Stop zlib and LZFSE decoding one byte past the declared size, inline and in
  resource forks. A small payload declaring a few bytes could otherwise
  inflate to gigabytes before the length check, which also slipped past the
  in-memory limits of `apfs` and `hfsplus`.

## [0.1.0] - 2026-09-19

### Added

- Initial release: decode Apple `decmpfs` transparent filesystem compression
- `Header::parse` reads the `com.apple.decmpfs` attribute header;
  `Header::storage` reports whether the payload is inline, in the resource
  fork, dataless or of an unrecognised type, so callers fetch a resource fork
  only when one is needed
- `decompress` handles inline types 1, 3, 7, 9 and 11 and resource-fork types
  4, 8, 10 and 12, across zlib, LZVN, LZFSE and stored blocks
- LZBITMAP (types 13 and 14) and dataless files report distinct errors rather
  than being decoded wrongly
- `XattrKind` and `classify_xattr` tell a compression attribute apart from a
  user one. `com.apple.ResourceFork` is only machinery on a compressed file —
  on an uncompressed one it is user data, which is why a name alone cannot
  decide
- Ignored tests in `tests/real_fixtures.rs` decode fixtures captured from a
  real macOS filesystem; that file documents the layout they expect
