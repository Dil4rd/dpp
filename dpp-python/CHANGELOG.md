# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.8.1] - 2027-01-01

### Changed

- Internal `dpp` pin follows its 0.11.0 bump.

## [0.8.0] - 2026-12-27

### Added

- `DirEntry` and `WalkEntry`: `id`, `display_name`, `raw_name` (`bytes`), and
  `display_path` (on `WalkEntry`). `name` and `path` are now strict getters
  that raise `InvalidFormatError` on invalid Unicode (or `/` in an APFS
  component).
- `list_directory_by_id`, `read_file_by_id`, and `stat_by_id` on
  `FilesystemHandle`, `HfsVolume`, and `ApfsVolume`.

### Changed

- Internal `dpp` pin follows its 0.10.0 bump

## [0.7.0] - 2026-12-23

### Added

- `AppleArchive`: `open(path, max_size, max_output)`, `codec`, `magic`,
  `list()`, `list_lines()` (exactly `aa list -v`), `extract_file()` and
  `extract_all(dest, overwrite=False)`, with digests verified on extract
- `ExtractStats.metadata_skipped` and `special_skipped`
- `DEFAULT_MAX_OUTPUT`

### Changed

- Internal `dpp` pin follows its 0.9.0 bump

## [0.6.0] - 2026-12-18

### Added

- `verify_seal=` keyword on `ApfsVolume.open`, `DmgPipeline` and `open`
  (default `True`); `False` reads sealed APFS volumes unverified
- `HfsVolume.volume_name()`
- `overwrite=` keyword on `FilesystemHandle.extract_all` and `extract_path`

### Changed

- `HfsVolume.walk` writes a `/` in an HFS+ name as `:`, as macOS does, and
  paths read `:` as `/`, through `dpp` 0.8. Such files can now be read by the
  path `walk` reports

### Fixed

- `DmgStats.sector_count` is the image's real sector count, not 0, and a
  corrupt DMG master checksum is an error, through `dpp` 0.8

## [0.5.2] - 2026-12-10

### Added

- Payloads compressed with gzip, or stored as bare CPIO, now open, through
  `dpp` 0.7.2. Only PBZX payloads did before.

## [0.5.1] - 2026-12-07

### Fixed

- Built with `hfsplus` 0.5.1: names on case-insensitive HFS+ volumes now compare
  as macOS compares them, so lookups no longer miss non-Latin names or the
  hard link folder

## [0.5.0] - 2026-12-04

### Added

- `LimitExceededError`, a `DppError` subclass for a read refused by a size
  limit rather than by a malformed image. Raised for every limit below.
- Size-limit keywords, each taking a byte count or `None` for no limit:
  `max_in_memory` on `dpp.open`, `DmgPipeline`, `find_packages`,
  `extract_pkg_payload`, `DmgArchive.open`, `HfsVolume.open` and
  `ApfsVolume.open`; `max_payload` on `dpp.open`, `DmgPipeline` and
  `extract_pkg_payload`; `max_file_size` on `XarArchive.open`; `max_size` on
  `Archive.open`.
- `dpp.DEFAULT_MAX_IN_MEMORY` (4 GiB) and `dpp.DEFAULT_MAX_PAYLOAD` (2 GiB).

### Changed

- **Breaking:** Python 3.9 is no longer supported; it reached end of life in
  October 2025. The oldest supported version is now 3.10.
- **Breaking:** reads are bounded by default. A partition, file, extended
  attribute or package entry held in memory is limited to 4 GiB, and a
  payload decompressed in memory (`PkgReader.payload`,
  `extract_pkg_payload`, `Archive.open`) to 2 GiB. Larger reads raise
  `LimitExceededError`; pass a higher limit, or `None` for trusted input.
  A Kernel Debug Kit's payload (4 GiB) needs `max_payload=6 << 30`.
- Internal `dpp` pin follows its 0.7 bump.
- Built with PyO3 0.30.

## [0.4.1] - 2026-10-06

### Changed

- Internal `dpp` pin follows its bump.

## [0.4.0] - 2026-09-19

### Added

- `FileStat.compression_type`, set for transparently compressed files
- `FilesystemHandle.get_xattr(path, name)` and
  `FilesystemHandle.list_xattrs(path)`, the latter returning `Xattr` objects
  whose `kind` is `"user"` or `"compression"`

### Changed

- Reading a transparently compressed file returns its contents rather than
  nothing
- Regenerated `THIRD-PARTY-LICENSES.md`: the wheels now link `cmpfs` and
  `lzvn-core` (Apache-2.0)

## [0.3.1] - 2026-09-10

### Added

- `THIRD-PARTY-LICENSES.md` in the wheels, carrying the licences and copyright
  notices of the Rust crates they statically link

### Changed

