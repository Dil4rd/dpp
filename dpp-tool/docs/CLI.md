# CLI Tool

The `dpp-tool` crate provides a fancy command-line interface for exploring the full Apple DMG pipeline.

## Building

```bash
cargo build -p dpp-tool --release    # parallel decompression enabled by default
```

## Command Structure

Commands are organized by pipeline layer with consistent verbs across layers:

| Verb | Meaning |
|------|---------|
| `ls` | List contents |
| `info` | Show metadata |
| `cat` | Output/extract content |
| `find` | Search for entries |
| `tree` | Browse tree structure |
| `stat` | Show file metadata |

### Global Options and Size Limits

| Option | Meaning |
|--------|---------|
| `--temp-file` | Stream partitions, packages and payloads through temp files (default) |
| `--in-memory` | Hold partitions, packages and payloads in memory |
| `--max-in-memory <SIZE>` | Largest partition or file held in memory (default `4GiB`) |
| `--max-payload <SIZE>` | Largest payload decompressed in memory with `--in-memory` (default `2GiB`) |
| `--no-verify-seal` | Read sealed APFS volumes without verifying the seal; output is **unverified** |
| `--no-color` | Disable colored output |

Every size in an image is declared by the image itself, so reads are bounded
by default and a crafted image cannot exhaust memory. `SIZE` is bytes or a
number with `KiB`, `MiB`, `GiB` or `TiB` (`K`, `M`, `G`, `T` also work), or
`none` to remove the limit for trusted input; `0` is rejected. A refused read
prints a hint naming the flag to raise:

```
error: payload is 4273274922 bytes, over the 2147483648-byte limit
hint: drop --in-memory to stream the payload, or pass --max-payload 4GiB (or --max-payload none for trusted input)
```

Without `--in-memory`, a Kernel Debug Kit's 4 GiB payload streams through a
temp file in under 100 MB of memory (`pkg ls` on a 1 GB KDK DMG peaked at
85 MB RSS, measured 2026-12-18). Streaming output is bounded at 64 GiB.

### Overview Commands

```bash
dpp-tool info <dmg>              # Full pipeline overview (DMG + HFS+/APFS + PKGs)
dpp-tool bench <dmg>             # Benchmark each pipeline stage
dpp-tool completions <shell>     # Write a completion script to stdout
```

### dmg — DMG/UDIF Container

```bash
dpp-tool dmg info <dmg>              # Format version, compression stats, block types
dpp-tool dmg ls <dmg>                # List partitions
dpp-tool dmg cat <dmg> [partition-id] # Raw partition data to stdout (default: main)
```

### fs — Filesystem (auto-detect HFS+ / APFS)

```bash
dpp-tool fs info <dmg>               # Volume info (auto-detects filesystem type)
dpp-tool fs ls <dmg> <path>          # List directory contents
dpp-tool fs tree <dmg> [path]        # Browse filesystem tree
dpp-tool fs cat <dmg> <path>         # File to stdout
dpp-tool fs stat <dmg> <path>        # File metadata (adapts labels to detected FS)
dpp-tool fs find <dmg> [opts]        # Find files by name/type
dpp-tool fs xattr <dmg> <path> [name] # List extended attributes, or dump one
dpp-tool fs extract <dmg> [path] -o <dir> [--force]  # Extract to a directory
```

`fs`, `hfs` and `apfs` `extract` never overwrite: a
file already at the destination, or two entries that map to one host name, fail.
`--force` replaces files already in the destination; colliding entries still
fail.

### hfs — HFS+ Filesystem

```bash
dpp-tool hfs info <dmg>              # Volume header (signature, blocks, counts)
dpp-tool hfs ls <dmg> <path>         # List directory contents
dpp-tool hfs tree <dmg> [path]       # Browse filesystem tree
dpp-tool hfs cat <dmg> <path>        # File to stdout
dpp-tool hfs stat <dmg> <path>       # File metadata (CNID, perms, dates, forks)
dpp-tool hfs find <dmg> [opts]       # Find files by name/type
```

### apfs — APFS Filesystem

```bash
dpp-tool apfs info <dmg>             # Volume info (name, block size, counts)
dpp-tool apfs ls <dmg> <path>        # List directory contents
dpp-tool apfs tree <dmg> [path]      # Browse filesystem tree
dpp-tool apfs cat <dmg> <path>       # File to stdout
dpp-tool apfs stat <dmg> <path>      # File metadata (OID, perms, dates, links)
dpp-tool apfs find <dmg> [opts]      # Find files by name/type
```

### pkg — PKG/XAR Archive

```bash
dpp-tool pkg info <dmg> <pkg-path>   # Package type, XAR contents listing
dpp-tool pkg ls <dmg> <pkg>          # List XAR contents
dpp-tool pkg find <dmg>              # Find all .pkg files on volume
dpp-tool pkg cat <dmg> <pkg> <file>  # XAR entry to stdout (Distribution, etc.)
```

### payload — PKG Component Payloads and Standalone Archives

Payloads can be PBZX, gzip-compressed CPIO or bare CPIO. The format is detected from the first bytes.

```bash
dpp-tool payload info <dmg> <pkg> <comp>          # Payload stats
dpp-tool payload ls <dmg> <pkg> <comp> [path]     # List payload files
dpp-tool payload tree <dmg> <pkg> <comp>          # Browse payload tree
dpp-tool payload find <dmg> <pkg> <comp> [opts]   # Find files in payload
dpp-tool payload cat <dmg> <pkg> <comp> <file>    # Extract payload file
dpp-tool payload extract <dmg> <pkg> <comp> [path] -o <dir>
```

