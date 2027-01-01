# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.6.1] - 2027-01-01

### Added

- `catalog::UF_COMPRESSED` and `InodeVal::has_compressed_flag`.
- `MAX_DECMPFS_XATTR_BYTES` (64 KiB): caps data-stream `com.apple.decmpfs`
  attributes before buffering, matching `hfsplus`.

### Fixed

- Gate transparent decompression, `FileStat::compression`, listed sizes, and
  `list_xattrs` / `list_xattrs_by_oid` classification on regular files carrying
  `UF_COMPRESSED`, matching macOS (`bsd/kern/decmpfs.c`). Unflagged files,
  directories, and special files ignore `com.apple.decmpfs` and treat it (and
  `com.apple.ResourceFork`) as `XattrKind::User`.
- Isolate corrupt `com.apple.decmpfs` headers during `list_directory` and
  `walk` (degrading to `inode.size()` so siblings stay listable) while
  keeping `stat`, `read_file*`, `open_file`, and structural/limit errors
  strict.
- Read only the 16-byte header of a data-stream `com.apple.decmpfs` attribute
  during listings, `stat`, and `open_file`, and reject streams exceeding
  `MAX_DECMPFS_XATTR_BYTES` with `CorruptedData`.
- Avoid a duplicate catalog path resolution in `open_file`.

## [0.6.0] - 2026-12-27

### Added

- `DirEntry::name_str` and `WalkEntry::path_str`: strict UTF-8 decoding
  accessors that fail loudly with `CorruptedData` on invalid UTF-8 (and on `/`
  in a walked path component).
- `ApfsVolume::resolve_components`, `read_file_by_oid`,
  `read_file_to_by_oid`, `list_directory_by_oid`, `stat_by_oid`,
  `list_xattrs_by_oid`, and `get_xattr_by_oid`, which operate on raw bytes or
  OIDs from a listing.

### Changed

- **Breaking:** `DirEntry::name` is now `Vec<u8>` (the raw stored bytes,
  without its terminating NUL) instead of `String`, and `WalkEntry::components`
  is `Vec<Vec<u8>>` instead of `path: String`. Listings and `walk` never fail
  or escape on invalid UTF-8; display escaping belongs to callers.

### Fixed

- Path lookup (`exists`, `read_file` and the other path methods) compares the
  stored name bytes, not a lossily decoded string. Two names that differ only
  in invalid UTF-8 both decoded to `x\u{FFFD}`, and a path naming that string
  returned whichever came first.

## [0.5.2] - 2026-12-23

### Changed

- Internal pins follow cmpfs 0.1.3

## [0.5.1] - 2026-12-18

### Added

- LZBITMAP files (decmpfs types 13 and 14) read, through `cmpfs`. On both
  cryptexes every one verifies against its seal data hashes, which confirms
  that resource-fork hashes cover the decompressed bytes.
- `ApfsVolume::set_verify_seal` and `verify_seal` (on by default). Off skips
  every seal check, catalog hashes, a broken seal and file data hashes, and
  lets `get_xattr` return data-stream values; such reads are unverified.
  Fletcher checksums and limits still apply.
- `ApfsVolume::volumes` lists every volume in a container as `VolumeEntry`
  (slot index, OID, and name, raw role and encryption flag from its
  checksum-verified superblock). A damaged volume is reported in its own entry
  instead of failing the listing.
- `ApfsVolume::open_volume` mounts the volume in a given slot, with the same
  checksums, decompression and in-memory limit as `open`, which now shares its
  open sequence.
- `VolumeDetails` also reports `sealed`, `uuid` and `volume_group_id`.
- `superblock::APFS_VOL_ROLE_*`, `APFS_FS_UNENCRYPTED` and
  `APFS_INCOMPAT_SEALED_VOLUME`; `object::OBJECT_TYPE_FEXT_TREE`.

### Fixed

- Sealed volumes (the macOS System volume, cryptexes) can be read. Their
  catalog is a hashed tree of headerless nodes, which failed every listing
  with `InvalidChecksum`; each node is now verified against the SHA-2 hash its
  parent stores, and the root against the integrity metadata's root hash.
  File extents come from the fext tree.
  A broken seal or unknown hash type is `Unsupported`. Checked on real iOS 16.5
  and macOS 14.6 cryptexes, where every file now reads, LZBITMAP included. New
  dependency: `sha2`.
- File contents on sealed volumes are verified against the seal's per-file
  data hashes before they are returned, in `read_file`, `read_file_to`,
  `open_file` and compressed reads. A mismatch, or a file without hashes, is
  `CorruptedData`; `get_xattr` of a data-stream attribute is `Unsupported`.
  A broken seal now fails verified reads rather than the open.
- `read_file` and data-stream xattr reads fail with `CorruptedData` when the
  extents end before the declared size, instead of returning a short buffer.
  `read_file_to` still streams what exists and returns the shorter count;
  `open_file` now fails with `UnexpectedEof` past the last extent rather than
  inventing a zero-filled tail.
