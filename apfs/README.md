<div align="center">

# apfs

**Cross-platform Rust library for reading Apple File System (APFS) containers**

[![Crates.io](https://img.shields.io/crates/v/apfs.svg)](https://crates.io/crates/apfs)
[![Documentation](https://docs.rs/apfs/badge.svg)](https://docs.rs/apfs)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-lightgrey)

Parse APFS volumes from raw disk images on any platform — no kernel drivers or FUSE required.

**Pure Rust, zero unsafe** — works everywhere Rust compiles.

</div>

---

## Why apfs?

**apfs is a standalone pure-Rust library for reading APFS filesystems with full B-tree traversal and object map resolution.**

| Feature | **apfs** | fal-backend-apfs | apfs-fuse | libfsapfs |
|---------|:--------:|:----------------:|:---------:|:---------:|
| Pure Rust | ✓ | ✓ | ❌ (C++) | ❌ (C) |
| Standalone | ✓ | ❌ (fal ecosystem) | ❌ (FUSE) | ❌ (system lib) |
| Generic `Read+Seek` | ✓ | ❌ | ❌ | ❌ |
| Streaming reads | ✓ | ❌ | ✓ | ✓ |
| Container parsing | ✓ | ✓ | ✓ | ✓ |
| Object map resolution | ✓ | ✓ | ✓ | ✓ |
| Catalog B-tree | ✓ | ✓ | ✓ | ✓ |
| Checkpoint scanning | ✓ | partial | ✓ | ✓ |
| Fletcher-64 checksums | ✓ | ✓ | ✓ | ✓ |
| Encryption | ❌ | ❌ | ✓ | ✓ |
| Compression (decmpfs) | ✓ | ❌ | ✓ | ✓ |
| Extended attributes | ✓ | ❌ | ✓ | ✓ |
| Permissive license | MIT | MIT | GPL-2.0 | LGPL-3.0 |

\* Only `byteorder`, `thiserror`, `sha2` (sealed-volume hashes) and the workspace's `cmpfs` — no FFI, no system libs.

## Features

| | |
|---|---|
| **List directories** | Browse filesystem tree with names, sizes, timestamps |
| **Read files** | Extract file contents into memory or stream to a writer |
| **Streaming I/O** | `ApfsForkReader` provides `Read+Seek` access without buffering |
| **File metadata** | BSD permissions, creation/modification dates, inode info |
| **Extended attributes** | Read one by name or list them all, embedded or data-stream |
| **decmpfs** | Transparently compressed files read as their contents, not as nothing |
| **Recursive walk** | Walk entire filesystem tree with full paths |
| **Path resolution** | Navigate by Unix-style paths (`/Applications/Upscayl.app/Contents/Info.plist`) |
| **Checksums** | Fletcher-64 verification on all on-disk objects |
| **Checkpoint scanning** | Finds latest valid container superblock |

### Format Support

| Feature | Support | Notes |
|---------|:-------:|-------|
| Read-only volumes | ✓ | Full directory listing, file reading, metadata |
| Multiple volumes | ✓ | `ApfsVolume::volumes` lists them, `open_volume` mounts any one; `open` mounts the first |
| Sealed volumes | ✓ | Catalog and file contents verified against the seal; extents from the fext tree |
| Extended attributes | ✓ | Embedded and data-stream values, including resource forks |
| decmpfs compression | ✓ | Decompressed transparently by `read_file` |
| Encryption | ❌ | Encrypted volumes not supported |
| Snapshots | ❌ | Snapshot browsing not supported |
| Clones | ❌ | Clone resolution not supported |
| Compression | ❌ | Compressed extents not supported |

## Quick Start

### Open and Browse

```rust
use apfs::ApfsVolume;
use std::fs::File;
use std::io::BufReader;

let file = File::open("container.raw")?;
let mut vol = ApfsVolume::open(BufReader::new(file))?;

// Volume info
let info = vol.volume_info();
println!("{}: {} files, {} dirs", info.name, info.num_files, info.num_directories);

// List root directory
for entry in vol.list_directory("/")? {
    println!("{:?} {:>12} {}", entry.kind, entry.size, entry.name_str()?);
}
```

### Every Volume in a Container

`open` mounts the first volume. To reach the others, list them and open one by
its slot index. A volume whose superblock is damaged is listed with its error
instead of failing the listing.

```rust
let mut reader = BufReader::new(File::open("container.raw")?);
for entry in ApfsVolume::volumes(&mut reader)? {
    match &entry.details {
        Ok(d) => println!("#{} {} role={:#x} encrypted={}", entry.index, d.name, d.role, d.encrypted),
        Err(e) => println!("#{} unreadable: {e}", entry.index),
    }
}
let mut vol = ApfsVolume::open_volume(&mut reader, 1)?;
```

### Read a File

```rust
// Read into memory
let data = vol.read_file("/Applications/Upscayl.app/Contents/Info.plist")?;

// Or stream to a writer, without holding the file in memory
let mut out = File::create("Info.plist")?;
vol.read_file_to("/Applications/Upscayl.app/Contents/Info.plist", &mut out)?;
```

`read_file` refuses a file larger than 4 GiB (`DEFAULT_MAX_IN_MEMORY`) with
`ApfsError::OutputTooLarge`, and the same limit bounds any extended attribute a
read loads. Raise it with `vol.set_max_in_memory(Some(bytes))`, remove it with
`vol.set_max_in_memory(None)`, or stream with `read_file_to`.

Verified B-tree nodes are cached, up to 64 MiB per volume
(`DEFAULT_NODE_CACHE_LIMIT`); change it with `vol.set_node_cache_limit(bytes)`,
or pass 0 to turn the cache off.

### Performance

B-tree scans descend to the first matching record, and verified nodes are
cached. Release builds, median of 5 runs on a fresh volume; each cell is
time / B-tree node reads, which does not depend on the machine:

| Image | Workload | Before | After |
|---|---|---|---|
| iOS 16.5 cryptex (sealed) | walk | 738 ms / 42,919 | 7 ms / 94 |
| macOS 14.6 cryptex (sealed) | read every file | 57.9 s / 3,644,193 | 0.2 s / 251 |
| iOS 16.5 root fs, 141k files | list 20 directories | 62.5 s / 7,378,485 | ~12 ms / 336 |

Reproduce with the `apfs/examples/apfs_perf.rs` harness (`golden`, `select`
and `run` commands, usage in its header); build with
`RUSTFLAGS="--cfg apfs_stats"` for node counts. The node cache holds at most 64 MiB per volume;
`APFS_PERF_CACHE=<bytes>` overrides it in the harness.

### Walk Entire Filesystem

```rust
for entry in vol.walk()? {
    if entry.entry.kind == apfs::EntryKind::File {
        println!("{}: {} bytes", entry.path_str()?, entry.entry.size);
    }
}
```

### Streaming File Access

```rust
use std::io::Read;

let mut reader = vol.open_file("/large-file.bin")?;
let mut buf = [0u8; 4096];
let n = reader.read(&mut buf)?;
```

### File Metadata

```rust
let stat = vol.stat("/.DS_Store")?;
println!("Size: {} bytes", stat.size);
println!("Owner: {}:{}", stat.uid, stat.gid);
println!("Mode: 0o{:o}", stat.mode);
```

## Architecture

```
Container (NXSB)
  ├── Checkpoint descriptor area → latest valid superblock
  ├── Container OMAP → resolves volume OIDs to physical blocks
  └── Volume (APSB)
        ├── Volume OMAP → resolves catalog OIDs to physical blocks
        └── Catalog B-tree (virtual, keyed by OID then type)
              ├── Inodes (type 3) — file/directory metadata
              ├── Xattrs (type 4) — extended attributes
              ├── File extents (type 8) — physical data locations
              └── Directory records (type 9) — name → inode mapping
```

### Modules

| Module | Description |
|--------|-------------|
| `fletcher` | Fletcher-64 checksum computation and verification |
| `object` | 32-byte object header parsing, type constants |
| `superblock` | Container (NXSB) and volume (APSB) superblock parsing, checkpoint scanning |
| `omap` | Object Map B-tree lookup — virtual OID to physical block |
| `btree` | Generic APFS B-tree node parsing, search, and range scan |
| `catalog` | Catalog record types: inodes, directory records, file extents, path resolution |
| `extents` | File data reading from physical extents, `ApfsForkReader` |

## Limitations

- **Read-only** — no write support
- **No encryption** — cannot read FileVault or per-file encrypted volumes
- **No snapshots** — snapshot browsing not implemented
- **Sealed volumes are verified, and fail closed** — every catalog node is
  checked against the seal's hashes, and file contents against the per-file
  data hashes before any byte is returned (`read_file`, `read_file_to`, each
  16 KiB chunk of `open_file`; decompressed data of files compressed into a
  resource fork). A mismatch is `CorruptedData`. `get_xattr` of a data-stream
  attribute is `Unsupported`, since the seal has no hashes of its stored bytes.
  A broken seal (`APFS_SEAL_BROKEN`) makes verified reads `Unsupported`.
  `set_verify_seal(false)` turns all of this off for damaged or tampered
  evidence, or raw resource forks: data read that way is **unverified**.
  Fletcher checksums, bounds and limits still apply

## License

MIT
