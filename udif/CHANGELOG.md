# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.7.2] - 2027-01-01

### Added

- `DmgReader::decompress_all_to`, `DmgArchive::extract_all_to`, and
  `DmgArchive::extract_all_to_file` for streaming whole-disk extraction to a
  seekable writer or file (#34). Bounded by `max_output` instead of
  `max_in_memory`, stream-copying raw/ignore runs in fixed 64 KiB chunks and
  using sparse seeks for zero-filled regions and gaps.

## [0.7.1] - 2026-12-27

### Added

- ADC (`UDCO`) block runs decode on every read path, in memory, streamed and
  parallel, instead of failing with `Unsupported` (#29). The decoder is
  bounded: a length past the block or a match before its start is an error.

### Fixed

- A closed deeply nested XML plist subtree followed by a parse error dropped
  recursively inside `plist::Value::from_reader`, aborting the process.
  `parse_plist` now accepts XML plists only and rejects nesting deeper than 64
  elements before parsing.
- `decompress_partition` and `decompress_all` accepted duplicate, overlapping,
  and repeated block runs, allowing CPU exhaustion bounded only by the plist
  size. `decompress_partition` now shares `plan_stored_runs` validation with
  the parallel path, `decompress_partition_to` caps cumulative stored bytes at
  the data fork length (closing the zero-sector run gap), and `decompress_all`
  enforces per-partition ordering, cumulative stored bytes against the data
  fork, and cumulative decoded bytes against the image size.
- Added `#![forbid(unsafe_code)]` to enforce the crate's unsafe-free invariant.

## [0.7.0] - 2026-12-23

### Changed

- **Breaking:** `DmgReaderOptions::max_plist_bytes`, default
  `DEFAULT_MAX_PLIST_BYTES` (8 MiB). A plist over the limit fails `open` with
  the new `DppError::PlistTooLarge { size, limit }`, before it is read. The
  parsed tree costs about 30 times the plist's size in memory, so the default
  caps plist memory near 240 MiB. Real plists are 11 to 65 KiB. `None` disables
  the limit. Code that builds `DmgReaderOptions` with a struct literal and no
  `..Default::default()` must add the field, and code matching `DppError`
  exhaustively must handle the new variant.

### Fixed

- A deeply nested plist aborted the process with a stack overflow, which
  `catch_unwind` cannot catch. The plist is now parsed from events, and the
  tree is freed without recursion. Plists that used to crash now parse. No
  new limit is added, so nothing that opened before is rejected.
- Block runs were read without the partition's mish `data_offset`, so a
  non-zero one failed compressed runs on a length mismatch and silently copied
  raw runs from the wrong offset (#30).

## [0.6.0] - 2026-12-18

### Changed

- The parallel decoder batches 16 MiB of stored data, not 64 MiB, cutting
  peak memory by a third to a half at the same speed
- **Breaking:** `KolyHeader::reserved` is `[u8; 120]`, not `[u8; 64]`. Struct
  literals must change. New `KOLY_RESERVED_SIZE` and `koly_offset` document
  the layout.

### Fixed

- The koly trailer's reserved block is 120 bytes, not 64, so every later field
  was read 56 bytes early, as zeros. `sector_count`, `image_variant` and the
  master checksum are now read correctly, and the master checksum is verified
  on open (unless `verify_checksums` is off). A real image with a stale one now
  fails with `ChecksumMismatch`; the four macOS fixtures all match.
- `DmgWriter` wrote the same wrong layout, so its images had those fields at
  the wrong offsets. They now sit at the offsets macOS uses.

## [0.5.0] - 2026-12-04

### Added

- `DmgReaderOptions::max_in_memory` and `DEFAULT_MAX_IN_MEMORY` (4 GiB): the
  largest partition the Vec-returning `decompress_*` methods assemble in
  memory. A larger one is rejected with `DppError::OutputTooLarge` before
  allocating. The streaming `*_to` methods are not bounded by it.
- `DmgReaderOptions::max_output` and `DEFAULT_MAX_OUTPUT` (64 GiB): the largest
  partition the streaming `*_to` methods write, checked against its declared
  size before writing. A larger one is rejected with `DppError::OutputTooLarge`.
- `DmgReader::decompress_partition_to_auto`: streams a partition by ID, in
  parallel when the `parallel` feature is enabled.

### Changed

- **Breaking:** in-memory decompression is bounded by default. Options start
  with `max_in_memory: Some(DEFAULT_MAX_IN_MEMORY)`; raise it with a larger
  value or disable it with `None`.
- **Breaking:** new `DmgReaderOptions::max_in_memory` field. Struct literals
  must set it or end with `..Default::default()`.
- **Breaking:** streamed output is bounded by default. Options start with
  `max_output: Some(DEFAULT_MAX_OUTPUT)`; raise it or disable it with `None`.
  The new `max_output` field also breaks struct literals, as above.
- **Breaking:** new `DppError::OutputTooLarge` variant.
- **Breaking:** block maps must list runs in order, without overlap and inside
  their partition and the data fork. The streaming and `parallel` paths reject
  one that does not with `DppError::InvalidBlockMap`; real images comply.

### Fixed

- Bound allocations and block-map arithmetic driven by untrusted header fields.
  Opening a crafted image no longer aborts on a `koly` `plist_length` /
  `data_fork_length` or a `mish` block count sized straight into an allocation;
  decompression reads the compressed extent through a bounded reader, converts
  sector counts to byte offsets with checked arithmetic, and validates each
  block run's output window instead of indexing an output buffer out of range
  (previously a panic in release). Covers the sequential and `parallel`
  decompression paths.
- The Vec-returning `decompress_*` methods allocate their output fallibly. A
  crafted partition size the allocator cannot provide now returns an
  `OutOfMemory` I/O error instead of aborting the process.
- LZFSE blocks decode straight into the output and stop one byte past the
  declared size. A few hundred KiB of crafted input could previously inflate
  to gigabytes before the size check ran, in every decompression path.
- Streaming decompression cannot write more than the partition's declared
  size. A tiny image could previously make it write terabytes of zeros, and
  overlapping runs were written at the wrong offset.
- The `parallel` path reads and decodes runs in batches of about 64 MiB
  instead of reading every run first, and checks the block map before
  reading: peak memory on a 1 GiB image drops from about 2.0 GB to 1.1 GB.
  Runs pointing at the same extent can no longer multiply the bytes read.
- Verifying the data-fork checksum on open streams the data fork instead of
  reading it into memory (1.0 GB to 47 MB peak on a 1 GB image).
- Every block run's stored bytes are checked to lie inside the data fork, with
  checked offset arithmetic (previously a panic in debug and a wrapped offset
  in release). `uncompressed_size`, `compressed_size` and `stats()` saturate
  instead of overflowing.
- The writer-based methods stream under the `parallel` feature too.
  `extract_main_partition_to`, `extract_partition_to`, the `*_to_file` methods
  and `decompress_partition_to_parallel` built the whole partition in memory
  before writing it. They now decode in batches of about 64 MiB and write each
  in order, so peak memory no longer grows with the partition (1.1 GB to
  256 MB extracting a 1 GiB image). They are bounded by `max_output`, not
  `max_in_memory`. `*_to_file` removes a partly written file on error.
- `decompress_all` (and `DmgArchive::extract_all`) returns the whole image.
  It sized its output from the koly `sector_count`, which is 0 in images macOS
  writes, so it returned an empty `Vec`. It now spans every partition, is
  subject to the in-memory limit, and fails when no partition covers anything.
  This changes what a public method returns.
- The 64 MiB per-block cap applies to compressed runs in every path. It was
  enforced only when streaming, so an image could decompress in memory and
  then fail to stream. ZeroFill, Ignore and Raw runs are not capped.

## [0.4.2] - 2026-10-06

### Changed

- `lzma-rust2` moved to 0.21.

## [0.4.1] - 2026-09-10

### Changed

- Every decoder is now pure Rust: `lzfse` → `lzfse_rust`, `xz2` → `lzma-rust2`,
  `bzip2` 0.5 → 0.6 for its `libbz2-rs-sys` backend. The crate no longer builds
  or calls C, and LZFSE no longer needs a 2x scratch buffer to decode

### Fixed

- Build the DMG plist through `plist` rather than concatenating strings; a
  partition name containing `&` or `<` produced an unreadable image

### Removed

- `xml-rs`, unreferenced, and `base64`, now handled by `plist`

## [0.4.0] - 2026-09-07

### Changed

- **Breaking:** DMGs written by udif before 0.4.0 stored a short trailing chunk
  under a block run declaring a full sector, and are now rejected on read rather
  than silently zero-filled; other DMG readers accept them. Re-create affected
  images with 0.4.0 or later.

### Fixed

- Reject LZFSE output that disagrees with the block map, instead of clamping it
  and leaving the rest of the block zeroed

- Reject a raw block run that stores more bytes than the sector count it declares,
  instead of underflowing the zero-fill length

- Pad the trailing chunk of a partition out to the sector count its block run
  declares, so the stored stream decodes to its full declared length
- Fail when a decoder yields fewer bytes than a block run declares, instead of
  leaving the remainder of the block zero-filled and reporting a successful read

## [0.3.4] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate

## [0.3.3] - 2026-02-16

### Added

- `parallel` feature flag for rayon-based parallel block decompression of DMG partitions
- `decompress_partition_parallel()` and `decompress_partition_to_parallel()` methods on `DmgReader`
- Auto-selecting `_auto` methods that use parallel decompression when the feature is enabled
- `DmgArchive` high-level API now automatically uses parallel decompression when available

## [0.3.2] - 2026-02-16

### Changed

- Rust edition upgraded from 2021 to 2024
- Renamed test fixture `Kernel_Debug_Kit_26.3_build_25D5087f.dmg` → `kdk.dmg`

### Fixed

- Clippy fixes for Rust 2024 edition
- Removed `#[allow(dead_code)]` by dropping unused `options` field from `DmgReader`

## [0.3.1] - 2026-02-16

### Fixed

- Clippy warnings: `manual_strip`, `manual_div_ceil`, `op_ref`, `needless_range_loop`

## [0.3.0] - 2026-02-12

### Fixed

- Block type `0x80000008` is XZ (LZMA2) compressed, not LZVN. Renamed `BlockType::Lzvn` to `BlockType::Xz` and added proper XZ decompression via the `xz2` crate. This fixes DMGs like Google Chrome that use XZ compression.

### Changed

- `CompressionInfo::lzvn_blocks` renamed to `xz_blocks`
- Added `xz2` dependency for XZ decompression

## [0.2.0] - 2026-02-11

### Changed

- Fixture-dependent DMG tests now use `#[ignore]` instead of silent path-exists guards

## [0.1.0] - 2026-02-04

### Added

- DMG/UDIF reading with partition listing and data extraction
- DMG creation via `DmgBuilder`
- Compression support: LZFSE, XZ, Zlib, Bzip2, Raw
- Streaming decompression for partition extraction
- CRC32 checksum verification on read and write
- Cross-platform support (Windows, Linux, macOS)
