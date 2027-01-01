# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.8.0] - 2027-01-01

### Added

- `RESOURCE_FORK_XATTR_NAME` (`"com.apple.ResourceFork"`).
- `btree::KEY_COMPARE_CASE_FOLDING` (`0xCF`), `btree::KEY_COMPARE_BINARY`
  (`0xBC`), and `catalog::is_case_sensitive`.
- `catalog::FileInfo` (`FndrFileInfo`), `catalog::FolderInfo` (`FndrDirInfo`),
  `catalog::SYMLINK_FILE_TYPE`, `catalog::SYMLINK_CREATOR`,
  `catalog::UF_COMPRESSED`, and `CatalogFile::has_compressed_flag`; parsed into
  `CatalogFile` and `CatalogFolder` as `user_info` and `finder_info: [u8; 16]`.
- `catalog::FLAG_FILE_LOCKED` (`0x0001`), `catalog::FLAG_THREAD_EXISTS`
  (`0x0002`), `catalog::FLAG_HAS_ATTRIBUTES` (`0x0004`),
  `catalog::FLAG_HAS_SECURITY` (`0x0008`), `catalog::FLAG_HAS_FOLDER_COUNT`
  (`0x0010`), `catalog::FLAG_HAS_LINK_CHAIN` (`0x0020`),
  `catalog::FLAG_HAS_CHILD_LINK` (`0x0040`), and `catalog::FLAG_HAS_DATE_ADDED`
  (`0x0080`), plus helper methods `is_locked` (`CatalogFile` and `FileStat`;
  returns `false` for directories on `FileStat` to match macOS's folder
  exemption), `has_attributes`, `has_security`, and `has_date_added` on
  `CatalogFile`, `CatalogFolder`, and `FileStat`.
- `HfsVolume::read_resource_fork` and `HfsVolume::read_resource_fork_by_id`
  read a file's raw resource fork with `max_in_memory` and short-read checks.
- Default-on `decmpfs` Cargo feature gating `cmpfs` (`default-features = false`
  drops `cmpfs` and its codec crates for raw-fork readers, gating
  `Compression*`, `XattrKind`, `XattrEntry`, `MAX_DECMPFS_XATTR_BYTES`,
  `FileStat::compression`, `HfsPlusError::Compression`, and
  `HfsVolume::list_xattrs*`).
- `VolumeAttributes` bitmask newtype (wrapping the 12 documented
  `core/hfs_format.h` volume attribute bits with `new`, `bits`, `contains`,
  `is_journaled`, `is_cleanly_unmounted`, `is_inconsistent`, `From`/`Into<u32>`,
  and flag-naming `Debug`), `#[non_exhaustive] JournalState` (`None`, `Clean`,
  `DirtyReplayPending`, `InvalidInfoBlock`), and `VolumeHeader::journal_state` /
  `HfsVolume::journal_state` (derived strictly from the header with no extra
  I/O; `HfsVolume::open` stays non-fatal on dirty volumes).
- `btree::read_btree_header_with_extents`,
  `BTreeHeaderRecord::resolve_overflow_extents`,
  `extents::ForkReader::with_overflow_extents`, and
  `extents::MAX_FORK_EXTENTS` (65,536).
- `testutil::HfsPlusImageBuilder`: `add_file_with_resource_fork`,
  `add_file_with_finder_info`, `set_last_file_finder_info`,
  `set_last_file_dates`, `set_last_file_owner_flags`, `set_last_file_flags`,
  `add_folder`, `set_last_folder_finder_info`, `set_last_folder_flags`,
  `without_extents_file`, `volume_attributes`, `journal_info_block`,
  `catalog_records_per_leaf`, `attributes_records_per_leaf`,
  `fragment_catalog_extents`, `fragment_attributes_extents`, and
  `fragment_last_file_extents` (plus `block_size` down to 512 bytes for
  multi-block and straddling nodes).
- "Migrating from 0.2" section in `README.md`.

### Changed

- **Breaking:** `BTreeHeaderRecord` stores resolved extent state privately
  (struct-literal construction is no longer supported; construct via
  `btree::read_btree_header` or `btree::read_btree_header_with_extents`).
- **Breaking:** `VolumeHeader::attributes` changed from `u32` to
  `VolumeAttributes`.
- **Breaking:** `CatalogFile` and `CatalogFolder` gain `user_info` and
  `finder_info` fields.
- **Breaking:** `CatalogFile`, `CatalogFolder`, and `FileStat` gain
  `flags: u16` (the raw catalog record `flags` word). Extended attribute
  APIs (`list_xattrs*`, `get_xattr*`) remain ungated on `FLAG_HAS_ATTRIBUTES`
  and `FLAG_HAS_SECURITY` for forensic visibility.