The same commands take a standalone payload file in place of
`<dmg> <pkg> <comp>`: an Apple Archive (`.aar`, `AA01`), an OTA `payloadv2`
chunk (`YAA1`), or a `pbz?` file around either or around cpio. It is
recognised by its magic, so there is no flag. An encrypted archive (`AEA1`) is
refused.

```bash
dpp-tool payload info archive.aar                  # Codec, magic, entry count
dpp-tool payload ls archive.aar [path]             # Directory listing
dpp-tool payload ls -v archive.aar [path]          # Exactly `aa list -v`
dpp-tool payload cat archive.aar dir/hello.txt     # Verified file to stdout
dpp-tool payload extract archive.aar [path] -o out [--force]
```

Apple Archive files are checked against their `CKS`/`SH1`/`SH2` digests on
`cat` and `extract`, not on `ls`. A mismatch, or data that ends early, removes
the file and fails naming the entry. Nothing is overwritten without `--force`.
Symlinks are counted, not created; hard links come out as copies.

## Examples

### Auto-detect filesystem

```
$ cargo run -p dpp-tool -- fs info app.dmg

  > Opening app.dmg... done (12.3ms)
  > Detecting and extracting filesystem... done (APFS, 1.2s)

  APFS Volume: app.dmg
  ════════════════════════════════════════════════════════════

  Volume Info
  ────────────────────────────────────────────────────────────
  Name                     MyApp
  Block size               4096 bytes
  Files                    234
  Directories              41
  Symlinks                 12
```

```
$ cargo run -p dpp-tool -- fs ls app.dmg /

  > Opening app.dmg... done (12.3ms)
  > Detecting and extracting filesystem... done (APFS, 1.2s)

  app.dmg:/
  ════════════════════════════════════════════════════════════

  Kind          Size  Name
  --------------------------------------------------------
  dir              -  Applications
  dir              -  Library
             1.22 KB  readme.txt

  1 file(s), 2 directory(ies)
```

### Full pipeline overview

```
$ cargo run -p dpp-tool -- info Kernel_Debug_Kit.dmg

  > Opening Kernel_Debug_Kit.dmg... done (234.5ms)

  DMG Pipeline: Kernel_Debug_Kit.dmg
  ════════════════════════════════════════════════════════════

  DMG (UDIF)
  ────────────────────────────────────────────────────────────
  Version                  4
  Partitions               7
  Compressed               975.87 MB
  Uncompressed             1,148.08 MB
  Space savings            15.0%
  Block types              LZFSE: 988

    ID       Sectors          Size    Ratio  Name
    ----------------------------------------------------------
    -1             1         512 B     89.6%  MBR : 0
     2       2089050    1020.04 MB      4.3%  Apple_HFSX : 3

  > Extracting HFS+ partition... done (8.2s)

  HFS+ Volume
  ────────────────────────────────────────────────────────────
  Signature                HFSX (case-sensitive)
  Block size               4096 bytes
  Files                    3,847
  Folders                  612

  > Scanning for .pkg files... done (45.3ms)

  Packages
  ────────────────────────────────────────────────────────────
  └── /Library/Developer/KDKs/KDK_14.2_23C64.pkg  512.3 MB
```

### Browsing the filesystem

Use `fs` for auto-detection, or `hfs`/`apfs` to target a specific filesystem:

```
$ cargo run -p dpp-tool -- hfs tree Kernel_Debug_Kit.dmg /Library

  ├── Developer/
  │   └── KDKs/
  │       ├── KDK_14.2_23C64.pkg          512.3 MB
  │       ├── readme.txt                     1.2 KB
  │       └── LICENSE.txt                    4.8 KB
  └── Receipts/
```

### Inspecting a package

```bash
dpp-tool pkg info Kernel_Debug_Kit.dmg /Library/Developer/KDKs/KDK.pkg
dpp-tool payload ls Kernel_Debug_Kit.dmg /Library/Developer/KDKs/KDK.pkg com.apple.pkg.KDK /
```

### Extracting a payload file

```bash
dpp-tool payload cat Kernel_Debug_Kit.dmg /path.pkg com.apple.pkg.KDK /usr/bin/tool > tool
```

### Extracting raw data

```bash
# Dump main HFS+ partition to a file
dpp-tool dmg cat Kernel_Debug_Kit.dmg > partition.raw

# Extract a specific XAR entry (e.g., Distribution XML)
dpp-tool pkg cat Kernel_Debug_Kit.dmg /path.pkg Distribution
```

### Benchmarking

```
$ cargo run -p dpp-tool --release -- bench Kernel_Debug_Kit.dmg

  Benchmark: Kernel_Debug_Kit.dmg
  ════════════════════════════════════════════════════════════

  Stage 1: DMG Open (UDIF parse)
  ────────────────────────────────────────────────────────────
  Time                     234.5ms
  Partitions found         7

  Stage 2: HFS+ Extraction (decompress + parse)
  ────────────────────────────────────────────────────────────
  Time                     8.23s
  Throughput               124.3 MB/s

  Stage 3: Filesystem Walk (B-tree traversal)
  ────────────────────────────────────────────────────────────
  Time                     45.3ms
  Files                    3,847
  Entries/sec              84,923

  Pipeline Summary

  Stage                         Time           %
  --------------------------------------------------
  DMG open                       234.5ms    0.8%  #
  HFS+ extraction                  8.23s   26.4%  ###########
  Filesystem walk                 45.3ms    0.1%  #
  PKG open                       120.0ms    0.4%  #
  PBZX payload                    22.56s   72.3%  #############################
  --------------------------------------------------
  Total                           31.19s
```
