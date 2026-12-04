# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.5.0] - 2026-12-04

### Added

- `XarArchive::set_max_file_size`, `max_file_size` and `DEFAULT_MAX_FILE_SIZE`
  (4 GiB): the largest entry `read_file` buffers in memory. An entry declaring
  more is rejected with `XarError::OutputTooLarge` before the heap is read.
  `read_file_to` streams and is not limited.

### Changed

- **Breaking:** `read_file` is now bounded by default. Archives start with a
  4 GiB limit (`DEFAULT_MAX_FILE_SIZE`); raise it with
  `set_max_file_size(Some(n))` or disable it with `set_max_file_size(None)`.
- **Breaking:** new `XarError::OutputTooLarge` variant.
- **Breaking:** `PkgReader::distribution` and `package_info` refuse documents
  over 16 MiB (`pkg::MAX_METADATA_SIZE`), or over the archive's limit if that
  is lower, with `XarError::OutputTooLarge`.

### Fixed

- Reject `<file>` nesting deeper than 1024 levels. Paths repeat their
  ancestors', so a small, deeply nested TOC cost quadratic time and memory the
  moment an archive was opened.

- Cap the declared uncompressed TOC length. The TOC decompresses into a buffer
  bounded only by the header's `toc_uncompressed_len`, so a crafted header plus
  a zlib bomb within the compressed TOC extent could inflate to gigabytes in
  memory the moment an archive was opened. `parse_toc` now rejects a declared
  length above a 64 MiB limit before decoding.

## [0.4.2] - 2026-09-10

### Changed

- Upgraded `base64` to 0.23, deduplicating it against the copy `plist` pulls in

## [0.4.1] - 2026-09-07

### Security

- Upgraded `quick-xml` from 0.37 to 0.42, which patches two advisories that
  affect every version below 0.41:
  - [RUSTSEC-2026-0194](https://rustsec.org/advisories/RUSTSEC-2026-0194)
    (high) — quadratic run time when checking a start tag for duplicate
    attribute names. Reachable here: the TOC is attacker-supplied and its
    decompressed size is bounded only by the length its own header declares,
    so a tag carrying a very large number of attributes could stall parsing
  - [RUSTSEC-2026-0195](https://rustsec.org/advisories/RUSTSEC-2026-0195)
    (high) — unbounded namespace-declaration allocation in `NsReader`. Not
    reachable, since this crate uses `Reader` rather than `NsReader`

### Fixed

- Entity references in TOC text are still resolved. quick-xml 0.42 reports
  `&amp;` and `&#65;` as their own event rather than folding them into the
  surrounding text, which would otherwise have dropped them silently from a
  name or symlink target. Unknown entities remain a parse error

## [0.4.0] - 2026-09-07

### Added

- `XarFile::link` exposes the target text of symbolic-link entries

### Changed

- **Breaking:** downstream `XarFile` struct literals must initialize the new `link` field
- **Breaking behaviour:** a `<file>` whose `id` attribute is not a valid integer
  is now rejected. It was previously coerced to `0` via `unwrap_or(0)`, silently
  merging unrelated entries under one id
- **Breaking behaviour:** TOC tag and attribute text that is not valid UTF-8 is
  now rejected instead of replaced lossily. A mangled name that still looked
  plausible was indistinguishable from a real one
- **Breaking behaviour:** an `application/octet-stream` entry whose declared
  compressed length and uncompressed size disagree is rejected, as is any entry
  that decodes to a different byte count than its declared `size` or emits bytes
  beyond it
- **Breaking behaviour:** the TOC header is validated before use — a declared
  uncompressed length that is implausible or does not fit in memory, and a TOC
  extent that overflows the archive address space, are rejected
- Heap entries are decoded as a stream in 8 KiB chunks rather than read whole
  into memory first, so a large entry no longer allocates its full compressed
  size up front

### Fixed

- Scope file metadata and payload descriptors to their exact TOC ancestry
- Preserve complete file names and symlink targets across text, CDATA, and comments
- Bound heap entry reads and reject offset inconsistencies
- Decode `<name enctype="base64">`, which macOS `xar` uses for names whose
  UTF-8 values aren't representable in ISO-8859-1 (for example, non-Latin
  names); previously the raw base64 text was surfaced as the entry's name and
  path

## [0.3.2] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate

## [0.3.1] - 2026-02-21

### Fixed

- Use safe string slicing in `strip_base_prefix`

## [0.3.0] - 2026-02-18

### Added

- `extract` feature flag (default-on) for filesystem extraction
- `XarArchive::extract_all(dest)` extracts all entries to a directory
- `XarArchive::extract_path(base_path, dest)` extracts entries under a path prefix — the base prefix is stripped from output paths
- `ExtractStats` struct with `files`, `dirs`, `symlinks_skipped`, and `bytes` fields
- `XarError::InvalidPath` variant for path traversal detection
- Symlinks are skipped during extraction (counted in `ExtractStats::symlinks_skipped`)

## [0.2.2] - 2026-02-16

### Changed

- Rust edition upgraded from 2021 to 2024

### Fixed

- Clippy fixes for Rust 2024 edition

## [0.2.1] - 2026-02-16

### Fixed

- Clippy warning: `collapsible_if` in package component detection

## [0.2.0] - 2026-02-11

### Added

- Self-contained unit tests for header parsing, TOC XML parsing, and XAR roundtrip

## [0.1.0] - 2026-02-10

### Added

- XAR archive reading (header, TOC, heap)
- macOS PKG installer parsing (product and component packages)
- Distribution XML parsing
- PackageInfo reading
- Streaming payload extraction
- Gzip and octet-stream heap decompression