- `object::OBJ_VIRTUAL`, `OBJ_EPHEMERAL` and `OBJ_PHYSICAL` had the wrong
  values; they now match the spec (0, 0x80000000, 0x40000000), so
  `ObjectHeader::is_physical` and `storage_type` classify real objects
  correctly. A catalog tree that is not virtual is now `Unsupported`.
- An extent at physical block 0 is a hole and reads as zeros, instead of
  returning block 0 of the container.

### Performance

- Catalog, object map and fext scans descend straight to the first matching
  record instead of reading every node before it, so listing a directory
  costs O(log n + entries) rather than growing with its position in the
  catalog. Walking the iOS 16.5 app cryptex reads 66% fewer nodes.
- Verified B-tree nodes are cached per volume, so a node is read, and on a
  sealed volume hashed, once rather than on every visit. Bounded at 64 MiB
  (`DEFAULT_NODE_CACHE_LIMIT`), changed with
  `ApfsVolume::set_node_cache_limit`. Nodes read with seal verification off
  are not cached. Walking the macOS 14.6 app cryptex is 35x faster.
- Listing a directory, `stat` and reading a file fetch an inode and its
  decmpfs or symlink attribute in one descent, with a cursor that carries on
  into the next leaf when the attribute is stored there. With the cache off,
  walking a cryptex reads 40% fewer nodes.

## [0.5.0] - 2026-12-04

### Added

- `ApfsVolume::set_max_in_memory` and `DEFAULT_MAX_IN_MEMORY` (4 GiB): the
  largest file `read_file` buffers in memory, checked against its resolved
  (decompressed) size before its contents are read, and the largest extended
  attribute any read loads.

### Changed

- **Breaking:** in-memory reads are bounded by default. A volume opens with a
  4 GiB limit; raise it with `set_max_in_memory(Some(n))` or remove it with
  `set_max_in_memory(None)`. File contents read through `read_file_to` or
  `open_file` are not limited.
- **Breaking:** new `ApfsError::OutputTooLarge` variant.

### Fixed

- B-tree lookups and scans no longer overflow the stack on a node that points
  at itself or an ancestor: each child must sit one level below its parent,
  trees are capped at 16 levels, and a scan refuses a node reached twice.
- `walk` no longer overflows the stack on a directory cycle; it refuses a
  directory reached twice and nesting past 1024 levels.
- A data-stream xattr larger than its extents is rejected before it is read,
  so a crafted sparse attribute cannot materialise its holes in memory.
- An extent whose physical offset overflows is rejected instead of panicking
  in debug builds and reading the wrong data in release.
- Keys stored out of order are reported as `InvalidBTree` rather than tripping
  a debug assertion.
- The checkpoint scan at open ignores the non-contiguous flag bit in the block
  count, caps the count by the container size and stops at the end of the
  image, so a crafted count no longer means up to 2^31 reads. A non-contiguous
  checkpoint area is not scanned linearly; the block-zero superblock is used.
- `ApfsForkReader::seek` no longer wraps positions above `i64::MAX`; an
  overflowing seek fails with `InvalidInput`.
- `read_file` resolves the path and reads the decmpfs attribute once, and holds
  the bytes it writes to the in-memory limit as well as the declared size.

- Harden B-tree parsing: out-of-range `btn_table_space_off`/`val_off` and an
  untrusted `btn_nkeys` allocation count now return `ApfsError::InvalidBTree`
  instead of panicking or aborting.
- Validate container `block_size` against the spec range (a power of two,
  4096..=65536) and cap the xattr data-stream allocation hint, so a crafted
  superblock cannot force a multi-gigabyte allocation; an out-of-range size is
  `CorruptedData`. Block offsets now use checked arithmetic.

## [0.4.1] - 2026-10-06

### Changed

- `criterion` dev-dependency moved to 0.7. Benchmarks only; no change to the
  library. Not 0.8: it depends unconditionally on `alloca`, whose build script
  compiles C, which would put a C toolchain on the path of anyone building the
  benchmarks.

## [0.4.0] - 2026-09-19

### Added

- **Extended attributes.** `ApfsVolume::get_xattr` and
  `ApfsVolume::list_xattrs`, resolving both embedded values and values held in
  a data stream — the form resource forks always take
- `XattrEntry` and the re-exported `XattrKind` classify each listed attribute
  as user data or compression machinery. Nothing is filtered out, so a caller
  reading the volume still sees everything on it, but one replicating metadata
  onto an extracted file can skip the attributes that would break it —
  `read_file` has already applied them
- `catalog::lookup_xattr_value` returns the new `catalog::XattrValue`, which
  distinguishes the two storage forms; `catalog::list_xattr_names` scans an
  inode's attribute records

### Changed

- **Breaking behaviour:** `list_directory` and `walk` report the size `stat`
  reports: the decmpfs uncompressed size for a compressed file and the
  target length for a symlink, where the inode itself records 0. A listing
  and a `stat` of the same path no longer disagree