- **Breaking:** `extents::read_fork_data` now accepts
  `Option<&BTreeHeaderRecord>` for `extents_btree`; `None` reads inline extents
  only.
- `HfsVolume::open` loads the extents overflow B-tree lazily on first overflow
  lookup and treats `extents_file` and `attributes_file` as absent when
  `total_blocks == 0` (matching xnu, `fsck_hfs`, and Linux) instead of reading
  it eagerly in `open`.
- `btree::read_btree_header` rejects B-tree forks with `total_blocks == 0` (for
  mandatory/direct reads), `logical_size < 512`, or
  `logical_size > total_blocks * block_size` (matching xnu and Linux) with
  `InvalidBTree`.
- `HfsVolume::open` rejects `catalog_btree_header.root_node == 0` with
  `InvalidBTree`.
- `VolumeHeader::parse` requires exact `(H+, 4)` or `(HX, 5)` signature/version
  pairs (matching xnu and `fsck_hfs`).
- `parse_catalog_key` rejects `key_length < 6 + 2 * name_length` so truncated
  key lengths cannot overlap the record payload with the UTF-16 name.
- `HfsVolume::get_xattr` and `get_xattr_by_id` route
  `RESOURCE_FORK_XATTR_NAME` (`"com.apple.ResourceFork"`) to the catalog
  resource fork (ignoring any ghost Attributes B-tree record, matching macOS
  `hfs_vnop_getxattr`); `attributes::lookup` remains raw.

### Fixed

- System-fork B-tree overflow extents: catalog (CNID 4) and attributes
  (CNID 8) B-trees now resolve overflow extents lazily from the Extents
  Overflow B-tree (CNID 3) on first out-of-inline-range node read instead of
  failing past eight inline extents. `HfsVolume::attributes_btree` now borrows
  instead of cloning `BTreeHeaderRecord`.
- B-tree nodes straddling non-adjacent extents are now read piece-by-piece
  across extent boundaries (keeping a single `seek` + `read_exact` fast path
  when the node fits inside one extent).
- `HfsVolume::open_file` now resolves overflow extents lazily via
  `ForkReader::with_overflow_extents` (with binary-search segment lookup in
  `ForkReader::read`), and `extents::read_fork_with` stops counting inline
  blocks at the first zero descriptor.
- Transparent compression (`decmpfs`) is now gated on `catalog::UF_COMPRESSED`
  (`owner_flags & 0x20`, matching xnu `core/hfs_vnops.c` and
  `bsd/kern/decmpfs.c`); unflagged files with a `com.apple.decmpfs` xattr read
  their data fork and classify the xattr as `XattrKind::User`. Directory
  listings and `walk()` also avoid probing the attributes B-tree for unflagged
  files and degrade a malformed `decmpfs` header (`HfsPlusError::Compression`)
  to the raw fork size so healthy siblings still list (`stat`, `read_file`,
  `read_file_to`, and `open_file` remain strict).

- `catalog::is_case_sensitive` now requires both `is_hfsx` (`'HX'`) and
  `catalog_btree_header.key_compare_type == btree::KEY_COMPARE_BINARY` (`0xBC`),
  matching xnu (`core/hfs_vfsutils.c`) and Linux (`fs/hfsplus/btree.c`), instead
  of checking `vol.is_hfsx` alone; `testutil::HfsPlusImageBuilder` now writes
  `0xBC` for the catalog `key_compare_type`.
- On case-insensitive volumes, catalog key comparison orders empty names
  (thread keys) by length before `FastUnicodeCompare`, matching Apple's
  `CompareExtendedCatalogKeys` (`core/hfs_catalog.c`), so valid ignorable-only
  filenames such as `"\u{200C}"` resolve instead of colliding with the parent
  folder's thread record.

## [0.7.0] - 2026-12-27

### Added

- `DirEntry::name_str`, `catalog::DirRecord::name_str`, and
  `WalkEntry::path_str`: strict UTF-16 decoding accessors that fail loudly
  with `CorruptedData` on unpaired surrogates.
- `catalog::lookup_catalog_utf16` is now public.
- `HfsVolume::list_directory_by_id`, `read_file_by_id`, `stat_by_id`,
  `list_xattrs_by_id`, and `get_xattr_by_id` operate on CNIDs without going
  through a path.
- `MAX_WALK_PATH_BYTES` (128 MiB) and `MAX_DECMPFS_XATTR_BYTES` (64 KiB).

### Changed

