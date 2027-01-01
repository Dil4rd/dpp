# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed

- Internal `udif` pin follows `0.7.2-dev` (streaming whole-disk extraction:
  `decompress_all_to`, `extract_all_to`, `extract_all_to_file`, `#34`).
- Internal `dpp`, `hfsplus`, and `apfs` pins follow `0.11.0-dev`,
  `0.8.0-dev` (Finder info, catalog `flags`, `VolumeAttributes` /
  `JournalState`, optional `decmpfs`, lazy extents, resource forks,
  `UF_COMPRESSED` gating, `key_compare_type` / empty-key ordering, header/key
  checks, `com.apple.ResourceFork` routing, B-tree overflow/straddling nodes,
  and `ForkReader::with_overflow_extents`), and `0.6.1-dev` (`UF_COMPRESSED`
  gating, corrupt-header isolation, 64 KiB stream xattr cap, and avoiding
  duplicate path resolution in `open_file`).

## [0.9.1] - 2026-12-27

### Changed

- Internal pins follow the workspace crate bumps; `udif` 0.7.1 reads ADC
  (`UDCO`) images and `hfsplus` 0.7.0 / `apfs` 0.6.0 store raw entry names
- `apfs tree`, `hfs tree`, and `fs tree` list subdirectories by OID/CNID, not
  by a path built from names
- `apfs`, `hfs`, and `fs` commands format raw `FsName` values with injective
  display escaping for terminal output

## [0.9.0] - 2026-12-23

### Added

- `payload` commands take a standalone Apple Archive or OTA payload chunk in
  place of `<dmg> <pkg> <comp>`, recognised by its magic. `ls -v` prints
  exactly `aa list -v`; `info` shows codec, magic and entry count; `cat` and
  `extract` verify digests. `AEA1` is refused
- `payload extract --force` for Apple Archives

### Changed

- Internal pins follow the workspace crate bumps
- `payload` PKG_PATH and COMPONENT are optional positionals, required for a
  DMG

## [0.8.0] - 2026-12-18

### Added

- `--no-verify-seal` reads sealed APFS volumes without seal verification;
  the output is unverified
- `hfs info` shows the volume name
- `--force` on `fs`, `hfs` and `apfs extract` replaces files already in the
  output directory

### Fixed

- No panic when output goes to a closed pipe (`... | head`); output is
  written with `writeln!` and a broken pipe exits quietly
- `dmg info` shows the image's real sector count, not 0, through `udif` 0.6
- HFS+ names containing `/` appear with `:` in paths, through `dpp` 0.8, so
  `tree`, `find`, `cat` and `extract` reach them. `extract` created a stray
  directory for such a name, then failed
- `extract` on Windows writes names with `:` and other NTFS-forbidden
  characters using the SFM code points, and never overwrites a file

## [0.7.2] - 2026-12-10

### Added

- The `payload` commands read gzip-compressed and bare CPIO payloads, through
  `dpp` 0.7.2. Extracting `SFProFontsPackage.pkg` from Apple's SF Pro image
  failed before with `Invalid PBZX magic`.
- `bench` times gzip and bare CPIO payloads too, reporting read and decode
  together. It skipped the payload stage for anything but PBZX.

## [0.7.1] - 2026-12-07

### Fixed

- Built with `hfsplus` 0.5.1: names on case-insensitive HFS+ volumes now compare
  as macOS compares them, so lookups no longer miss non-Latin names or the
  hard link folder

## [0.7.0] - 2026-12-04

### Added

- `--max-in-memory <SIZE|none>` (default 4 GiB) and `--max-payload <SIZE|none>`
  (default 2 GiB). A refused read prints a hint naming the flag to raise.

### Changed

- **Breaking:** reads are bounded by default: 4 GiB for a partition or file
  held in memory, 2 GiB for a payload decompressed in memory, 64 GiB written
  by a streaming read. `--in-memory` on a larger image now fails with a hint
  instead of exhausting memory.
- `pkg` and `payload` commands stream through temp files unless `--in-memory`
  is given. A Kernel Debug Kit payload (4 GiB) now needs about 250 MB instead
  of holding the whole payload in memory.
- Internal pins follow the workspace crate bumps.

## [0.6.1] - 2026-10-06

### Documentation

- `docs/CLI.md` documents the `completions` subcommand, which was missing from
  every list of the tool's commands.

## [0.6.0] - 2026-09-19

### Added

- `fs xattr <dmg> <path> [name]` lists a file's extended attributes, or writes
  one to stdout raw. Compression machinery is listed but marked, since `cat`
  has already applied it
- `fs stat`, `hfs stat` and `apfs stat` report the decmpfs compression type of
  a transparently compressed file

### Changed

- `cat` and `extract` recover transparently compressed files, which previously
  came out empty

## [0.5.4] - 2026-09-07

### Changed

- Inherits the format-crate fixes in this release: correct reads of sparse APFS
  files, and failure rather than silent truncation for HFS+ files whose extents
  end early