- **Breaking behaviour:** a catalog or object-map key that cannot be decoded
  fails the lookup or scan with `CorruptedData` instead of ordering `Less`,
  which silently steered the search past the damage and reported records
  that exist as absent
- **Breaking behaviour:** every b-tree, object-map and volume-superblock
  block is Fletcher-64 verified on read, failing with `InvalidChecksum`
  instead of parsing a corrupt block as if it were intact. Container
  superblock and checkpoint reads were already verified. Measured against
  the fixture image before the switch: every block those paths touch
  passes, so healthy volumes are unaffected
- **Breaking behaviour:** `read_file` and `read_file_to` now decompress
  transparently compressed (`decmpfs`) files, which previously read as empty
- **Breaking behaviour:** `open_file` fails on a compressed file instead of
  returning a reader over the empty data fork. Use `read_file`
- **Breaking:** `FileStat` gains `compression`, and its `size` is the
  decompressed size for a compressed file
- **Breaking:** `ApfsError` gains a `Compression` variant
- **Breaking:** `list_xattrs` returns `Vec<XattrEntry>` rather than
  `Vec<String>`
- `catalog::lookup_xattr` keeps its signature and still rejects data-stream
  attributes; it is now a wrapper over `lookup_xattr_value`

## [0.3.0] - 2026-09-07

### Added

- `ApfsError::Unsupported` for images that use a feature the reader does not implement, keeping those cases distinct from `CorruptedData`
- `catalog::lookup_xattr` and `catalog::SYMLINK_XATTR_NAME` for reading an inode's extended attribute by name. Attributes stored as a data stream rather than embedded in the record are reported as `ApfsError::Unsupported`
- `catalog::FileExtentRecord`, pairing a file extent's value with the logical
  address from its key

### Fixed

- Sparse files no longer read back scrambled. An extent's logical offset lives
  in its key, and `catalog::lookup_extents` discarded it, so both readers
  reconstructed positions by summing the lengths of preceding extents. Across
  a hole that sum under-counts, placing every later extent at the wrong
  logical offset and returning real data from the wrong part of the file with
  no error. Extents are now placed at the address from their own record, and a
  hole reads as zeros

### Changed

- **Breaking:** `catalog::lookup_extents` returns `Vec<FileExtentRecord>`
  rather than `Vec<FileExtentVal>`, and `extents::read_file_data` and
  `extents::ApfsForkReader::new` take the new type. `FileExtentVal` itself is
  unchanged; it models the on-disk value, which does not contain the address
- `ApfsForkReader` returns zeros when reading inside a hole instead of failing
  with `UnexpectedEof`

### Changed

- **Breaking:** the `btree` module is no longer public. Its comparator contract fails silently when broken, so callers are served by `ApfsVolume` and the `catalog`, `omap` and `superblock` helpers, which own their comparators
- `btree_lookup` documents the ordering contract its comparator has to satisfy. Debug builds now panic when a comparator disagrees with a node's on-disk key order, instead of silently reporting a miss for a key that is present

### Fixed

- Reject file extents whose physical block number overflows the device address
  space instead of wrapping and reading from an unrelated offset

- Symlink targets are now read from the `com.apple.fs.symlink` extended attribute, where APFS stores them. `read_file` and `read_file_to` previously returned empty data for every symlink, and `stat` reported size 0, because symlink inodes carry no extents

## [0.2.4] - 2026-04-12

### Changed

- Include `LICENSE` file in the published crate

## [0.2.3] - 2026-02-21

### Fixed

- Use checked arithmetic and fallible indexing in APFS xfield parsing to prevent panics on malformed images

## [0.2.2] - 2026-02-16

### Changed

- Rust edition upgraded from 2021 to 2024

### Fixed

- Clippy fixes for Rust 2024 edition
- Removed `#[allow(clippy::too_many_arguments)]` by refactoring B-tree traversal parameters into `BTreeParams` struct

## [0.2.1] - 2026-02-16

### Fixed

- Clippy warnings: `empty_line_after_doc_comments`, `unnecessary_cast`, `too_many_arguments` allow
- Formatting drift in benchmark and source files

## [0.2.0] - 2026-02-11

### Changed

- Fixture-dependent tests now use `#[ignore]` instead of silent path-exists guards

### Added

- Self-contained unit tests for Fletcher-64 checksum, superblock magic validation,
  DrecVal parsing, and FileExtentVal length masking

## [0.1.0] - 2026-02-10

### Added

- APFS container and volume superblock parsing
- Fletcher-64 checksum verification
- Checkpoint descriptor scanning
- Object Map B-tree resolution
- Catalog B-tree traversal (inodes, directory records, file extents)
- `ApfsForkReader` with `Read + Seek` streaming I/O
- Directory listing, file reading, recursive walk
- Path resolution (Unix-style paths)
