# HFS+ Format Specification

This document describes the HFS+ / HFSX on-disk format as implemented by the hfsplus library.

## Overview

HFS+ (Hierarchical File System Plus) is Apple's filesystem format used from Mac OS 8.1 (1998) through macOS 10.15 (2019). HFSX is the case-sensitive variant introduced in Mac OS X 10.3.

```
+----------------------------+
| Reserved (1024 bytes)      |  Boot blocks
+----------------------------+
| Volume Header (512 bytes)  |  At offset 1024
+----------------------------+
| Allocation Bitmap          |  Block usage tracking
+----------------------------+
| Extents Overflow B-tree    |  Extra extent records
+----------------------------+
| Catalog B-tree             |  File/folder metadata
+----------------------------+
| Attributes B-tree          |  Extended attributes
+----------------------------+
| Data blocks                |  File data
+----------------------------+
| Alternate Volume Header    |  Backup at -1024 from end
+----------------------------+
```

## Volume Header

The volume header is **512 bytes** at **offset 1024** from the start of the volume.

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 2 | u16 BE | Signature: `0x482B` (H+) or `0x4858` (HX) |
| 2 | 2 | u16 BE | Version: 4 (HFS+) or 5 (HFSX) |
| 4 | 4 | u32 BE | Attributes |
| 8 | 4 | u32 BE | Last mounted version |
| 12 | 4 | u32 BE | Journal info block |
| 16 | 4 | u32 BE | Creation date |
| 20 | 4 | u32 BE | Modification date |
| 24 | 4 | u32 BE | Backup date |
| 28 | 4 | u32 BE | Checked date |
| 32 | 4 | u32 BE | File count |
| 36 | 4 | u32 BE | Folder count |
| 40 | 4 | u32 BE | Block size |
| 44 | 4 | u32 BE | Total blocks |
| 48 | 4 | u32 BE | Free blocks |
| 52 | 4 | u32 BE | Next allocation |
| 56 | 4 | u32 BE | Resource clump size |
| 60 | 4 | u32 BE | Data clump size |
| 64 | 4 | u32 BE | Next catalog ID |
| 68 | 4 | u32 BE | Write count |
| 72 | 8 | u64 BE | Encoding bitmap |
| 80 | 32 | bytes | Finder info (8 x u32) |
| 112 | 80 | ForkData | Allocation file |
| 192 | 80 | ForkData | Extents file |
| 272 | 80 | ForkData | Catalog file |
| 352 | 80 | ForkData | Attributes file |
| 432 | 80 | ForkData | Startup file |

### Signatures

| Value | Version | Name | Description |
|-------|---------|------|-------------|
| `0x482B` | `4` | HFS+ | Standard Mac OS Extended |
| `0x4858` | `5` | HFSX | Case-sensitive Mac OS Extended |

`VolumeHeader::parse` requires exact `(signature, version)` pairs (`(H+, 4)`
or `(HX, 5)`), matching Apple's `hfs_ValidateHFSPlusVolumeHeader`
(`core/hfs_vfsutils.c:120-137`). Cross-pairs (`H+/5`, `HX/4`) return
`UnsupportedVersion`.

### Volume attributes

`VolumeHeader::attributes` wraps the raw 32-bit field in `VolumeAttributes`
(`core/hfs_format.h:591-622`), preserving unknown and reserved bits:

| Bit | Mask | Constant | Description |
|----:|------|----------|-------------|
| 7 | `0x0000_0080` | `HARDWARE_LOCK` | Volume locked by hardware |
| 8 | `0x0000_0100` | `UNMOUNTED` | Volume was cleanly unmounted |
| 9 | `0x0000_0200` | `SPARED_BLOCKS` | Bad blocks spared |
| 10 | `0x0000_0400` | `NO_CACHE_REQUIRED` | Do not cache volume blocks |
| 11 | `0x0000_0800` | `BOOT_INCONSISTENT` | Boot volume inconsistent (System 7.6+) |
| 12 | `0x0000_1000` | `CNIDS_REUSED` | Catalog node IDs reused |
| 13 | `0x0000_2000` | `JOURNALED` | Volume has a journal |
| 14 | `0x0000_4000` | `INCONSISTENT` | Runtime corruption detected |
| 15 | `0x0000_8000` | `SOFTWARE_LOCK` | Volume locked by software |
| 29 | `0x2000_0000` | `EXPANDED_TIMES` | Expanded / non-Mac OS native timestamps |
| 30 | `0x4000_0000` | `CONTENT_PROTECTION` | Per-file content protection |
| 31 | `0x8000_0000` | `UNUSED_NODE_FIX` | Unused Catalog B-tree nodes zero-filled |