- Every decoder behind the bindings is now pure Rust, so the wheels no longer
  contain compiled C

## [0.3.0] - 2026-09-07

### Added

- `XarFile.link` exposes XAR symbolic-link targets

### Changed

- Map `ApfsError::Unsupported` to `UnsupportedError`, alongside the existing unsupported-version and unsupported-encoding mappings

### Fixed

- `FileEntry.mtime` no longer wraps for CPIO timestamps above 32 bits
- Upgraded `pyo3` from 0.28.1 to 0.29, which patches two advisories against the
  0.28 line. Neither is fixed anywhere in 0.28, so the upgrade is the only
  remedy:
  - [RUSTSEC-2026-0176](https://rustsec.org/advisories/RUSTSEC-2026-0176.html)
    (high) — out-of-bounds read in `nth` / `nth_back` for `PyList` and
    `PyTuple` iterators, from unchecked arithmetic ahead of the bounds check
  - [GHSA-chgr-c6px-7xpp](https://github.com/advisories/GHSA-chgr-c6px-7xpp)
    (moderate) — `PyCFunction::new_closure` did not require `Sync` on closures
    that Python may call from any thread

  These bindings use neither API, so the practical exposure was nil, but the
  wheels statically link `pyo3` and 0.28.1 is additionally yanked on crates.io.
  No binding code changed: none of the 0.28 to 0.29 breaking changes apply
  here, and 0.29 keeps CPython 3.9 support and needs Rust 1.83, below the
  pinned 1.98

## [0.2.1] - 2026-04-12

### Changed

- Include `LICENSE` file in the published wheel
- Bumped dpp dependency to 0.4.2

## [0.2.0] - 2026-02-18

### Added

- New `ExtractStats` data type returned from extraction methods (fields: `files`, `dirs`, `symlinks_skipped`, `bytes`)
- `Archive.extract_path(base_path, dest)` — extract files under a specific path, with the base prefix stripped from output paths
- `XarArchive.extract_all(dest)` and `XarArchive.extract_path(base_path, dest)` — extraction methods for XAR archives
- `FilesystemHandle.extract_all(dest)` and `FilesystemHandle.extract_path(base_path, dest)` — extraction methods for HFS+/APFS filesystems
- Error handling for `InvalidPath` and `NoEntriesFound` error variants

### Changed

- **Breaking:** `Archive.extract_all(dest)` now returns `ExtractStats` instead of `list[str]`

## [0.1.5] - 2026-02-17

### Changed

- Enable `parallel` feature by default for multi-threaded PBZX XZ chunk decompression and DMG block decompression
- Release the Python GIL during expensive Rust operations (DMG open/extract, filesystem read/walk, PKG payload decompression, DMG creation) to allow other Python threads to run concurrently
- Updated dpp dependency to 0.3.5

## [0.1.4] - 2026-02-16

### Added

- Basic test suite for Python bindings (imports, error handling, CpioBuilder, DmgBuilder, context managers)

### Changed

- Rust edition upgraded from 2021 to 2024
- Updated dpp dependency to 0.3.4

## [0.1.3] - 2026-02-16

### Fixed

- Fix CI for pypi compilation and uplading
- Add `readme` field to `pyproject.toml` so PyPI displays the project description

## [0.1.2] - 2026-02-16

### Changed

- Upgrade pyo3 from 0.23 to 0.28.1 for Python 3.14 support

## [0.1.1] - 2026-02-16

### Changed

- Rename PyPI distribution from `dpp` to `dpp-py` (import name `import dpp` unchanged)

## [0.1.0] - 2026-02-15

### Added

- Pipeline API (`dpp.open()`, `DmgPipeline`, `FilesystemHandle`) for high-level DMG → filesystem → PKG workflow
- DMG access (`DmgArchive`, `DmgBuilder`) for low-level partition access and DMG creation
- PKG/XAR reading (`PkgReader`, `XarArchive`) for macOS package and XAR archive reading
- Payload reading and creation (`Archive`, `CpioBuilder`, `PbzxWriter`) for PBZX/CPIO archives
- Standalone filesystem access (`HfsVolume`, `ApfsVolume`) for raw partition images without DMG wrapper
- Frozen data types: `PartitionInfo`, `DirEntry`, `FileStat`, `VolumeInfo`, `WalkEntry`, `FileEntry`, `CompressionInfo`, `DmgStats`, `XarFile`, `ChunkInfo`, `ArchiveStats`
- Exception hierarchy: `DppError`, `IoError`, `InvalidFormatError`, `FileNotFoundError`, `DecompressionError`, `UnsupportedError`
- Context manager support (`with` statements) for all reader/writer classes
- Convenience functions: `find_packages()`, `extract_pkg_payload()`
- Extraction mode selection: `"temp_file"` (default, low memory) or `"in_memory"` (faster)
