# Architecture

Rust workspace forming a layered pipeline for cross-platform Apple file format extraction (no macOS required).

## Crate Diagram

```
dpp-tool (CLI binary)         dpp-python (Python bindings, PyO3 + maturin)
    ↓                              ↓
dpp (pipeline library — orchestrates + re-exports all below)
    ↓           ↓           ↓           ↓           ↓
udif (DMG)   hfsplus (HFS+)   apfs (APFS)   xara (XAR/PKG)   pbzx (PBZX/CPIO)
                  ↓            ↓
                   cmpfs (decmpfs)
                        ↓
                   apple-lzbitmap (LZBITMAP codec; no dependencies)

dpp → apple-aar (Apple Archive entries) → pbzx (pbz? containers) → apple-lzbitmap
```

`pbzx` depends on `apple-lzbitmap` for `pbzb` chunks. `dpp` reads standalone
Apple Archives through `apple-aar`; package payloads stay cpio.

## Data Flow

DMG → decompress partition → mount HFS+ or APFS filesystem → find .pkg → parse XAR archive → extract PBZX payload → decompress CPIO → individual files.

## Key Design Patterns

- **Generic I/O:** All filesystem/archive types are generic over `R: Read + Seek` (works with files, memory cursors, network streams). No trait objects — fully monomorphized.
- **Type erasure via macro:** `dpp/src/pipeline.rs` uses a `dispatch!` macro on `HfsHandle` to avoid `dyn` while supporting both `TempFile` and `InMemory` extraction modes.
- **Extraction modes:** `ExtractMode::TempFile` (default, partition kept on disk; 57–89 MB peak RSS measured on 243 MB to 1 GB DMGs) vs `ExtractMode::InMemory` (fast, loads the partition into a `Vec<u8>`; 0.7–0.8 GB on two of them). All `open_*()` methods have `_with_mode()` variants. CLI exposes this via `--temp-file` / `--in-memory` global flags.
- **Error aggregation:** `dpp::DppError` uses `#[from]` to unify the error type of every sub-crate it chains, plus `io::Error`.
- **Zero unsafe code** in hfsplus and apfs crates.

## Crate Responsibilities