`VolumeHeader::journal_state()` (forwarded by `HfsVolume::journal_state()`)
combines `JOURNALED`, `UNMOUNTED`, and `journal_info_block` with zero extra I/O
into `JournalState` (`#[non_exhaustive]`):

- `None`: `JOURNALED` is clear (any non-zero `journal_info_block` is ignored, matching xnu).
- `InvalidInfoBlock`: `JOURNALED` is set but `journal_info_block == 0`.
- `Clean`: `JOURNALED` and `UNMOUNTED` are set and `journal_info_block != 0`.
- `DirtyReplayPending`: `JOURNALED` is set, `UNMOUNTED` is clear, and `journal_info_block != 0`.

Because it never reads the Journal Info Block or journal header, `JournalState`
cannot distinguish an external journal or confirm `journal_header.start == end`
on disk. `INCONSISTENT` is orthogonal and exposed directly on
`VolumeAttributes::is_inconsistent()`.

### Dates

HFS+ dates are **seconds since 1904-01-01 00:00:00 UTC**. To convert to Unix time, subtract 2082844800.

## Fork Data

Each special file is described by a Fork Data structure (80 bytes):

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 8 | u64 BE | Logical size |
| 8 | 4 | u32 BE | Clump size |
| 12 | 4 | u32 BE | Total blocks |
| 16 | 64 | ExtentDescriptor[8] | First 8 extents |

### Extent Descriptor (8 bytes)

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 4 | u32 BE | Start block |
| 4 | 4 | u32 BE | Block count |

## B-tree Structure

HFS+ uses B-trees for the catalog, extents, and attributes files. Each B-tree has a header node at node 0.

### B-tree Header Record

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 2 | u16 BE | Tree depth |
| 2 | 4 | u32 BE | Root node |
| 6 | 4 | u32 BE | Leaf records |
| 10 | 4 | u32 BE | First leaf node |
| 14 | 4 | u32 BE | Last leaf node |
| 18 | 2 | u16 BE | Node size |
| 20 | 2 | u16 BE | Max key length |
| 22 | 4 | u32 BE | Total nodes |
| 26 | 4 | u32 BE | Free nodes |

### Node Types

| Value | Type | Description |
|-------|------|-------------|
| -1 | Leaf | Contains records |
| 0 | Index | Points to child nodes |
| 1 | Header | B-tree header |
| 2 | Map | Node allocation bitmap |

### Empty and Optional System B-trees

- **Apple xnu** (`apple-oss-distributions/hfs`): `core/hfs_vfsutils.c` mounts
  `extentsFile` unconditionally via `BTOpenPath`. Optional system files
  (`attributesFile`, `startupFile`) are gated on `totalBlocks != 0`
  (`hfs_vfsutils.c:494,546`). Once opened, `core/hfs_cnode.c`
  (`hfs_getnewvnode`) rejects `howmany(logicalSize, blockSize) > totalBlocks`
  (`EINVAL`), and `core/BTree.c` (`BTOpenPath`) rejects `logicalSize < 512`
  (`kMinNodeSize`). Verified on macOS 26.7.4: an `attributesFile` with
  `totalBlocks == 0` and non-zero `logicalSize` mounts normally with
  attributes absent, whereas `totalBlocks > 0` with `logicalSize < 512` or
  `logicalSize > totalBlocks * blockSize` is refused at mount even though
  `fsck_hfs` reports the volume OK.
- **Apple `fsck_hfs`** (`lib_fsck_hfs/dfalib/SVerify1.c`): gates
  `attributesFile` on `totalBlocks == 0` (`:730`) and checks `totalBlocks`
  against the sum of extent block counts, without validating `logicalSize`.