- Internal cleanup for the lints added in clippy 1.98

## [0.5.3] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate
- Bumped workspace dependencies (dpp 0.4.2, udif 0.3.4, hfsplus 0.2.4, apfs 0.2.4, xara 0.3.2, pbzx 0.3.1)

## [0.5.2] - 2026-02-21

### Fixed

- Use safe arithmetic, idiomatic string splitting, and justified expects

## [0.5.1] - 2026-02-18

### Changed

- Symlinks are now skipped during extraction (with a warning) instead of being created; extraction logic moved to library crates (`dpp`, `xara`, `pbzx`)

## [0.5.0] - 2026-02-17

### Added

- `extract` subcommand for `fs`, `hfs`, `apfs`, `pkg`, and `payload` layers — extract files and directories to a local directory
  - `dpp-tool fs extract <dmg> [path] -o <dir>` — auto-detect HFS+/APFS and extract
  - `dpp-tool hfs extract <dmg> [path] -o <dir>` — extract from HFS+ volume
  - `dpp-tool apfs extract <dmg> [path] -o <dir>` — extract from APFS volume
  - `dpp-tool pkg extract <dmg> <pkg_path> [path] -o <dir>` — extract XAR archive contents (optionally scoped to a subtree)
  - `dpp-tool payload extract <dmg> <pkg_path> <component> [path] -o <dir>` — extract CPIO payload contents (optionally scoped to a subtree)
- Path sanitization in all extract commands to prevent directory traversal attacks

## [0.4.3] - 2026-02-17

### Added

- `parallel` feature (enabled by default) for multi-threaded UDIF and PBZX decompression via rayon

### Fixed

- Pipeline Summary in `bench` command now includes PKG and PBZX stages (previously only showed DMG open, extraction, and filesystem walk)

## [0.4.2] - 2026-02-16

### Changed

- Rust edition upgraded from 2021 to 2024
- Updated all workspace dependencies to latest versions

### Fixed

- Clippy fixes for Rust 2024 edition

## [0.4.1] - 2026-02-16

### Added

- CI pipeline: GitHub Actions workflow with formatting, clippy, cross-platform tests (Linux/macOS/Windows), feature-flag tests, and doc build

### Fixed

- Resolved all clippy warnings across the workspace (print_literal, manual_strip, derivable_impls, collapsible_if, and others)
- Fixed rustdoc warnings for unescaped HTML tags in doc comments (pbzx, hfsplus)
- Fixed formatting drift in apfs, xara, and other crates

## [0.4.0] - 2026-02-15

### Added

- Migrated CLI to clap 4 derive — auto-generated help, `--version`, short flags (`-n`, `-t`, `-d`), typo suggestions, and proper validation errors
- `--no-color` global flag to disable ANSI output for scripts and CI
- Automatic terminal detection: ANSI codes are suppressed when stdout is not a terminal (piping to files works cleanly)
- `--depth N` / `-d N` flag for all `tree` subcommands (previously hardcoded to 3)
- Hidden `completions` subcommand for bash/zsh/fish shell completion generation
- `benchmark` alias for the `bench` command

### Changed

- All argument parsing now uses clap derive structs — eliminates ~600 LOC of manual parsing, ~60 hardcoded usage strings, and ~68 `process::exit(1)` calls

### Dependencies

- Added `clap` 4 with derive feature
- Added `clap_complete` 4 for shell completions

## [0.3.2] - 2026-02-12

### Fixed

- DMG block type `0x80000008` now correctly reported as "XZ" instead of "LZVN" in `info` and `dmg info` output
- XZ-compressed DMGs (e.g. Google Chrome) now decompress correctly instead of producing all-zero data

### Changed

- Updated udif dependency to 0.3.0

## [0.3.1] - 2026-02-12

### Added

- Global `--in-memory` / `--temp-file` flags to control partition extraction mode
  - `--temp-file` (default): streams through temp file, low memory (~4 KB)
  - `--in-memory`: buffers partition in RAM, faster for small DMGs

### Changed

- `pkg` and `payload` commands now work on APFS DMGs (previously hard-coded to HFS+ only)
- `info` and `bench` commands refactored to use unified filesystem API (removes duplicated HFS+/APFS code paths)
- `bench` command now includes PKG and PBZX stages for APFS DMGs

## [0.3.0] - 2026-02-11

### Added

- `fs` subcommand: unified filesystem browsing (info, ls, tree, cat, stat, find) with HFS+/APFS auto-detection
- `apfs` subcommand for direct APFS volume access
- APFS support in `info` and `bench` commands

## [0.2.0] - 2026-02-11

### Changed

- Updated dependencies to 0.2.0

## [0.1.0] - 2026-02-10

### Added

- `info` command for DMG/HFS+/PKG summary
- `dmg` command for partition listing
- `hfs` command for filesystem browsing (list, tree, read)
- `pkg` command for PKG inspection
- `payload` command for PBZX payload extraction
- `bench` command for pipeline stage benchmarking
- Styled terminal output with table formatting
