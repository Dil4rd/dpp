<div align="center">

# dpp

**Python bindings for the Apple DMG extraction pipeline**

[![PyPI](https://img.shields.io/pypi/v/dpp-py.svg)](https://pypi.org/project/dpp-py/)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Python](https://img.shields.io/badge/python-3.10%2B-blue)
![Platform](https://img.shields.io/badge/platform-windows%20%7C%20linux%20%7C%20macos-lightgrey)

Open macOS `.dmg` disk images from Python — browse HFS+/APFS filesystems, extract `.pkg` installers, and unpack payloads.

**Native Rust speed** — powered by PyO3 bindings to the `dpp` Rust pipeline.

</div>

---

## Why dpp?

**dpp is the only Python library that handles the entire Apple package extraction pipeline natively.**

Without dpp, extracting files from a macOS `.dmg` in Python requires shelling out to multiple command-line tools — most of which only work on macOS.

| Feature | **dpp** | hdiutil + shell | dmglib (Python) |
|---------|:-------:|:---------------:|:---------------:|
| Single API | ✓ | ❌ (4+ tools) | partial |
| DMG read/write | ✓ | ✓ | read only |
| HFS+ support | ✓ | ✓ | ❌ |
| APFS support | ✓ | ✓ | ❌ |
| PKG extraction | ✓ | ✓ (xar) | ❌ |
| PBZX/CPIO | ✓ | ✓ (cpio) | ❌ |
| Cross-platform | ✓ | macOS only | partial |
| Native speed | ✓ | ✓ | ❌ |

## Features

| | |
|---|---|
| **Open DMG** | Parse UDIF disk images with LZFSE/XZ/Zlib/Bzip2 compression |
| **Browse HFS+/APFS** | Auto-detect and navigate filesystems inside the DMG |
| **Extract PKG** | Open `.pkg` installers found on the volume |
| **Unpack payloads** | Decompress PBZX (XZ) and gzip payloads, read bare CPIO, and parse CPIO archives |
| **Create DMG** | Build DMG files with selectable compression |
| **Create CPIO/PBZX** | Build CPIO archives and PBZX payloads |
| **Context managers** | All reader/writer classes support `with` statements |
| **Exception hierarchy** | Structured errors that map to specific failure modes |

### Pipeline

```
                 ┌─────────┐
             ┌──▶│  HFS+   │──┐
┌─────────┐  │   │ (volume)│  │   ┌─────────┐    ┌─────────┐
│  UDIF   │──┤   └─────────┘  ├──▶│   XAR   │───▶│  PBZX   │
│  (DMG)  │  │   ┌─────────┐  │   │  (PKG)  │    │ (files) │
└─────────┘  └──▶│  APFS   │──┘   └─────────┘    └─────────┘
                 │ (volume)│
                 └─────────┘
```

## Installation

```bash
pip install dpp-py
```

### From source (development)

```bash
cd dpp-python
pip install maturin
maturin develop
```

## Quick Start

### Browse a DMG (auto-detect filesystem)

```python
import dpp

with dpp.open("installer.dmg") as dmg:
    # List partitions
    for p in dmg.partitions:
        print(p.name, p.partition_type, p.size)

    # Open filesystem (auto-detects HFS+/APFS)
    with dmg.filesystem() as fs:
        print(fs.fs_type)       # "hfsplus" or "apfs"

        # Directory listing
        for entry in fs.list_directory("/"):
            print(entry.name, entry.kind, entry.size)

        # Read file contents
        data = fs.read_file("/some/file.txt")

        # File metadata
        stat = fs.stat("/some/file.txt")
        print(stat.size, stat.mode, stat.uid)

        # Walk entire filesystem
        for entry in fs.walk():
            print(entry.path, entry.kind)
```

### Choose Extraction Mode

```python
# In-memory mode: faster for small DMGs
with dpp.open("small.dmg") as dmg:
    fs = dmg.filesystem(mode="in_memory")

# Temp-file mode (default): the partition stays on disk, for large DMGs
with dpp.open("large.dmg") as dmg:
    fs = dmg.filesystem(mode="temp_file")
```

### Size Limits

Every size in an image is declared by the image itself, so reads are
**bounded by default** and a crafted image cannot exhaust memory:

| Limit | Default | Keyword |
|-------|---------|---------|
| Partition, file, extended attribute or package entry held in memory | 4 GiB (`dpp.DEFAULT_MAX_IN_MEMORY`) | `max_in_memory` |
| Payload decompressed in memory | 2 GiB (`dpp.DEFAULT_MAX_PAYLOAD`) | `max_payload` |

A read over a limit raises `dpp.LimitExceededError` (a `DppError`) before
allocating. Raise the limit, or pass `None` for trusted input:

```python
# A Kernel Debug Kit's payload decompresses to 4 GiB
with dpp.open("kdk.dmg", max_payload=6 << 30) as dmg:
    ...

# No limits at all, for trusted input only
with dpp.open("trusted.dmg", max_in_memory=None, max_payload=None) as dmg:
    ...
```

The standalone readers take the same kind of keyword: `DmgArchive.open`,
`HfsVolume.open` and `ApfsVolume.open` take `max_in_memory`,
`XarArchive.open` takes `max_file_size`, and `Archive.open` takes `max_size`.

Sealed APFS volumes (the macOS System volume, cryptexes) are verified
against their seal. `dpp.open`, `DmgPipeline` and `ApfsVolume.open` take
`verify_seal=False` to read damaged or tampered images, or raw resource forks;
data read that way is **unverified**.

### Extract a PKG Payload

```python
with dpp.open("installer.dmg") as dmg:
    with dmg.filesystem() as fs:
        with fs.open_pkg("/path/to/package.pkg") as pkg:
            print(pkg.components)

            with pkg.payload("com.example.pkg") as payload:
                for f in payload.list():
                    print(f.path, f.size)
                data = payload.extract_file("./usr/bin/tool")

                # Extract all files to disk
                stats = payload.extract_all("/tmp/out")
                print(f"{stats.files} files, {stats.bytes} bytes")

                # Extract only files under a path (prefix is stripped)
                stats = payload.extract_path("./usr/bin", "/tmp/bins")
```

### Extract to Disk

```python
with dpp.open("installer.dmg") as dmg:
    # Extract entire filesystem
    with dmg.filesystem() as fs:
        stats = fs.extract_all("/tmp/volume")

        # Extract a subtree (prefix stripped from output)
        stats = fs.extract_path("/System/Library/Extensions", "/tmp/kexts")
        print(f"{stats.files} files, {stats.dirs} dirs")
```

Extraction never overwrites: a file already at the destination, or two entries
that map to one host name, raise an error. `overwrite=True` on
`FilesystemHandle.extract_all` and `extract_path` replaces files already in the
destination; entries that collide with each other still fail.

### One-Call Extraction

```python
# Find all .pkg files in a DMG
packages = dpp.find_packages("image.dmg")

# Extract a specific component payload in one call. It is held in memory,
# so a payload over 2 GiB needs a higher max_payload.
archive = dpp.extract_pkg_payload(
    "image.dmg",
    "/path/to/installer.pkg",
    "com.apple.pkg.KDK",
    max_payload=6 << 30,
)
for entry in archive.list():
    print(entry.path, entry.size)
```

### Create DMG Files

```python
builder = dpp.DmgBuilder()
builder.compression = "zlib"     # "raw", "zlib", "bzip2", "lzfse"
builder.compression_level = 6
builder.add_partition("disk image", partition_data)
builder.build("output.dmg")
```

### Create CPIO/PBZX Archives

```python
# Build CPIO content
cpio = dpp.CpioBuilder()
cpio.add_directory("./usr/bin", mode=0o755)
cpio.add_file("./usr/bin/hello", b"#!/bin/sh\necho hello\n", mode=0o755)
cpio.add_symlink("./usr/bin/hi", "./usr/bin/hello")
cpio_data = cpio.finish()

# Write PBZX archive
writer = dpp.PbzxWriter("output.pbzx", compression_level=6)
writer.write_cpio(cpio_data)
writer.finish()
```

### Low-Level DMG Access

```python
with dpp.DmgArchive.open("file.dmg") as archive:
    print(archive.stats)
    print(archive.compression_info)
    data = archive.extract_partition(0)
    archive.extract_partition_to(0, "/tmp/output.bin")
```

### Standalone Filesystem Access

```python
# Read raw partition images directly (no DMG wrapper)
with dpp.HfsVolume.open("partition.img") as vol:
    entries = vol.list_directory("/")
    data = vol.read_file("/some/file")

with dpp.ApfsVolume.open("apfs_partition.img") as vol:
    entries = vol.list_directory("/")
```

## Documentation

| | |
|---|---|
| [API Reference](#api-reference) | Full class and method documentation |
| [Rust Library](../dpp/) | Underlying Rust pipeline API |
| [CLI Tool](../dpp-tool/) | `dpp-tool` for interactive DMG exploration |

## API Reference

### Top-level Functions

| Function | Description |
|----------|-------------|
| `dpp.open(path)` | Open a DMG file, returns `DmgPipeline` |
| `dpp.find_packages(path)` | Find all .pkg files inside a DMG |
| `dpp.extract_pkg_payload(dmg, pkg, component)` | Extract a PKG payload in one call |

### Pipeline Classes

**`DmgPipeline`** — High-level entry point. Context manager.

| Property/Method | Description |
|----------------|-------------|
| `partitions` | List of `PartitionInfo` |
| `filesystem(mode=None)` | Open filesystem, returns `FilesystemHandle`. Mode: `"temp_file"` (default) or `"in_memory"` |

**`FilesystemHandle`** — Unified HFS+/APFS volume. Context manager.

| Property/Method | Description |
|----------------|-------------|
| `fs_type` | `"hfsplus"` or `"apfs"` |
| `volume_info` | `VolumeInfo` metadata |
| `list_directory(path)` | List entries, returns `list[DirEntry]` |
| `list_directory_by_id(id)` | List entries in directory with CNID/OID `id`, returns `list[DirEntry]` |
| `read_file(path)` | Read file contents, returns `bytes` |
| `read_file_by_id(id)` | Read file with CNID/OID `id`, returns `bytes` |
| `stat(path)` | File metadata, returns `FileStat` |
| `stat_by_id(id)` | Metadata for entry with CNID/OID `id`, returns `FileStat` |
| `walk()` | Walk all entries, returns `list[WalkEntry]` |
| `exists(path)` | Check if path exists |
| `extract_all(dest, *, overwrite=False)` | Extract all files to directory, returns `ExtractStats` |
| `extract_path(base_path, dest, *, overwrite=False)` | Extract files under base path (prefix stripped), returns `ExtractStats` |
| `open_pkg(path, streaming=False)` | Open a .pkg file, returns `PkgReader` |

### DMG Classes

**`DmgArchive`** — Lower-level DMG access. Context manager.

| Property/Method | Description |
|----------------|-------------|
| `stats` | `DmgStats` |
| `compression_info` | `CompressionInfo` |
| `partitions` | List of `PartitionInfo` |
| `extract_partition(id)` | Extract by ID, returns `bytes` |
| `extract_partition_by_name(name)` | Extract by name, returns `bytes` |
| `extract_partition_to(id, path)` | Extract to file |
| `extract_main_partition()` | Extract main partition, returns `bytes` |

**`DmgBuilder`** — Create DMG files.

| Property/Method | Description |
|----------------|-------------|
| `compression` | `"raw"`, `"zlib"`, `"bzip2"`, or `"lzfse"` |
| `compression_level` | 0–9 |
| `add_partition(name, data)` | Add partition data |
| `build(path)` | Write DMG to disk |

### PKG/XAR Classes

**`PkgReader`** — macOS package reader. Context manager.

| Property/Method | Description |
|----------------|-------------|
| `is_product_package` | Whether this is a distribution package |
| `components` | List of component names |
| `distribution()` | Distribution XML (if product package) |
| `package_info(component)` | PackageInfo XML |
| `payload(component)` | Extract payload, returns `Archive` |
| `payload_bytes(component)` | Raw payload bytes |
| `list_files()` | List all XAR file paths |

**`XarArchive`** — XAR archive reader. Context manager.

| Property/Method | Description |
|----------------|-------------|
| `files` | List of `XarFile` |
| `find(path)` | Find file by path |
| `read_file(index)` | Read file by index, returns `bytes` |
| `extract_all(dest)` | Extract all files to directory, returns `ExtractStats` |
| `extract_path(base_path, dest)` | Extract files under base path (prefix stripped), returns `ExtractStats` |

### Payload Classes

**`Archive`** — payload reader. Context manager. `Pkg.payload()` opens PBZX, gzip and bare CPIO payloads; `Archive.open()` reads a PBZX file.

| Property/Method | Description |
|----------------|-------------|
| `list()` | List entries, returns `list[FileEntry]` |
| `extract_file(path)` | Extract file, returns `bytes` |
| `extract_all(dest)` | Extract all to directory, returns `ExtractStats` |
| `extract_path(base_path, dest)` | Extract files under base path (prefix stripped), returns `ExtractStats` |
| `decompressed_size` | Size of decompressed CPIO data |
| `cpio_data()` | Raw CPIO bytes |

**`AppleArchive`** — Apple Archive (`.aar`, OTA payload chunks) reader. Context manager. Streams: each call rereads the file. `AppleArchive.open(path, max_size=DEFAULT_MAX_IN_MEMORY, max_output=DEFAULT_MAX_OUTPUT)`; an encrypted `AEA1` archive raises `UnsupportedError`.

| Property/Method | Description |
|----------------|-------------|
| `codec` / `magic` | Container codec (`"lzma"`, ..., or `None`) and entry magic (`"AA01"`/`"YAA1"`) |
| `list()` | List entries, returns `list[FileEntry]` |
| `list_lines()` | Entries exactly as `aa list -v` prints them |
| `extract_file(path)` | One file as `bytes`, digest-verified |
| `extract_all(dest, overwrite=False)` | Extract all, digest-verified, returns `ExtractStats`. Symlinks counted, not created |

**`CpioBuilder`** — Create CPIO archives.

| Method | Description |
|--------|-------------|
| `add_file(path, content, mode=0o644)` | Add a file |
| `add_directory(path, mode=0o755)` | Add a directory |
| `add_symlink(path, target, mode=0o777)` | Add a symlink |
| `finish()` | Finalize, returns `bytes` |

**`PbzxWriter`** — Create PBZX archives.

| Method | Description |
|--------|-------------|
| `write_cpio(data)` | Write CPIO data |
| `total_written` | Bytes written so far |
| `finish()` | Finalize archive |

### Filesystem Classes

**`HfsVolume`** / **`ApfsVolume`** — Standalone volume readers for raw partition images. Context managers.

| Method | Description |
|--------|-------------|
| `list_directory(path)` | List entries |
| `list_directory_by_id(id)` | List entries by CNID (HFS+) or OID (APFS) |
| `read_file(path)` | Read file, returns `bytes` |
| `read_file_by_id(id)` | Read file by CNID/OID, returns `bytes` |
| `stat(path)` | File metadata |
| `stat_by_id(id)` | File metadata by CNID/OID, returns `FileStat` |
| `walk()` | Walk all entries |
| `exists(path)` | Check path existence |
| `volume_name()` | Volume name (`HfsVolume` only; `ApfsVolume` has `volume_info`) |

### Data Types

All data types are immutable (frozen) Python objects with `__repr__`.

| Type | Fields |
|------|--------|
| `PartitionInfo` | `name`, `id`, `sectors`, `size`, `compressed_size`, `partition_type` |
| `DirEntry` | `name`, `display_name`, `raw_name`, `id`, `kind`, `size` |
| `FileStat` | `fs_type`, `id`, `kind`, `size`, `uid`, `gid`, `mode`, `create_time`, `modify_time`, `nlink`, `data_fork_extents`, `resource_fork_size` |
| `VolumeInfo` | `fs_type`, `block_size`, `file_count`, `directory_count`, `name`, `symlink_count`, `total_blocks`, `free_blocks`, `version`, `is_hfsx` |
| `WalkEntry` | `path`, `display_path`, `name`, `display_name`, `raw_name`, `id`, `kind`, `size` |
| `FileEntry` | `path`, `size`, `mode`, `mtime`, `uid`, `gid`, `is_dir`, `is_symlink`, `link_target` |
| `CompressionInfo` | `zero_fill_blocks`, `raw_blocks`, `zlib_blocks`, `bzip2_blocks`, `lzfse_blocks`, `xz_blocks`, `adc_blocks` |
| `DmgStats` | `version`, `sector_count`, `partition_count`, `total_uncompressed`, `total_compressed`, `data_fork_length`, `compression_ratio`, `space_savings` |
| `XarFile` | `id`, `name`, `path`, `file_type`, `size`, `compressed_size` |
| `ChunkInfo` | `index`, `offset`, `compressed_size`, `uncompressed_size`, `is_compressed`, `compression_ratio` |
| `ArchiveStats` | `chunk_count`, `compressed_size`, `uncompressed_size`, `file_count`, `directory_count`, `total_file_size`, `compression_ratio`, `space_savings` |
| `ExtractStats` | `files`, `dirs`, `symlinks_skipped`, `bytes` |

`DirEntry.name`, `WalkEntry.name`, and `WalkEntry.path` decode strictly and
raise `InvalidFormatError` on invalid UTF-8 (APFS), unpaired UTF-16 surrogates
(HFS+), or `/` inside an APFS walked component. `list_directory()` and `walk()`
still succeed on malformed images; use `id`, `raw_name` (`bytes`: raw UTF-8
bytes on APFS, big-endian UTF-16 on HFS+), `display_name` / `display_path`
(injectively escaped), and the `*_by_id(id)` methods to inspect and read such
entries without relying on a decoded path.

### Exceptions

```
DppError (base)
├── IoError               # I/O errors
├── InvalidFormatError    # bad magic, corrupt data, invalid headers
├── FileNotFoundError     # file or partition not found
├── DecompressionError    # decompression failures
├── UnsupportedError      # unsupported features/formats
└── LimitExceededError    # a size limit refused the read
```

## Example Output

```python
>>> import dpp
>>> with dpp.open("Kernel_Debug_Kit.dmg") as dmg:
...     for p in dmg.partitions:
...         print(p)
PartitionInfo(name="MBR : 0", id=-1, size=512, type="Other")
PartitionInfo(name="Primary GPT Header : 1", id=0, size=512, type="Other")
PartitionInfo(name="Apple_HFSX : 3", id=2, size=1069593600, type="Hfsx")
```

```python
>>> with dpp.open("Kernel_Debug_Kit.dmg") as dmg:
...     with dmg.filesystem() as fs:
...         print(fs.fs_type)
...         for e in fs.list_directory("/"):
...             print(e)
hfsplus
DirEntry(name="Library", id=16, kind="directory", size=0)
DirEntry(name=".DS_Store", id=17, kind="file", size=6148)
```

```python
>>> builder = dpp.DmgBuilder()
>>> builder.compression = "zlib"
>>> builder.add_partition("test", b"\x00" * 4096)
>>> builder.build("/tmp/test.dmg")
>>> with dpp.DmgArchive.open("/tmp/test.dmg") as a:
...     print(a.stats)
DmgStats(partitions=1, uncompressed=4096, compressed=30, ratio=0.01)
```

## Alternatives

| Approach | DMG | HFS+ | APFS | PKG | PBZX | Cross-platform | Language |
|----------|:---:|:----:|:----:|:---:|:----:|:--------------:|:--------:|
| **dpp** | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | Python (Rust native) |
| `hdiutil` + subprocess | ✓ | ✓ | ✓ | ✓ | ✓ | macOS only | Python + shell |
| dmglib | partial | ❌ | ❌ | ❌ | ❌ | ✓ | Python |
| **dpp** Rust library | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | Rust |

**Choose dpp if you need:**
- End-to-end DMG → files extraction from Python on any platform
- Native speed without subprocess overhead
- Structured API instead of shell pipelines
- Both read and write capabilities

## License

MIT