- **Linux** (`fs/hfsplus`): opens `ext_tree` unconditionally (`super.c:764`,
  `btree.c` rejects `first_blocks == 0`), gates `attr_tree` on
  `attr_file.total_blocks != 0` (`super.c:775`), and rejects
  `logical_size > total_blocks * block_size` (`hfsplus_system_read_fork`).
- **This crate:** `HfsVolume` loads both `extents_file` and `attributes_file`
  lazily and treats either as absent when `total_blocks == 0` (matching xnu,
  `fsck_hfs`, and Linux). When `total_blocks > 0`, `btree::read_btree_header`
  rejects `logical_size < 512` (matching `BTOpenPath`),
  `logical_size > total_blocks * block_size` (matching xnu `hfs_getnewvnode` and
  Linux `hfsplus_system_read_fork`), and missing extents with `InvalidBTree`.
  `HfsVolume::open` also rejects `catalog_btree_header.root_node == 0`.

### System B-tree overflow extents and straddling nodes

- The Extents Overflow B-tree (CNID 3) is always read strictly from its eight
  inline extent descriptors (matching xnu and `fsck_hfs`, which forbid CNID 3
  from overflowing).
- Catalog (CNID 4) and Attributes (CNID 8) B-trees resolve overflow extents
  from CNID 3 lazily on the first node read outside the eight inline extents
  (capped at `extents::MAX_FORK_EXTENTS`, 65,536 descriptors), keeping
  `HfsVolume::open` lazy.
- `btree::read_node` reads nodes piece-by-piece whenever a node straddles two
  or more non-adjacent extents, using a single `seek` + `read_exact` fast path
  when the node fits within one extent.

## Catalog Records

The catalog B-tree maps (parent CNID, name) → record.

### Record Types

| Value | Type | Description |
|-------|------|-------------|
| 1 | Folder | Directory record |
| 2 | File | File record |
| 3 | Folder thread | Maps CNID → parent |
| 4 | File thread | Maps CNID → parent |

### Special CNIDs

| CNID | Name | Description |
|------|------|-------------|
| 1 | Root parent | Parent of root folder |
| 2 | Root folder | The filesystem root `/` |
| 3 | Extents file | Extents overflow B-tree |
| 4 | Catalog file | Catalog B-tree |
| 5 | Bad blocks | Bad allocation blocks |
| 6 | Allocation file | Allocation bitmap |
| 7 | Startup file | Boot file |
| 8 | Attributes file | Extended attributes |
| 15 | Repair catalog | Repair data |
| 16 | Bogus folder | First user CNID |

### Volume name

The volume header holds no name. The root folder's thread record, keyed by
(2, empty name), names its parent (1) and the volume name, and the root
folder's own record is keyed by (1, volume name). xnu reads it this way at
mount: `hfs_mounthfsplus` calls `cat_idlookup(hfsmp, kHFSRootFolderID, ...)`
and copies the resulting name into `vcbVN` (`core/hfs_vfsutils.c`).
`cat_idlookup` reads the thread record, then looks up the folder record it
names (`core/hfs_catalog.c`).

### Finder information

Both `HFSPlusCatalogFile` and `HFSPlusCatalogFolder` store 32 bytes of Finder
metadata immediately after `HFSPlusBSDInfo` (record offset 48..80): 16 bytes
of `userInfo` followed by 16 bytes of opaque extended `finderInfo`
(`FndrOpaqueInfo`), defined in `core/hfs_format.h` (`apple-oss-distributions/hfs`):

| Record | `userInfo` struct | Fields (big-endian) |
|--------|-------------------|---------------------|
| File | `FndrFileInfo` | `fdType` (`[u8; 4]`), `fdCreator` (`[u8; 4]`), `fdFlags` (`u16`), `fdLocation.{v, h}` (`i16`, `i16`), `opaque` (`i16`) |
| Folder | `FndrDirInfo` | `frRect.{top, left, bottom, right}` (`i16` × 4), `frFlags` (`u16`), `frLocation.{v, h}` (`u16`, `u16`), `opaque` (`i16`) |

