# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- Internal `udif` pin follows `0.7.2-dev` (streaming whole-disk extraction:
  `decompress_all_to`, `extract_all_to`, `extract_all_to_file`, `#34`).
- Internal `hfsplus` pin follows `0.8.0-dev` (Finder info on catalog records,
  catalog `flags` and helpers, `VolumeAttributes` / `JournalState`, optional
  default-on `decmpfs` feature, lazy extents loading with `total_blocks == 0`
  absent-fork gate, `read_resource_fork*`, `UF_COMPRESSED` gating and
  corrupt-header isolation in listings, `key_compare_type` and empty-key
  ordering, header/key checks, `com.apple.ResourceFork` routing, system-fork
  B-tree overflow/straddling nodes, and `ForkReader::with_overflow_extents`).
- Internal `apfs` pin follows `0.6.1-dev`, which gates `decmpfs` on
  `UF_COMPRESSED`, isolates corrupt headers during listings, caps data-stream
  `com.apple.decmpfs` attributes at 64 KiB, and avoids duplicate path
  resolution in `open_file`.

## [0.10.0] - 2026-12-27

### Added

- `FsName` (`name::FsName`): unified raw name enum (`Bytes(Vec<u8>)` for APFS,
  `Utf16(Vec<u16>)` for HFS+) with strict `to_str()`, `to_escaped_display()`,
  and `to_escaped_path_component()`.
- `FsDirEntry::name_str`, `FsWalkEntry::path_str`, `FsWalkEntry::display_path`,
  and `*_by_id` / `*_by_oid` methods across `HfsHandle`, `ApfsHandle`, and
  `FilesystemHandle`.

### Changed

- Internal `udif` pin follows its 0.7.1 bump, which reads ADC (`UDCO`) images
- Internal `hfsplus` pin follows its 0.7.0 bump
- **Breaking:** `FsDirEntry` has `name: FsName` and `id: u64` (CNID or OID),
  and `FsWalkEntry` has `components: Vec<FsName>` instead of `path: String`.
- Extraction matches prefix components against raw `FsWalkEntry::components`,
  reads every file by CNID/OID, and escapes host path components injectively
  in `host_path`, so distinct invalid or backslash-containing names never
  collide.

## [0.9.0] - 2026-12-23

### Added

- Apple Archives, through `apple-aar`: `open_payload_file` sniffs a
  standalone payload into `Payload::{Cpio, AppleArchive}`. `AppleArchive`
  lists, reads a file and extracts under the filesystem extraction rules, with
  digests verified on extract; a mismatch or short data removes the file and
  fails naming the entry. `AEA1` is `Unsupported`
- `DppError::AppleArchive`
- `ExtractStats::metadata_skipped` and `special_skipped`

### Changed

- `ExtractStats` is `#[non_exhaustive]` (breaking)
- Internal pins follow the workspace crate bumps

## [0.8.0] - 2026-12-18

### Added

- `DmgPipeline::set_verify_seal` and `ApfsHandle::set_verify_seal` (on by
  default): off reads sealed APFS volumes unverified
- `HfsHandle::volume_name` and `read_file_to_by_id`. `FsVolumeInfo::name`
  is filled for HFS+
- `FilesystemHandle::extract_path_with` and `ExtractOptions::overwrite`, which
  replaces only what was in the destination before

### Changed

- **Breaking:** `hfsplus` 0.6. HFS+ walk paths write a `/` in a name as `:`,
  as macOS does, so extraction writes the file `a/b` as `a:b`. It used to
  create a directory `a`, then fail to read the file
- **Breaking:** extraction never overwrites. A file or directory already at
  the destination, or two entries mapping to one host name (such as on a
  case-insensitive host), fail with `InvalidPath`
- HFS+ extraction reads each file by CNID, not by re-resolving its path
- **Breaking:** `FilesystemHandle::Apfs` holds a `Box<ApfsHandle>`, as `Hfs`
  already did

### Fixed

- Extraction fails with `CorruptedData` on a file shorter than its size,
  and removes it, instead of counting the short file as extracted
- `udif` 0.6: DMG sector counts and master checksums are read correctly, and a
  corrupt master checksum is now an error
