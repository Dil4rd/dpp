<div align="center">

# dpp

**Cross-platform Apple DMG extraction pipeline in pure Rust.**

Open macOS `.dmg` disk images on any OS — no macOS required. Navigate the full stack from DMG container down to individual files:

```
DMG (UDIF) → HFS+ or APFS filesystem → PKG installer (XAR) → Payload (PBZX, gzip or bare CPIO) → files
```

<img src="demo/demo.gif" alt="dpp-tool demo" width="800">

</div>

## Features

- **Full pipeline** — single API call goes from `.dmg` file to extracted files
- **Cross-platform** — works on Linux, macOS, and Windows
- **All Apple compression formats** — LZFSE, LZVN, LZBITMAP, XZ, Zlib, Bzip2, ADC (`UDCO`, read-only)
- **Transparent compression** — `decmpfs` files on HFS+ and APFS read as their contents, not as nothing
- **Bounded memory** — the default temp-file mode keeps the partition on disk and peaked at 57–89 MB RSS on the images measured (0.7–0.8 GB with `--in-memory`); header-only commands stay near 5 MB. See [Memory and Time](#memory-and-time)
- **Sealed APFS** — macOS System volumes and cryptexes are read and verified against their seal (`--no-verify-seal` to skip); the `apfs` crate lists and opens every volume in a container
- **Pure Rust** — zero `unsafe` in filesystem crates, minimal dependencies
- **Modular** — use the full pipeline or individual crates standalone
- **Parallel decompression** — multi-threaded PBZX and UDIF extraction (enabled by default in `dpp-tool`)

## Quick Start

### CLI Tool

```bash
cargo install dpp-tool
```

```bash
# Overview of everything inside a DMG
dpp-tool info Kernel_Debug_Kit.dmg

# Auto-detect filesystem and browse (works with HFS+ and APFS)
dpp-tool fs tree Kernel_Debug_Kit.dmg /
dpp-tool fs ls Kernel_Debug_Kit.dmg /Library/Developer

# Use in-memory mode for faster extraction on small DMGs
dpp-tool --in-memory fs info small.dmg

# Browse the HFS+ filesystem directly
dpp-tool hfs tree Kernel_Debug_Kit.dmg /

# Find all .kext bundles
dpp-tool fs find Kernel_Debug_Kit.dmg -name "*.kext" -type d

# Inspect a PKG installer inside the DMG
dpp-tool pkg ls Kernel_Debug_Kit.dmg /KernelDebugKit.pkg

# List files inside a PKG payload
dpp-tool payload ls Kernel_Debug_Kit.dmg /KernelDebugKit.pkg com.apple.pkg.KDK /

# Extract a file to stdout
dpp-tool payload cat Kernel_Debug_Kit.dmg /KernelDebugKit.pkg com.apple.pkg.KDK /usr/bin/some_tool > tool

# Extract files to a local directory (base path is stripped from output)
dpp-tool fs extract Kernel_Debug_Kit.dmg /System/Library/Extensions -o ./extensions
dpp-tool payload extract Kernel_Debug_Kit.dmg /KernelDebugKit.pkg com.apple.pkg.KDK ./usr/bin -o ./out
```

### Python

```bash
pip install dpp-py
```

```python
import dpp

with dpp.open("installer.dmg") as dmg:
    with dmg.filesystem() as fs:
        for entry in fs.list_directory("/"):
            print(entry.name, entry.kind, entry.size)
        data = fs.read_file("/some/file.txt")
```

See [`dpp-python/`](dpp-python/) for full Python API documentation.

### Rust Library

Add to `Cargo.toml`:

```toml
[dependencies]
dpp = "0.11"
```

For faster PBZX payload extraction with multi-threaded decompression:

```toml
[dependencies]
dpp = { version = "0.11", features = ["parallel"] }
```

Open a DMG and list the root directory (auto-detects HFS+ or APFS):

```rust
let mut pipeline = dpp::DmgPipeline::open("image.dmg")?;
let mut fs = pipeline.open_filesystem()?;

for entry in fs.list_directory("/")? {
    println!("{}", entry.name_str()?);
}
```

Use in-memory mode for faster extraction on small DMGs:

```rust
use dpp::{DmgPipeline, ExtractMode};
let mut pipeline = DmgPipeline::open("small.dmg")?;
let mut fs = pipeline.open_filesystem_with_mode(ExtractMode::InMemory)?;
```

Find and extract packages:

```rust
// Walk the filesystem and find all .pkg files
let packages = dpp::find_packages("image.dmg")?;

// Extract a payload in one call
let archive = dpp::extract_pkg_payload("image.dmg", "/Some.pkg", "com.example.pkg")?;
for entry in archive.list()? {
    println!("{} ({} bytes)", entry.path(), entry.size());
}
```

Stream a file out without holding it in memory:

```rust
let mut pipeline = dpp::DmgPipeline::open("image.dmg")?;
let mut hfs = pipeline.open_hfs()?;

let mut out = std::fs::File::create("kernel")?;
hfs.read_file_to("/System/Library/Kernels/kernel", &mut out)?;
```

### Size Limits

Every size in an image is declared by the image itself, so **reads are
bounded by default** and a crafted image cannot exhaust memory or fill the
disk:

| Limit | Default |
|-------|---------|
| Partition held in memory (`--in-memory`, `ExtractMode::InMemory`) | 4 GiB |
| File, extended attribute or package entry read into memory | 4 GiB |
| Payload decompressed into memory | 2 GiB |
| Partition or payload written to disk by a streaming read | 64 GiB |

A read over a limit fails with an error naming the size and the limit, before
allocating. The format crates (`udif`, `hfsplus`, `apfs`, `xara`) apply the
same 4 GiB in-memory default on their own. Raise or remove the limits for
trusted input:

```rust
let limits = dpp::Limits::default().with_payload(Some(6 << 30));
let mut pipeline = dpp::DmgPipeline::open_with_limits("kdk.dmg", limits)?;

// No limits at all, for trusted input only
let mut pipeline = dpp::DmgPipeline::open_with_limits("trusted.dmg", dpp::Limits::none())?;
```

Extraction never overwrites: an existing file or directory at the destination, or
two entries that map to one host name, fail. `dpp-tool fs extract --force` (also `hfs`, `apfs`)
(Python `overwrite=True`, Rust `ExtractOptions::overwrite`) replaces files already
in the destination; colliding entries still fail. HFS+ names containing `/` are
written with `:`, as macOS does. On Windows, characters NTFS forbids map to the Services for Macintosh code points; device names fail.

The CLI takes `--max-in-memory <SIZE|none>` and `--max-payload <SIZE|none>`,
and Python takes `max_in_memory=` and `max_payload=` (`None` for no limit).

## Memory and Time

Measured 2026-12-18 with a release `dpp-tool` built with `parallel`, as shipped:

| Command | Mode | Time | Peak RSS |
|---------|------|-----:|---------:|
| `dmg info` / `dmg ls`, 385 MB APFS DMG | header only | 0.06 s | ~5 MB |
| `fs tree`, 243 MB HFS+ DMG | temp-file (default) | 6.3 s | 80 MB |
| `fs tree`, same 385 MB APFS DMG | temp-file (default) | 2.2 s | 57 MB |
| `fs extract`, same APFS DMG (763 MB written) | temp-file (default) | 3.4 s | 57 MB |
| `pkg ls`, KDK pkg in a 1 GB DMG | temp-file (default) | 4.0 s | 85 MB |
| `fs tree`, HFS+ / APFS DMGs above | `--in-memory` | 6.1 s / 1.7 s | 743 MB / 836 MB |

Temp-file mode is not constant-memory: it peaked at 57–89 MB here, against
0.7–0.8 GB in memory. Every in-memory read is bounded by the limits above.
APFS read speed is in [`apfs/`](apfs/#performance).

## CLI Commands

Global options: `--temp-file` (default, partition kept on disk), `--in-memory` (faster for small DMGs), `--max-in-memory <SIZE|none>` (default 4GiB), `--max-payload <SIZE|none>` (default 2GiB), `--no-verify-seal` (read sealed APFS volumes unverified), `--no-color` (disable ANSI; auto-detected when piped).

| Command | Description |
|---------|-------------|
| `dpp-tool info <dmg>` | Full pipeline overview |
| `dpp-tool bench <dmg>` | Benchmark each pipeline stage |
| `dpp-tool completions <shell>` | Generate a shell completion script |
| **dmg** | |
| `dpp-tool dmg info <dmg>` | DMG format and compression stats |
| `dpp-tool dmg ls <dmg>` | List partitions |
| `dpp-tool dmg cat <dmg> [id]` | Extract raw partition data |
| **fs** (auto-detect) | |
| `dpp-tool fs info <dmg>` | Volume info (auto-detect HFS+/APFS) |
| `dpp-tool fs ls <dmg> <path>` | List directory |
| `dpp-tool fs tree <dmg> [path]` | Browse filesystem tree |
| `dpp-tool fs cat <dmg> <path>` | Extract file to stdout |
| `dpp-tool fs stat <dmg> <path>` | File metadata |
| `dpp-tool fs xattr <dmg> <path> [name]` | List extended attributes (marking compression machinery), or dump one |
| `dpp-tool fs find <dmg> [opts]` | Find files by name/type |
| `dpp-tool fs extract <dmg> [path] -o <dir>` | Extract files to directory |
| **hfs** | |
| `dpp-tool hfs info <dmg>` | HFS+ volume header |
| `dpp-tool hfs ls <dmg> <path>` | List directory |
| `dpp-tool hfs tree <dmg> [path]` | Browse filesystem tree |
| `dpp-tool hfs cat <dmg> <path>` | Extract file to stdout |
| `dpp-tool hfs stat <dmg> <path>` | File metadata |
| `dpp-tool hfs find <dmg> [opts]` | Find files by name/type |
| `dpp-tool hfs extract <dmg> [path] -o <dir>` | Extract files to directory |
| **apfs** | |
| `dpp-tool apfs info <dmg>` | APFS volume info |
| `dpp-tool apfs ls <dmg> <path>` | List directory |
| `dpp-tool apfs tree <dmg> [path]` | Browse filesystem tree |
| `dpp-tool apfs cat <dmg> <path>` | Extract file to stdout |
| `dpp-tool apfs stat <dmg> <path>` | File metadata |
| `dpp-tool apfs find <dmg> [opts]` | Find files by name/type |
| `dpp-tool apfs extract <dmg> [path] -o <dir>` | Extract files to directory |
| **pkg** | |
| `dpp-tool pkg info <dmg> <pkg>` | Package statistics |
| `dpp-tool pkg ls <dmg> <pkg>` | List XAR contents |
| `dpp-tool pkg find <dmg> <pkg> [opts]` | Find XAR entries |
| `dpp-tool pkg cat <dmg> <pkg> <file>` | Extract XAR entry |
| `dpp-tool pkg extract <dmg> <pkg> [path] -o <dir>` | Extract XAR contents to directory |
| **payload** | |
| `dpp-tool payload info <dmg> <pkg> <comp>` | Payload stats |
| `dpp-tool payload ls <dmg> <pkg> <comp> [path]` | List payload files |
| `dpp-tool payload tree <dmg> <pkg> <comp>` | Browse payload tree |
| `dpp-tool payload find <dmg> <pkg> <comp> [opts]` | Find payload files |
| `dpp-tool payload cat <dmg> <pkg> <comp> <file>` | Extract payload file |
| `dpp-tool payload extract <dmg> <pkg> <comp> [path] -o <dir>` | Extract payload to directory |

## Architecture

```
dpp-tool  (CLI binary)          dpp-python  (Python bindings)
    │                               │
   dpp  (pipeline library — orchestrates all crates below)
    │
    ├── udif      DMG / UDIF disk image reader & writer
    ├── hfsplus   HFS+ / HFSX filesystem parser
    ├── apfs      APFS filesystem parser
    ├── cmpfs     decmpfs transparent compression decoder
    ├── apple-lzbitmap  LZBITMAP decoder (used by cmpfs)
    ├── xara      XAR archive & macOS PKG parser
    └── pbzx      PBZX streaming archive & CPIO parser
```

Each crate is published independently and can be used on its own:

| Crate | Description |
|-------|-------------|
| [`udif`](udif/) | Apple DMG (UDIF) disk images — read & write with LZFSE/XZ/Zlib/Bzip2, plus read-only ADC (`UDCO`) |
| [`hfsplus`](hfsplus/) | HFS+ and HFSX filesystem — B-tree traversal, extent overflow, Unicode, xattrs |
| [`xara`](xara/) | XAR archives and macOS PKG installers — TOC parsing, payload extraction |
| [`pbzx`](pbzx/) | PBZX streaming archives — every `pbz?` codec (LZMA, LZFSE, LZBITMAP, zlib, LZ4), CPIO read/write |
| [`apple-aar`](apple-aar/) | Apple Archive (`.aar`, `AA01`/`YAA1`) streaming entry reader, on `pbzx` (wired into `dpp` and `dpp-tool payload`) |
| [`apfs`](apfs/) | APFS containers and volumes — checksums, object maps, catalog B-trees, xattrs |
| [`cmpfs`](cmpfs/) | decmpfs transparent compression — zlib, LZVN, LZFSE, stored blocks |
| [`apple-lzbitmap`](apple-lzbitmap/) | Apple LZBITMAP decoder — strict, `no_std`, zero dependencies |
| [`dpp`](dpp/) | Pipeline library chaining all of the above |
| [`dpp-python`](dpp-python/) | Python bindings via PyO3 + maturin |

## Building

```bash
cargo build --release    # parallel decompression enabled by default for dpp-tool
```

To build without parallel decompression:

```bash
cargo build --release --no-default-features
```

Run tests (some tests require fixture files and skip gracefully if missing):

```bash
cargo test
```

## License

MIT