Symbolic links on HFS+ are regular file records whose POSIX `fileMode` sets
`S_IFLNK` (`0o120000`) and whose `userInfo` carries `kSymLinkFileType`
(`'slnk'`) and `kSymLinkCreator` (`'rhap'`).

### Catalog record flags

Both `HFSPlusCatalogFile` and `HFSPlusCatalogFolder` begin with `recordType`
followed by a 16-bit big-endian `flags` word (record offset 2..4). The bitmasks
from `core/hfs_format.h:342-380` (`apple-oss-distributions/hfs`) are exposed
as `catalog::FLAG_*`:

| Bitmask | Constant | xnu Name | Meaning |
|---------|----------|----------|---------|
| `0x0001` | `FLAG_FILE_LOCKED` | `kHFSFileLockedMask` | File is locked/immutable (exempt for folders on macOS) |
| `0x0002` | `FLAG_THREAD_EXISTS` | `kHFSThreadExistsMask` | Matching thread record exists in the catalog |
| `0x0004` | `FLAG_HAS_ATTRIBUTES` | `kHFSHasAttributesMask` | Record has extended attributes in the Attributes B-tree |
| `0x0008` | `FLAG_HAS_SECURITY` | `kHFSHasSecurityMask` | Record has security metadata (ACLs) |
| `0x0010` | `FLAG_HAS_FOLDER_COUNT` | `kHFSHasFolderCountMask` | Folder maintains its direct subfolder count |
| `0x0020` | `FLAG_HAS_LINK_CHAIN` | `kHFSHasLinkChainMask` | Record participates in a hard-link chain |
| `0x0040` | `FLAG_HAS_CHILD_LINK` | `kHFSHasChildLinkMask` | Folder contains a directory hard link |
| `0x0080` | `FLAG_HAS_DATE_ADDED` | `kHFSHasDateAddedMask` | Extended Finder metadata carries `date_added` |

On macOS, `kHFSFileLockedMask` enforces immutability on files (while folders
are exempt), `kHFSHasAttributesMask` gates Attributes B-tree lookups, and
`kHFSHasSecurityMask` gates ACL/security lookups.

**This crate:** `CatalogFile::flags`, `CatalogFolder::flags`, and
`FileStat::flags` expose the raw on-disk `u16` without suppressing bits.
`CatalogFile::is_locked` tests `FLAG_FILE_LOCKED`; `FileStat::is_locked`
returns `false` for `EntryKind::Directory` to match macOS's folder exemption
(callers inspecting the raw bit on a folder read `flags` directly).
`list_xattrs*` and `get_xattr*` are intentionally **not** gated on
`FLAG_HAS_ATTRIBUTES` or `FLAG_HAS_SECURITY` so forensic callers still observe
on-disk extended attributes and security metadata even when those flags are
clear.

### Names containing `/`

A catalog name may contain `/`; classic Mac OS used `:` as its separator. On
macOS the POSIX layer swaps the two: HFS passes `altslash` `':'` to xnu's
`utf8_encodestr` and `utf8_decodestr` (`bsd/vfs/vfs_utfconv.c`), which turn an
on-disk `/` into `:` in a path and a `:` in a path back into `/`. An on-disk
`:` is left alone, so macOS shows it but cannot look it up; macOS never writes
one. The Sleuth Kit (`HFS_U16U8_FLAG_REPLACE_SLASH`) and libfshfs present
names the same way.

`walk` paths and path lookups follow this convention. A path component with a
`:` that matches no on-disk `/` name is tried verbatim, so a literal `:` is
still reachable. Listings report names as stored. A folder holding both `a/b`
and `a:b` gives two entries the path `a:b`; `walk` and `list_directory` refuse
it rather than report a path that reaches only one.

## Attributes B-tree

Extended attributes live in their own B-tree, in the fork the volume header
calls `attributesFile`. Keys are `HFSPlusAttrKey` (`core/hfs_format.h`):