- On Windows, extraction maps characters NTFS forbids to the Services for
  Macintosh code points macOS uses over SMB (`:` to U+F022, and so on), so a
  name with `:` no longer loses a "drive prefix" or becomes an alternate data
  stream. Windows device names (`CON`, `NUL.txt`, ...) fail with
  `InvalidPath`. `.` and `..` names fail on every OS

## [0.7.2] - 2026-12-10

### Added

- `open_payload` and `open_payload_streaming` read gzip-compressed and bare
  CPIO payloads as well as PBZX. Older packages, Apple's SF Pro font installer
  among them, ship gzip payloads, which failed with `Invalid PBZX magic`.
  Gzip declares no usable uncompressed size, so the payload limit is enforced
  while decoding; a refused gzip payload reports `limit + 1` as its size. A
  bare CPIO payload is read as it is, in memory and when streaming, without
  an extra copy. Damaged gzip is reported as a PBZX `Decompression` error
  (`DecompressionError` in Python), not as an I/O error.

## [0.7.1] - 2026-12-07

### Fixed

- Requires `hfsplus` 0.5.1: names on case-insensitive HFS+ volumes now compare
  as macOS compares them, so lookups no longer miss non-Latin names or the
  hard link folder

## [0.7.0] - 2026-12-04

### Added

- `Limits` and `DmgPipeline::open_with_limits`: size limits for every stage,
  carried into the volumes and packages a pipeline opens. `Limits::none()`
  removes them; `with_partition`, `with_file`, `with_payload`, `with_output`
  adjust one.
- `open_payload` / `FilesystemHandle::open_payload` (in memory, under the
  payload limit) and `open_payload_streaming` / `StreamedPayload` (via a
  temp file, under the output limit). `pbzx_archive` decompresses any PBZX
  reader under a limit.
- `extract_pkg_payload_with_limits` and `find_packages_with_limits`.
- `FilesystemHandle::open_pkg_with_mode` and `PkgSource`: open a package in
  memory or through a temp file behind one reader type.
- `DppError::limit_exceeded()`: `(size, limit)` whichever layer refused.

### Changed

- **Breaking:** reads are bounded by default. A partition held in memory and
  a file read into memory are limited to 4 GiB (`DEFAULT_MAX_IN_MEMORY`), a
  payload decompressed into memory to 2 GiB (`DEFAULT_MAX_PAYLOAD`), and a
  streaming read to 64 GiB on disk (`DEFAULT_MAX_OUTPUT`). Raise them with
  `DmgPipeline::open_with_limits`, or pass `Limits::none()` for trusted input.
- **Breaking:** new `DppError::LimitExceeded` variant. A payload is refused
  from its chunk headers, before any of it is decompressed.