- **Breaking:** `DirEntry::name`, `catalog::DirRecord::name`, and
  `CatalogThread::node_name` are now `Vec<u16>` (the raw UTF-16 code units as
  stored), and `WalkEntry::components` is `Vec<Vec<u16>>` instead of
  `path: String`. Listings and `walk` never fail or escape on unpaired
  surrogates; display escaping belongs to callers.

### Fixed

- `ForkReader::seek` uses `u64::checked_add_signed` instead of `as i64` casts
  and unchecked addition, eliminating overflow on large offsets or sizes.
- `HfsVolume::walk` caps cumulative path bytes at `MAX_WALK_PATH_BYTES`,
  preventing memory amplification in deep catalogs with many leaves.
- `com.apple.decmpfs` fork-type attributes larger than `MAX_DECMPFS_XATTR_BYTES`
  are rejected with `CorruptedData`, and listings and `stat` read only the
  16-byte header instead of buffering up to `max_in_memory`.
- `catalog::list_directory_records` and `find_leaf_for_parent` validate index
  key order, reject non-leaf or empty continuation nodes and corrupt keys, and
  stop misdirected indexes after the starting leaf instead of scanning
  quadratically.
- `attributes::lookup_extents` formats the original `&str` attribute name on
  error instead of calling `String::from_utf16_lossy`.
- `catalog::lookup_root_folder` resolves the root folder using its raw UTF-16
  name.
- Added `#![forbid(unsafe_code)]` to enforce the crate's unsafe-free invariant.

## [0.6.1] - 2026-12-23

### Changed

- Internal pins follow cmpfs 0.1.3

## [0.6.0] - 2026-12-18

### Added

- LZBITMAP files (decmpfs types 13 and 14) decode, through `cmpfs`
- `HfsVolume::volume_name` and `catalog::volume_name`: the name in the root
  folder's thread record, decoded strictly (invalid UTF-16 or over 255 units
  is an error)
- `catalog::name_to_path_component` turns an on-disk name into a path
  component (`/` -> `:`)
- `HfsVolume::read_file_to_by_id` reads a file by CNID, whatever its name
- `testutil::HfsPlusImageBuilder::volume_name`, `volume_name_utf16` and
  `add_file_utf16`

### Changed

- **Breaking:** paths follow the macOS convention for names containing `/`.
  `walk` gives the file `a/b` as `/a:b`, not `/a/b`, which named nothing.
  `resolve_path` and every path-taking method read a `:` in a component as
  `/`, falling back to a literal `:`. Listings keep names as stored, and
  `catalog::lookup_catalog` takes a stored name with no path at all
- **Breaking:** `walk` and `list_directory` fail with `CorruptedData` on a
  folder where two entries share a path component, such as `a/b` and `a:b`

## [0.5.1] - 2026-12-07

### Added

- `catalog::list_directory_records` lists a directory's file and folder
  records (`catalog::DirRecord`: name and record), from the same leaf scan as
  `list_directory`. A caller that needs forks, permissions or all dates gets
  them without one catalog lookup per entry

### Fixed

- Names on case-insensitive (HFS+) volumes compare as macOS compares them
  (FastUnicodeCompare): Apple's full case-folding table, U+0000 sorting
  last, and ignorable characters skipped. Lookups missed names that the
  old order placed elsewhere in the catalog, such as non-Latin names or
  the hard link folder `\0\0\0\0HFS+ Private Data`. Letters with a
  canonical decomposition are no longer folded, as on macOS

## [0.5.0] - 2026-12-04

### Added

- `HfsVolume::set_max_in_memory`, `max_in_memory` and `DEFAULT_MAX_IN_MEMORY`
  (4 GiB): the most one read buffers in memory. Covers `read_file`,
  `get_xattr`, the decmpfs attribute behind `stat` and listings, and a
  compressed file's resource fork and output, including in `read_file_to`.
  Streaming an uncompressed file is not limited.

### Changed

- **Breaking:** in-memory reads are bounded by default. Volumes open with a
  4 GiB limit; raise it with `set_max_in_memory(Some(n))` or disable it with
  `set_max_in_memory(None)`. A read over it fails with `OutputTooLarge`.
- **Breaking:** new `HfsPlusError::OutputTooLarge` variant.
- **Breaking:** `extents::read_fork_data` takes the fork type.

### Fixed

- Validate the volume header `block_size`: any power of two of at least 512,
  up to Apple's 2 GiB maximum. Volumes with blocks above 64 KiB
  (`newfs_hfs -b`) now open. Reads no longer size a buffer by the block size
  (at most 64 KiB, `extents::MAX_READ_BUFFER`), so a crafted 2 GiB block size
  cannot force a multi-gigabyte allocation, and block-to-byte offsets use
  checked arithmetic.