- **udif** — UDIF/DMG reader and writer. Parses KOLY headers, MISH blocks, decompresses partitions (LZFSE, XZ, Zlib, Bzip2, Raw). CRC32 validation of the data fork, each partition and the master checksum.
- **hfsplus** — HFS+/HFSX filesystem reader. B-tree catalog traversal, extent overflow, resource forks, extended attributes, `volume_name()`, Mac Roman→UTF-8 unicode. A `/` in a name appears as `:` in paths, as on macOS. The Attributes B-tree is read on first use, so a damaged one does not fail `open`.
- **xara** — XAR archive and PKG installer parser. Reads XAR header + gzip-compressed TOC XML, extracts heap entries, understands product/component/flat packages.
- **pbzx** — PBZX archive reader/writer + CPIO parser. Reads every `pbz?` container codec (`pbzx` LZMA, `pbze` LZFSE, `pbzb` LZBITMAP, `pbzz` zlib, `pbz4` LZ4 in Apple's `bv41` framing), each chunk bounded to its declared size; writes `pbzx`. `ChunkStream` reads the decompressed stream one chunk at a time. Supports CPIO odc (070707), newc (070701), crc (070702 read-only). `Archive` refuses an Apple Archive payload by name rather than parsing it as cpio. The `bv41` framing lives in a private, self-contained module, so it can move to a libcompression-formats crate without breaking anything.
- **apple-aar** — Apple Archive (`AA01`, and `YAA1` from OTA payloads) entry-stream reader on top of `pbzx`'s containers. `open` sniffs `AA01`/`YAA1`/`pbz?` and refuses `AEA1`. `EntryReader` is a lending iterator: `DAT` streams unbuffered, other blobs are buffered within `Limits`. Digest verification (`CKS`, `SH1`/`SH2`/`SH3`/`SH5`) is a reader adapter, `list_line` renders `aa list -v` byte for byte. Unknown keys are kept, unknown entry types listed and counted, an unknown type character is fatal. Extraction to the host belongs in `dpp`.
- **apfs** — APFS filesystem reader. Fletcher-64 checksums, checkpoint scanning, B-tree traversal, object map resolution, catalog records, extended attributes (embedded and data-stream), every volume in a container (`volumes`, `open_volume`), sealed volumes (fext tree, headerless hashed catalog verified to the root hash, per-file data hashes; `set_verify_seal`), and a bounded cache of verified B-tree nodes (`set_node_cache_limit`). The `btree` module is crate-private: its comparators must reproduce on-disk key ordering, so `catalog` and `omap` own them and expose record-level operations instead.
- **cmpfs** — decmpfs decoder, shared by `hfsplus` and `apfs`. Takes the `com.apple.decmpfs` attribute and, when the type calls for it, a resource fork; returns file contents. Filesystem agnostic — it never touches a volume, so both readers keep their own storage handling. Both re-export its `Header`, `Storage`, `XattrKind` and error type.

  It also owns `classify_xattr`, the one place that knows which attribute names
  are compression machinery. `list_xattrs` tags rather than filters: hiding
  would discard what the volume says, and the condition is per-file anyway —
  `com.apple.ResourceFork` is user data on an uncompressed file, which Darwin
  models the same way in `decmpfs_hides_xattr`.

- **apple-lzbitmap** — LZBITMAP decoder: one stream (`ZBM` + version, chunks, end chunk) in, bytes out. `no_std`, no dependencies, no `unsafe`, and stricter than every other reader: unused literals, distances, masks or selectors, and padding other than Apple's, are refused. Framing streams into files (decmpfs offset table, stored-block marker, slack after the end chunk, trimmed with `decode::stream_len`) is the caller's. `cmpfs` does that framing for types 13 and 14. Its fixture test uses `apfs` as a path-only dev-dependency, which packaging strips, so `apfs → cmpfs → apple-lzbitmap` does not form a publish cycle.
- **dpp** — Pipeline library. Chains udif→hfsplus/apfs→xara→pbzx. Provides `DmgPipeline` (with `open_filesystem()` / `open_filesystem_with_mode()`), `FilesystemHandle` (unified HFS+/APFS access), unified types (`FsType`, `FsFileStat`, `FsVolumeInfo`, `FsDirEntry`, `FsWalkEntry`, `FsEntryKind`), `find_packages()`, `extract_pkg_payload()`, `ExtractOptions` (extraction never overwrites unless `overwrite` is set). `open_payload_file` sniffs a standalone payload into `Payload::{Cpio, AppleArchive}`; `AppleArchive` streams entries, verifies digests on extract and extracts through the same host-path and no-overwrite helpers as `FilesystemHandle`.
- **dpp-tool** — CLI tool with subcommands for interactive exploration of each pipeline stage. The `fs` command auto-detects HFS+ or APFS; `hfs` and `apfs` commands target specific filesystems. Global `--in-memory` / `--temp-file` flags control extraction mode. `payload` commands auto-detect a standalone Apple Archive by magic; `payload ls -v` prints `apple_aar::list_line`.
- **xtask** — repository automation, not part of the pipeline. `publish = false`, and nothing depends on it. See [Development](DEVELOPMENT.md).
- **dpp-python** — Python bindings via PyO3 + maturin. Wraps the `dpp` crate API as a native Python extension module (`cdylib`). Provides `dpp.open()`, `DmgPipeline`, `FilesystemHandle`, `DmgArchive`, `DmgBuilder`, `PkgReader`, `XarArchive`, `Archive`, `CpioBuilder`, `PbzxWriter`, `AppleArchive`, `HfsVolume`, `ApfsVolume`, and frozen data types. Exception hierarchy maps Rust errors to Python exceptions.