- **Breaking:** `extract_pkg_payload` holds the payload in memory, so a
  payload over 2 GiB (a Kernel Debug Kit's is 4 GiB) now fails; use
  `extract_pkg_payload_with_limits` or `open_payload_streaming`.
- Internal pins follow the `apfs`, `hfsplus`, `udif` and `xara` 0.5 bumps, and
  the `pbzx` and `cmpfs` patch bumps. `dpp` re-exports these crates, so their
  breaking changes are breaking here too.

## [0.6.1] - 2026-10-06

### Changed

- Internal dependency pins follow the `apfs`, `pbzx` and `udif` bumps.

## [0.6.0] - 2026-09-19

### Added

- `FilesystemHandle::get_xattr` and `FilesystemHandle::list_xattrs`, plus the
  same pair on `HfsHandle` and `ApfsHandle`
- `FsXattr` and the re-exported `XattrKind`: `list_xattrs` marks which
  attributes are transparent-compression machinery rather than user data

### Changed

- **Breaking:** `FsFileStat` gains `compression_type`. Transparently
  compressed files now read as their contents rather than as nothing, and
  report their decompressed size
- **Breaking behaviour:** `FsDirEntry` and `FsWalkEntry` agree with
  `FsFileStat` for the same path: listed sizes are decmpfs-resolved (both
  filesystems) and symlink-target lengths (APFS), and an HFS+ symlink is a
  symlink in both the listing and `stat`

## [0.5.0] - 2026-09-07

### Changed

- Bumped `apfs` to 0.3.0, `hfsplus` to 0.3.0, `xara` to 0.4.0, `udif` to 0.4.0
  and `pbzx` to 0.4.0. `ApfsError` gains an `Unsupported` variant, which `dpp`
  re-exports
- **Breaking behaviour, via `apfs` 0.3.0:** sparse APFS files now read back
  correctly. Extents are placed at the logical address from their own record
  instead of at the running sum of preceding lengths, so reads after a hole no
  longer return data from the wrong offset
- **Breaking behaviour, via `hfsplus` 0.3.0:** reading an HFS+ file whose
  extents end before its declared size now fails instead of returning the
  truncated bytes as a complete file

## [0.4.2] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate
- Bumped udif to 0.3.4, pbzx to 0.3.1, hfsplus to 0.2.4, apfs to 0.2.4, xara to 0.3.2

## [0.4.1] - 2026-02-21

### Fixed

- Use safe string slicing in `strip_base_prefix`

## [0.4.0] - 2026-02-18

### Added

- `extract` feature flag (default-on) for filesystem extraction
- `FilesystemHandle::extract_all(dest)` extracts all entries to a directory
- `FilesystemHandle::extract_path(base_path, dest)` extracts entries under a path prefix — the base prefix is stripped from output paths
- `ExtractStats` struct with `files`, `dirs`, `symlinks_skipped`, and `bytes` fields
- `DppError::InvalidPath` and `DppError::NoEntriesFound` variants
- Symlinks are skipped during extraction (counted in `ExtractStats::symlinks_skipped`)

## [0.3.5] - 2026-02-17

### Changed

- `parallel` feature now enables both `pbzx/parallel` (XZ chunk decompression) and `udif/parallel` (DMG block decompression) for full parallel extraction
- Updated udif dependency to 0.3.3

## [0.3.4] - 2026-02-16

### Added

- Synthetic full-pipeline integration tests (DMG → HFS+ → PKG → PBZX → CPIO) that run without external fixtures
- Tests for `find_packages()`, filesystem auto-detection, and `.pkg` payload extraction

### Changed

- Rust edition upgraded from 2021 to 2024
- Renamed test fixtures: `Kernel_Debug_Kit_26.3_build_25D5087f.dmg` → `kdk.dmg`, `upscayl-2.15.0-mac.dmg` → `upscayl.dmg`, `kdk.raw` → `hfsp.raw`, `Payload` → `payload.bin`
- Updated all workspace dependencies to latest versions

### Fixed

- Clippy fixes for Rust 2024 edition

## [0.3.3] - 2026-02-16

### Fixed

- Clippy warnings: `derivable_impls` for `ExtractMode`, `large_enum_variant` by boxing `HfsHandle`

## [0.3.2] - 2026-02-12

### Fixed

- XZ-compressed DMGs (block type `0x80000008`) now decompress correctly via udif 0.3.0

### Changed

- Updated udif dependency to 0.3.0

## [0.3.1] - 2026-02-12

### Added

- `DmgPipeline::open_filesystem_with_mode()` for explicit extraction mode control on the unified filesystem API

### Changed

- `open_filesystem()` now uses partition metadata for upfront HFS+/APFS detection instead of try-then-fallback
- `find_packages()` and `extract_pkg_payload()` now use `open_filesystem()` and support APFS DMGs

## [0.3.0] - 2026-02-11

### Added

- APFS filesystem support via `ApfsHandle`
- Auto-detecting `open_filesystem()` for HFS+ and APFS partitions
- Unified `FilesystemHandle` dispatching to either filesystem
- Unified metadata types: `FsFileStat`, `FsVolumeInfo`, `FsDirEntry`, `FsWalkEntry`

## [0.2.0] - 2026-02-11

### Changed

- Fixture-dependent integration tests now use `#[ignore]` instead of silent path-exists guards

### Added

- Self-contained unit tests for `ExtractMode` default and `DppError` display
- Updated pbzx, udif, xara and hfsplug to 0.2.0
- `parallel` feature flag forwarded from `pbzx` for parallel XZ chunk decompression

## [0.1.0] - 2026-02-10

### Added

- `DmgPipeline` API for end-to-end DMG extraction
- Automatic PKG discovery within DMG images
- One-call payload extraction (`extract_pkg_payload`)
- TempFile and InMemory extraction modes
- Unified error handling across all pipeline stages