| Offset | Size | Field |
|-------:|-----:|-------|
| 0 | 2 | `keyLength`, counting everything after itself |
| 2 | 2 | `pad` |
| 4 | 4 | `fileID` |
| 8 | 4 | `startBlock` |
| 12 | 2 | `attrNameLen`, in UTF-16 code units |
| 14 | .. | `attrName`, UTF-16 big-endian |

`kHFSPlusAttrKeyMinimumLength` is 12, so a key with an `n`-character name has
`keyLength = 12 + 2n`. The value starts at `keyLength + 2`, padded to even
alignment — the same rule the catalog uses.

### Key ordering

`fileID`, then the name, then `startBlock`. The name comparison is binary over
UTF-16 code units, **not** the case-folding comparison the catalog uses on
HFSX. From `hfs_attrkeycompare` (`core/hfs_xattr.c`): *"The name portion of the
key is compared using a 16-bit binary comparison."*

### Record types

| Value | Name | Layout |
|------:|------|--------|
| `0x10` | `kHFSPlusAttrInlineData` | `recordType u32`, `reserved[2] u32`, `attrSize u32`, then the value |
| `0x20` | `kHFSPlusAttrForkData` | `recordType u32`, `reserved u32`, then an `HFSPlusForkData` to read the value from |
| `0x30` | `kHFSPlusAttrExtents` | overflow extents for a fork of more than eight |

An attribute large enough for a fork record is read exactly like file data.

## Transparent compression (decmpfs)

A compressed file's data fork is empty and its catalog `logicalSize` is 0. The
real bytes are reached through the `com.apple.decmpfs` attribute above, and —
for the resource-fork compression types — through the file's **resource fork**
from its catalog record. HFS+ has a real resource fork, so unlike APFS it does
not need a `com.apple.ResourceFork` attribute.

Following Apple's `hfs_file_is_compressed` (`core/hfs_vnops.c:343`) and
`decmpfs_file_is_compressed` (`bsd/kern/decmpfs.c:838`), `HfsVolume` only
treats a regular file as compressed when `UF_COMPRESSED` (`0x20` in
`HfsPlusBsdInfo::owner_flags`) is set. When `UF_COMPRESSED` is clear, any
`com.apple.decmpfs` attribute is left inert, the data fork is read directly,
and `list_xattrs` classifies attributes as `XattrKind::User` (matching
`hfs_hides_xattr` in `core/hfs_vnops.c:447` and `decmpfs_hides_xattr` in
`bsd/kern/decmpfs.c:1071`).

In directory listings and `walk()`, a malformed `com.apple.decmpfs` header
(`HfsPlusError::Compression`) on one `UF_COMPRESSED` file degrades to the raw
data-fork size so healthy siblings remain listable; `stat`, `read_file`,
`read_file_to`, and `open_file` on that file still fail strictly.

`HfsVolume::get_xattr` and `get_xattr_by_id` route `"com.apple.ResourceFork"`
(`RESOURCE_FORK_XATTR_NAME`) to the file's catalog resource fork (returning
`None` when empty or for directories), matching `hfs_vnop_getxattr`
(`core/hfs_xattr.c:403`) and ignoring any ghost Attributes B-tree record with
that name. `attributes::lookup` remains raw for forensic inspection, and
`list_xattrs` lists Attributes B-tree entries only (without synthesizing
`"com.apple.ResourceFork"`).

The attribute layout and the compression types are documented in
[`cmpfs/docs/FORMATS.md`](../../cmpfs/docs/FORMATS.md).

## Unicode Handling

HFS+ file names use a decomposed Unicode variant (similar to NFD but with Apple-specific rules). The catalog B-tree key contains the name length (u16) followed by UTF-16BE characters.

Binary (case-sensitive) catalog comparison is selected only when the volume
signature is `'HX'` (HFSX) **and** the catalog B-tree header sets
`key_compare_type` to `kHFSBinaryCompare` (`0xBC`), matching Apple's
`hfs_MountHFSPlusVolume` (`core/hfs_vfsutils.c:450-457`) and Linux
(`fs/hfsplus/btree.c`). All other volumes (including `'HX'` with
`kHFSCaseFolding` `0xCF` and `'H+'` with `0xBC`) use case-insensitive
comparison.