- A folder that reappears inside its own subtree, a leaf chain that loops, an
  index node pointing back up the tree, and an overflow extent record with no
  extents now fail with an error. They used to overflow the stack (an abort)
  or loop forever. `walk` no longer recurses, and stops at 1024 levels.
- Resource forks read their own overflow extents; they were given the data
  fork's. Attribute forks read theirs from the Attributes B-tree instead of
  coming back truncated.
- The in-memory limit counts the resource fork actually read, not only the
  decompressed size the decmpfs header declares.

## [0.4.0] - 2026-09-19

### Added

- **Extended attributes.** `attributes` module reads the Attributes B-tree;
  `HfsVolume::get_xattr` and `HfsVolume::list_xattrs` expose it. The tree is
  read on first use, so a damaged one fails only the calls that need it rather
  than `HfsVolume::open`
- `testutil::HfsPlusImageBuilder::add_file_with_xattrs` builds a file with
  extended attributes and a resource fork
- `XattrEntry` and the re-exported `XattrKind` classify each listed attribute
  as user data or compression machinery. Nothing is filtered out, so a caller
  reading the volume still sees everything on it, but one replicating metadata
  onto an extracted file can skip the attributes that would break it —
  `read_file` has already applied them
- `ForkData` and `ExtentDescriptor` derive `PartialEq` and `Eq`

### Changed

- **Breaking behaviour:** `stat` derives its kind from the file mode, so a
  symlink is `EntryKind::Symlink` in `stat` as it always was in
  `list_directory`, instead of `File` in one and `Symlink` in the other
- **Breaking behaviour:** `list_directory` and `walk` report the decmpfs
  uncompressed size for a compressed file, matching `stat`; the raw data
  fork of such a file is empty, so listings previously said 0 where `stat`
  said the real length
- **Breaking:** `btree::search_btree` takes a fallible comparator
  (`Fn(&[u8]) -> Result<Ordering>`). A B-tree key that cannot be decoded now
  fails the operation with the parse error instead of ordering `Less`, which
  silently steered the search past the damage and reported records that
  exist — catalog entries, overflow extents, extended attributes — as absent
- **Breaking behaviour:** `read_file` and `read_file_to` now decompress
  transparently compressed (`decmpfs`) files. Their data fork is empty, so
  these previously returned zero bytes for a file `stat` reported as
  non-empty — most files on a macOS system volume are stored this way
- **Breaking behaviour:** `open_file` fails on a compressed file instead of
  returning a reader over the empty data fork, which would have reported a
  successful read of nothing. Use `read_file`
- **Breaking:** `FileStat` gains `compression`, and its `size` is the
  decompressed size for a compressed file
- **Breaking:** `list_xattrs` returns `Vec<XattrEntry>` rather than
  `Vec<String>`

## [0.3.0] - 2026-09-07

### Changed

- **Breaking behaviour:** `HfsVolume::read_file` now fails with
  `CorruptedData` when a fork's extents end before its declared
  `logical_size`, instead of returning the truncated bytes as a complete
  file. `read_file_to` is unchanged and still returns the recovered byte
  count, so callers that want the partial data can take it deliberately
- Internal cleanup for the lints added in clippy 1.98

### Added

- `testutil::HfsPlusImageBuilder::add_file_with_declared_size` builds a volume
  whose fork claims more bytes than it allocates, for testing short reads

## [0.2.4] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate

## [0.2.3] - 2026-02-21

### Fixed

- Use checked arithmetic and fallible indexing in B-tree and catalog parsing to prevent panics on malformed images

## [0.2.2] - 2026-02-16

### Added

- `testutil` feature with `HfsPlusImageBuilder` for generating synthetic HFSX images in memory
- Synthetic image tests exercising volume header parsing, directory listing, file reading, walk, stat, and streaming I/O — all without external fixtures

### Changed

- Rust edition upgraded from 2021 to 2024
- Renamed test fixture `kdk.raw` → `hfsp.raw`

## [0.2.1] - 2026-02-16

### Fixed

- Clippy warnings: `derivable_impls`, `manual_is_multiple_of`, `ptr_arg`, `empty_line_after_doc_comments`
- Rustdoc warnings: escaped `Vec<u16>` in doc comments

## [0.2.0] - 2026-02-11

### Changed

- Fixture-dependent tests now use `#[ignore]` instead of silent path-exists guards

## [0.1.0] - 2026-02-10

### Added

- HFS+ and HFSX (case-sensitive) volume parsing
- B-tree catalog traversal
- Extent overflow file handling
- `ForkReader` with `Read + Seek` streaming I/O
- Unicode filename decomposition
- Directory listing, file reading, recursive walk
- Path resolution (Unix-style paths)
- File metadata (BSD permissions, timestamps, fork info)
