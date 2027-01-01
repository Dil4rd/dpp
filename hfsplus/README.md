<div align="center">

# hfsplus

**Cross-platform Rust library for reading Apple HFS+ and HFSX filesystems**

[![Crates.io](https://img.shields.io/crates/v/hfsplus.svg)](https://crates.io/crates/hfsplus)
[![Documentation](https://docs.rs/hfsplus/badge.svg)](https://docs.rs/hfsplus)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-lightgrey)

Parse HFS+ / HFSX volumes from raw disk images on any platform — no kernel drivers or FUSE required.

**Pure Rust, zero unsafe** — works everywhere Rust compiles.

</div>

---

## Why hfsplus?

**hfsplus is the only pure-Rust library for reading HFS+ filesystems with B-tree traversal and extent overflow support.**

| Feature | **hfsplus** | hfsplus-rs | hfs-rs |
|---------|:-----------:|:----------:|:------:|
| HFS+ | ✓ | ✓ | ❌ |
| HFSX (case-sensitive) | ✓ | ❌ | ❌ |
| B-tree catalog | ✓ | ✓ | partial |
| Extent overflow | ✓ | ❌ | ❌ |
| Streaming reads | ✓ | ❌ | ❌ |
| Resource forks | ✓ | ❌ | ❌ |
| Extended attributes | ✓ | ❌ | ❌ |
| decmpfs compression | ✓ | ❌ | ❌ |
| Unicode names | ✓ | ✓ | ❌ |
| Generic `Read+Seek` | ✓ | ❌ | ❌ |
| Minimal dependencies\* | ✓ | ❌ | ❌ |

\* `byteorder` and `thiserror`, plus optional [`cmpfs`](../cmpfs) for the
default-on `decmpfs` feature — all pure Rust. Disable with
`default-features = false` if you only read raw forks. No FFI, no system libs.

> **Example:** macOS Kernel Debug Kit DMGs contain HFSX (case-sensitive HFS+) partitions.
> Most Rust HFS libraries can't read case-sensitive volumes — hfsplus handles both.

## Features

| | |
|---|---|
| **List directories** | Browse filesystem tree with names, sizes, timestamps |
| **Read files** | Extract file contents into memory or stream to a writer |
| **Streaming I/O** | `ForkReader` provides `Read+Seek` access without buffering (including overflow extents via `ForkReader::with_overflow_extents`) |
| **File metadata** | BSD permissions, catalog record `flags` (`is_locked`, `has_attributes`, `has_security`, `has_date_added`), Finder info (`user_info` / `finder_info`), creation/modification dates, fork info |
| **Volume state** | `VolumeAttributes` bitmask and header-derived `journal_state()` with zero extra I/O |
| **Multi-extent B-trees** | Lazy overflow-extent resolution for Catalog (CNID 4) and Attributes (CNID 8) B-trees, including straddling-node reads |
| **Resource forks** | `read_resource_fork()` / `read_resource_fork_by_id()` on `HfsVolume` |
| **Extended attributes** | Read one by name or list them all from the Attributes B-tree |
| **decmpfs** | Transparently compressed files read as their contents (default-on `decmpfs` feature; disable with `default-features = false` to drop `cmpfs` and its codecs) |
| **Recursive walk** | Walk entire filesystem tree with full paths |
| **Path resolution** | Navigate by Unix-style paths (`/Library/Extensions/foo.kext`); a `/` in a name is `:` in a path, as on macOS |
| **Volume name** | `volume_name()` reads it from the root folder thread record |

### Format Support

| Format | Support | Description |
|--------|:-------:|-------------|
| HFS+ | ✓ | Standard Mac OS Extended |
| HFSX | ✓ | Case-sensitive variant |
| Legacy HFS | ❌ | Classic Mac OS (pre-1998) |
| APFS | ❌ | Apple File System (2017+) |

## Quick Start

### Open and Browse

```rust
use hfsplus::HfsVolume;
use std::fs::File;
use std::io::BufReader;

let file = File::open("partition.raw")?;
let mut vol = HfsVolume::open(BufReader::new(file))?;

// List root directory
for entry in vol.list_directory("/")? {
    println!("{:?} {:>12} {}", entry.kind, entry.size, entry.name_str()?);
}
```

### Read a File

```rust
// Read into memory
let data = vol.read_file("/System/Library/Kernels/kernel")?;

// Or stream to a writer (low memory)
let mut out = File::create("kernel")?;
vol.read_file_to("/System/Library/Kernels/kernel", &mut out)?;
```

In-memory reads are capped at 4 GiB by default (`DEFAULT_MAX_IN_MEMORY`), so a
volume declaring a huge file fails with `HfsPlusError::OutputTooLarge` instead
of exhausting memory. The cap covers `read_file`, extended attributes, and
compressed files, which are decompressed whole even by `read_file_to`.
Streaming an uncompressed file is not limited.

```rust
vol.set_max_in_memory(Some(16 << 30)); // raise it
vol.set_max_in_memory(None);           // or disable it
```

### Walk Entire Filesystem

```rust
for entry in vol.walk()? {
    if entry.entry.kind == hfsplus::EntryKind::File {
        println!("{}: {} bytes", entry.path_str()?, entry.entry.size);
    }
}
```

### Streaming File Access

```rust
use std::io::Read;

// Open file for random-access Read+Seek without loading into memory
let mut reader = vol.open_file("/large-file.bin")?;
let mut buf = [0u8; 4096];
let n = reader.read(&mut buf)?;
```

### File Metadata

```rust
let stat = vol.stat("/Library/Extensions/AppleHDA.kext")?;
println!("Size: {} bytes", stat.size);
println!("Owner: {}", stat.permissions.owner_id);
println!("Mode: {:o}", stat.permissions.mode);
println!("Resource fork: {} bytes", stat.resource_fork_size);
```

## Migrating from 0.2

- **Raw UTF-16 entry names (0.7+):** `DirEntry::name`, `catalog::DirRecord::name`,
  and `CatalogThread::node_name` are `Vec<u16>` instead of `String`, and
  `WalkEntry::components` is `Vec<Vec<u16>>` instead of `path: String`. Use
  `name_str()` / `path_str()` for strict decoding or `String::from_utf16_lossy`
  if you want replacement characters. Use `catalog::lookup_catalog_utf16` for
  raw UTF-16 lookups, or `catalog::list_directory_records` to get full catalog
  records in one scan without per-file lookups.
- **Resource-fork overflow fix (0.5+):** `extents::read_fork_data` now takes
  `fork_type` (`FORK_TYPE_DATA` or `FORK_TYPE_RESOURCE`); 0.2.4 gave resource
  forks the data fork's overflow extents.
- **Optional extents B-tree & overflow support (0.8+):**
  `extents::read_fork_data` takes `Option<&BTreeHeaderRecord>` and
  `HfsVolume::open` loads the extents overflow B-tree lazily on first overflow
  lookup (including for catalog/attributes B-trees and `HfsVolume::open_file`),
  treating `extents_file` (and `attributes_file`) as absent when
  `total_blocks == 0` (matching xnu and Linux). Pass `None` when a volume has
  no Extents Overflow file. `BTreeHeaderRecord` stores resolved extent state
  privately (use `btree::read_btree_header` or
  `btree::read_btree_header_with_extents` instead of struct literals), and
  `extents::ForkReader::with_overflow_extents` streams fragmented forks.
- **Finder info & resource forks (0.8+):** `CatalogFile` and `CatalogFolder`
  expose `user_info` (`FileInfo` / `FolderInfo`) and `finder_info: [u8; 16]`,
  and `HfsVolume` provides `read_resource_fork` / `read_resource_fork_by_id`.
- **Zero-codec builds (0.8+):** disable default features
  (`default-features = false`) to drop the `cmpfs` dependency tree when reading
  raw forks only.

## Documentation

| | |
|---|---|
| [Format Specification](docs/FORMATS.md) | HFS+ volume header, B-tree, and catalog structures |
| [Implementation Notes](docs/IMPLEMENTATION.md) | Tricky parts: Unicode, extent overflow, node parsing |

## Example Output

Via `dpp-tool hfs` (which uses the hfsplus library internally):

```
$ dpp-tool hfs ls Kernel_Debug_Kit.dmg /

  Kind          Size  Name
  --------------------------------------------------------
  dir              -  .HFS+ Private Directory Data\r
  dir              -  .Trashes
  dir              -  Library
  dir              -  System
  dir              -  usr
              12288  .DS_Store

  1 file(s), 5 directory(ies)
```

```
$ dpp-tool hfs info Kernel_Debug_Kit.dmg

  HFS+ Volume: Kernel_Debug_Kit.dmg
  ════════════════════════════════════════════════════════════

  Volume Header
  ────────────────────────────────────────────────────────────
  Signature                HFSX (case-sensitive)
  Version                  5
  Block size               4096 bytes
  Total blocks             260,608
  Free blocks              6
  Files                    3,847
  Folders                  612
```

## Alternatives

| Crate | HFS+ | HFSX | B-tree | Extents | Streaming | Generic R | Platform |
|-------|:----:|:----:|:------:|:-------:|:---------:|:---------:|----------|
| **hfsplus** | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | All |
| [hfsplus-rs](https://github.com/penguin359/hfsplus-rs) | ✓ | ❌ | ✓ | ❌ | ❌ | ❌ | All |
| [hfs-rs](https://sr.ht/~az1/hfs-rs/) | ❌ | ❌ | partial | ❌ | ❌ | ❌ | Unix |
| [hfsfuse](https://github.com/0x09/hfsfuse) | ✓ | ✓ | ✓ | ✓ | ✓ | N/A | Unix (C) |

**Choose hfsplus if you need:**
- Pure Rust with no FFI or system dependencies
- HFSX (case-sensitive) volume support
- Extent overflow file handling for large/fragmented files
- Generic `Read+Seek` interface (works with files, memory, network streams)
- Integration with the `dpp` pipeline for DMG → HFS+ workflows

**Choose hfsfuse if you need:**
- FUSE mounting (kernel-level filesystem access)
- Hard link support

## License

MIT