The case-insensitive order is `FastUnicodeCompare` (`core/UnicodeWrappers.c` in apple-oss-distributions/hfs). Each UTF-16 unit is folded through `gLatinCaseFold` below U+0100 and `gLowerCaseTable` above (`core/UCStringCompareData.h`). Units that fold to 0 are ignorable and skipped. The folded names then compare unit by unit, and a name that ends first sorts first. U+0000 folds to 0xFFFF, so a name with NUL sorts after the others. Letters with a canonical decomposition are not folded: names are stored decomposed. Linux's `hfsplus_case_fold_table` folds every unit the same way.

Before invoking `FastUnicodeCompare`, catalog key comparison compares empty
names (thread keys) by length (`CompareExtendedCatalogKeys`,
`core/hfs_catalog.c:3499-3505`), so a folder's thread record `(folderID, "")`
always sorts before valid ignorable-only filenames such as `"\u{200C}"`.

## Known Limitations and Deliberate Differences

- **No HFS+J journal replay:** this read-only parser reads home blocks
  directly without replaying the journal, so a dirty journaled volume yields
  the pre-replay view (same as a Linux read-only mount). `HfsVolume::open`
  intentionally remains non-fatal on dirty volumes; callers can check
  `HfsVolume::journal_state()` and `VolumeHeader::attributes`
  (`VolumeAttributes`) to detect a header-flagged dirty or missing-JIB journal.
- **Strict decmpfs type 3 size checks:** macOS silently truncates or zero-pads
  mismatched decmpfs type 3 outputs while rejecting type 1 with `EINVAL`.
  `cmpfs` rejects size mismatches strictly for all types.
- **No pure-H+ wrapper polyglot trick:** xnu skips checking `drSigWord` for
  an embedded wrapper; `fsck_hfs`, `hfs.util`, `fstyp`, Linux, and this crate
  all reject or ignore it in agreement.
- **Raw UTF-16 names:** listings and `walk()` return raw UTF-16 code units
  (including `.`, `..`, `:`, NUL, and unpaired surrogates) for forensic
  accuracy; extraction callers such as `dpp` guard host paths.
- **Catalog header `attributes` / `maxKeyLength`:** not strictly validated,
  matching xnu (Linux rejects non-canonical values).
- **`treeDepth` and leaf `height`:** `btree::read_btree_header` stores
  `tree_depth`, but descent validates only strictly decreasing `height`
  (capped at `MAX_TREE_DEPTH = 16`) and `scan_leaves` checks
  `kind == NODE_KIND_LEAF` without checking `height`, so trees with
  inconsistent declared depth remain readable for forensic recovery.
- **No allocation bitmap / cross-ownership check:** `volume.rs` parses
  `allocation_file` but nothing reads the bitmap, so cross-linked extents or
  extents into block 0 are served as data (matching xnu; only `fsck_hfs`
  detects them in a second pass).
- **Primary volume header only:** only offset 1024 (`VOLUME_HEADER_OFFSET`) is
  read; the alternate volume header at `-1024` from the end is not checked
  (matching xnu).
- **Duplicate keys (catalog vs attributes):** `HfsVolume::list_directory`
  rejects duplicate catalog path components via `check_unique_paths` (stricter
  than xnu), whereas `attributes::list_names` has no uniqueness check and
  preserves duplicate attribute keys (matching xnu's `listxattr`).
- **CNID 5 / HFC not modeled:** bad-block extents (CNID 5) and Hot File
  Clustering (`.hotfiles.btree`) have no special handling.
- **`com.apple.system.Security` classification:** `cmpfs::classify_xattr`
  classifies every attribute other than `com.apple.decmpfs` (and
  `com.apple.ResourceFork` on compressed files) as `XattrKind::User`, so
  `com.apple.system.Security` is reported as `XattrKind::User`.
- **Not yet implemented:** file (`hlnk`/`hfs+`) and directory (`fdrp`/`MACS`)
  hard-link resolution (currently exposed as empty files), and Apple's frozen
  Unicode 3.2 NFD decomposition table for path lookups (precomposed lookups
  like `"\u{00E9}"` miss decomposed on-disk names).
