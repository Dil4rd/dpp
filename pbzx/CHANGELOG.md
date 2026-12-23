# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.5.4] - 2026-12-23

### Added

- The whole `pbz?` family: `pbze` (LZFSE), `pbzb` (LZBITMAP), `pbzz` (zlib)
  and `pbz4` (LZ4 in Apple's `bv41` framing), alongside `pbzx`. `Codec`,
  `PbzxHeader::codec` and `PbzxReader::codec` name it. Every codec is bounded
  to its chunk's declared size, and covered by `parallel`.
- `PbzxReader::into_stream` returns a `ChunkStream`, a `Read` over the
  decompressed bytes that holds one chunk at a time.
- `AA01_MAGIC`, `YAA1_MAGIC`.

### Changed

- `PbzxReader::new` and `PbzxHeader::is_valid` accept every known `pbz?`
  magic. `is_pbzx` still matches `pbzx` only.
- `Archive` refuses a payload that decompresses to an Apple Archive entry
  stream with `Unsupported`, instead of failing inside the cpio parser.

### Fixed

- Building without the `pack` feature no longer warns about unused imports.

## [0.5.3] - 2026-12-10

### Added

- `Archive::from_cpio_vec` builds an archive from a `Vec` of CPIO data without
  the copy `from_cpio` makes, for a caller that already owns the buffer.

## [0.5.2] - 2026-12-04

### Fixed

- Bound allocations sized by untrusted length fields. The pbzx chunk reader
  (including the `parallel` path) and the CPIO parser allocated
  `vec![0u8; n]` / `Vec::with_capacity(n)` directly from chunk
  `compressed_size`/`uncompressed_size` and CPIO `namesize`/`filesize` before
  the backing bytes were read, so a crafted field forced a multi-gigabyte
  allocation. Reads now reserve at most 16 MiB up front and grow with the
  input, and decompression hints are capped.
- An XZ chunk stops decoding one byte past its declared `uncompressed_size`,
  so a bomb declaring a small size is rejected without being inflated. The
  sequential path streams each chunk to the writer; the `parallel` path stops
  at the first failing chunk.
- `chunk_info` and `stats` reject a `compressed_size` past `i64::MAX`, which
  was cast into a backward seek that could loop forever.

## [0.5.1] - 2026-10-06

### Changed

- `cpio-archive` dev-dependency moved to 0.10 and `lzma-rust2` to 0.21. The
  latter matches `udif`, so the workspace builds one XZ implementation rather
  than two.

## [0.5.0] - 2026-09-19

### Fixed

- The writer put a constant, `0x0100000000000000`, in the header field that
  holds the chunk size, so it disagreed with the chunking it actually used and
  with every archive Apple writes. It now states the size in use

### Changed

- **Breaking:** `PbzxHeader::flags` is `PbzxHeader::chunk_size`, and
  `PbzxReader::flags` is `PbzxReader::chunk_size`. The field is the
  uncompressed chunk size, big-endian, not a flags word: on macOS 26.3
  `aa archive -a lzma -b` writes its argument there and nothing else — `1m`
  gives `0x100000`, `8m` `0x800000`, `512k` `0x80000` — and Apple's installer
  payloads carry `0x1000000`, the 16 MiB pbzx has always used
- **Breaking:** `PbzxWriter::flags` is removed. Setting it independently of
  `chunk_size` is what allowed the two to disagree

## [0.4.1] - 2026-09-10

### Changed

- Replaced `xz2` with the pure-Rust `lzma-rust2`, so the crate no longer builds
  or calls C. Streams written by `pack` stay readable by the C liblzma

## [0.4.0] - 2026-09-07

### Changed

- **Breaking:** `CpioHeader::filesize`, `CpioHeader::mtime`, `FileEntry::mtime` and
  `CpioEntry::mtime` widened from `u32` to `u64`

### Fixed

- Reject a zero-length chunk header that has data behind it. Apple's payloads end
  at EOF rather than with a marker, so treating one mid-stream as a clean end
  silently truncated the archive and reported success

- Read entry data in the format its own header declared. The streaming entry
  iterator always used the unpadded odc framing, so a newc or crc archive
  desynchronised by up to three bytes per entry and every later header was
  parsed from the wrong offset
- Keep odc `filesize` and `mtime` values above 32 bits instead of wrapping them.
  Both are 11 octal digits on the wire, a 33-bit range, and a wrapped filesize
  drives how many bytes the reader consumes

## [0.3.1] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate

## [0.3.0] - 2026-02-18

### Changed

- **Breaking:** `CpioReader::extract_all` and `Archive::extract_all` now return `ExtractStats` instead of `Vec<PathBuf>`
- Symlinks are now skipped during extraction instead of being created; the count is reported in `ExtractStats::symlinks_skipped`

### Added

- `ExtractStats` struct with `files`, `dirs`, `symlinks_skipped`, and `bytes` fields
- `CpioReader::extract_path(base_path, dest)` for path-filtered extraction — the base prefix is stripped so only the relative remainder appears under `dest`
- `Archive::extract_path(base_path, dest)` high-level path-filtered extraction

## [0.2.2] - 2026-02-16

### Changed

- Rust edition upgraded from 2021 to 2024

### Fixed

- Clippy fixes for Rust 2024 edition

## [0.2.1] - 2026-02-16

### Fixed

- Clippy warnings: `repeat().take()` → `repeat_n()`, needless borrow in example
- Rustdoc warning: escaped `Vec<u8>` in doc comment

## [0.2.0] - 2026-02-11

### Added

- Parallel XZ chunk decompression via `rayon` behind opt-in `parallel` feature flag
- `PbzxReader::decompress_parallel()` and `decompress_parallel_to()` methods
- `Archive::open()` and `Archive::from_reader()` automatically use parallel decompression when the `parallel` feature is enabled

## [0.1.0] - 2026-02-03

### Added

- PBZX archive reading with XZ stream decompression
- PBZX archive writing (`PbzxWriter`)
- CPIO parsing for odc (`070707`), newc (`070701`), and crc (`070702`) formats
- CPIO building for odc and newc formats (`CpioBuilder`)
- Seek-based header parsing for fast file listing
- Streaming extraction to filesystem
- Feature flags: `extract`, `list`, `pack`
