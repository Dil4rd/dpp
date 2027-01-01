# Open Work

Findings from the Sep 2026 audit, ordered by what is safe to do next. Reasoning
and criteria live in [Forensic Direction](FORENSIC-DIRECTION.md).

Sites are named by file and construct, not line: the Sep 2026 line numbers
drifted, so find each with `rg`. Severity is about what
reaches the caller: **high** = wrong data returned as if it were right;
**med** = silent omission; **low** = cosmetic or unreachable.

Provenance is marked. Items I verified by reading the code or measuring are
`[verified]`; items reported by an audit agent and not independently checked
are `[unverified]` — confirm before acting.

## Done

Tier 1 items 1-4 and 10-12, in udif 0.4.0, pbzx 0.4.0 and apfs 0.3.0:

- udif: short decodes rejected across all four codecs; writer pads the final
  chunk; raw remainder uses checked arithmetic
- pbzx: cpio entry data read in the format its header declared; odc filesize
  and mtime widened past 32 bits; zero chunk header with data behind it
  rejected
- apfs: extent block numbers that overflow the address space rejected

Item 6 in apfs 0.3.0: `lookup_extents` returns `FileExtentRecord`, so each
extent is placed at the `logical_addr` from its own key rather than at the sum
of preceding lengths. Interior holes read as zeros and `ApfsForkReader` reads
through them. Overlapping extents and a gap after the final extent stay
`PROVISIONAL(anomaly-channel)`: the trailing case cannot be told apart from
lost extent records, so it is a short count rather than fabricated zeros.

The `read_file` half of item 7 in hfsplus 0.3.0; see that entry for the rest.

Item 5 in apfs 0.4.0: the six unverified `read_block` sites in `btree`,
`omap` and `lib` go through `read_object`, so every metadata block is
Fletcher-64 verified and a corrupt one fails with `InvalidChecksum` instead
of being parsed. Synthetic corrupt-node tests cover the b-tree paths; all
fixture tests still pass, as the pre-switch measurement predicted.

Listing/stat agreement in apfs and hfsplus 0.4.0 (not a numbered audit
item): `list_directory` and `walk` resolve the sizes `stat` resolves
(decmpfs, and symlink targets on APFS), and hfsplus `stat` derives its kind
from the file mode instead of reporting every file record as `File`. Fixture
tests pin walk-vs-stat agreement on both real images.

Item 9 in apfs and hfsplus 0.4.0: comparators are fallible
(`Fn(&[u8]) -> Result<Ordering>`, a breaking change to the public
`hfsplus::btree::search_btree`), and all five sites fail on an undecodable
key instead of ordering `Less` past the damage. Each site carries
`PROVISIONAL(anomaly-channel)`: the target state is a reported miss with the
affected key range, not an abort. No fixture can trigger the old false
negative — a corrupt key cannot exist in a healthy image — so unit tests on
the comparators are the only coverage, and fixture tests pin the healthy
path.

Dec 27–Jan 1 (`dev`):
- `hfsplus 0.8.0-dev`: Finder info (`user_info` / `finder_info`,
  `SYMLINK_FILE_TYPE`, `SYMLINK_CREATOR`), catalog record `flags` and helpers
  (`FLAG_*`, `is_locked`, `has_attributes`, `has_security`, `has_date_added`),
  `VolumeAttributes` bitmask and header-derived `JournalState` /
  `journal_state()` (A2), optional default-on `decmpfs` feature, lazy extents
  loading with `total_blocks == 0` absent-fork gating and B-tree size checks,
  `read_resource_fork` / `read_resource_fork_by_id`, `UF_COMPRESSED` gating
  with corrupt-header isolation in listings, catalog `key_compare_type` and
  empty-key ordering, header/key checks and `com.apple.ResourceFork` routing,
  system-fork B-tree overflow (CNID 4 & 8) and straddling-node reads (B1+B2),
  `ForkReader::with_overflow_extents` (Tier 1 #8), and multi-node / overflow /
  straddling `testutil` builders.
- `apfs 0.6.1-dev`: `UF_COMPRESSED` gating for `decmpfs`, corrupt-header
  isolation in listings, `MAX_DECMPFS_XATTR_BYTES` (64 KiB) cap on data-stream
  `com.apple.decmpfs` attributes, and removing a duplicate catalog path
  resolution in `open_file`.
- `udif 0.7.2-dev`: streaming whole-disk extraction (`decompress_all_to`,
  `extract_all_to`, `extract_all_to_file`, #34).

## Next: the anomaly channel

Design options, prior art and a staged proposal are in
[Anomaly Channel](ANOMALY-CHANNEL.md) — proposed, awaiting review. Agreed
scope: a slim channel (uncapped counts plus capped, region-carrying detail)
on the handle, strict by default; every whole-object operation reports
uncovered subranges of its own scope. Coverage maps and the unaccounted-space
check are deferred to a later `validate` iteration; `dpp-tool` is the first
consumer.

**This is the critical path, ahead of the remaining Tier 1 items.** Nearly
everything below is "containable, needs reporting", and tightening those first
just adds more `PROVISIONAL(anomaly-channel)` markers to unwind later.

Model it on `pbzx`'s `ExtractStats`, but carry the affected **region** in the
format's own address space — byte range, key range, or TOC subtree — not a
counter. "bytes 4096-4608 of partition 0 were not recovered" is investigable;
"1 block skipped" is not.

`rg 'PROVISIONAL\(anomaly-channel\)'` lists the sites to revisit once it
exists. `rg 'DELIBERATE\(fatal\)'` lists the one that must **not** be relaxed
by symmetry.

Do not relax these when it lands; they are containable and want
degrade-and-report, not a new abort:

- making raw runs strict (`udif`)
- erroring on over-long decodes (`udif`)

## Tier 1 remainder: defects returning wrong data

**7. hfsplus `read_fork_data` reports a short read as success** `[verified]`
— med, and waiting on the anomaly channel by design.

`read_fork_data` (`hfsplus/src/extents.rs`) ends `Ok(bytes_written)` with
no check that it reached `total_bytes`, so a fork whose extents end early
returns a byte count the caller must compare against `logical_size` itself.

As of hfsplus 0.3.0 `read_file` does that comparison and fails with
`CorruptedData` rather than returning a short buffer, so the common path is
covered. That strictness is *terminal, not provisional* — its return type is
`Vec<u8>`, which cannot express "complete except for a hole", so it must be
complete or fail whatever the reporting policy becomes. The channel would add
a sibling API, not change this one.

`read_fork_data` is left as it is on purpose. It is the streaming primitive, a
truncated fork is absolutely addressed, and its target state is
degrade-and-report — so making it strict now would only have to be relaxed
again. Do it once, with the channel. `read_file_to` still returns the
recovered count, and a test pins that asymmetry so it is not "fixed" by
symmetry.

**8. hfsplus `ForkReader` cannot see overflow extents** — **Done (in
`hfsplus 0.8.0-dev`):** `ForkReader::with_overflow_extents` resolves overflow
extents lazily via the shared `ExtentMap` (with `O(log E)` segment lookup in
`Read`), and `HfsVolume::open_file` calls it whenever inline descriptors do
not cover `logical_size`.

## Tier 2: silent data modification

Needs the type changes from step 2 of the sequencing, and the
`#[non_exhaustive]` decision first.

- `apfs/src/catalog.rs`, `inode.map_or((0, 0, 0), ...)` — fabricates size and both
  timestamps; the entry is still returned and is indistinguishable from a real
  zero-length, epoch-stamped file. **The worst single site in apfs.**
- `apfs/src/catalog.rs`, `apfs/src/lib.rs` — `_ => EntryKind::File`
  reports FIFOs, sockets and devices as regular files
- `apfs/src/catalog.rs` — **partially done (apfs 0.6.0):** `drec_name_bytes`
  now returns raw `&[u8]` without `from_utf8_lossy` (`lookup_drec` and
  `NotADirectory` still format errors with `from_utf8_lossy`). Still open:
  truncation at the first embedded NUL in `drec_name_bytes`.
- `apfs/src/catalog.rs` — xattr length clamp (`value.len().min(4 + data_len)`) returns a short buffer as
  complete
- `apfs/src/superblock.rs` — `max_file_systems` above 100 is clamped
  without a report (marked `PROVISIONAL(anomaly-channel)`; the on-disk array
  has 100 slots, so no volume is hidden); lossy volume name (`from_utf8_lossy`)
- `apfs/src/lib.rs` — symlink target strips *all* trailing zeros
- `apfs/src/lib.rs` `walk_level` — **Done (apfs 0.6.0 / dpp 0.10.0):**
  `WalkEntry` stores raw `components: Vec<Vec<u8>>`, `WalkEntry::path_str()`
  fails loudly on `/` or invalid UTF-8, and `dpp` escapes host path components
  injectively.
- `hfsplus/src/unicode.rs` — **partially done (hfsplus 0.7.0):** catalog
  entries now emit raw `Vec<u16>` (strict `name_str()` / `path_str()`;
  `parse_catalog_key` checks `name_length * 2` bytes). Still open in the
  utility helpers: `utf16_to_string` uses `from_utf16_lossy` (unused by volume
  listing) and `utf16be_to_u16` drops a trailing odd byte via `as_chunks::<2>()`.
- `udif/src/reader.rs` — partition `ID`/`Name`/`Attributes` default to
  `0`/`""`, and `0` collides with a real partition 0
- `pbzx/src/cpio.rs` — `check: 0` for odc conflates "format has no
  checksum" with "checksum is zero"

## Tier 3: fail-safe

One bad entry destroys the whole result.

- `apfs/src/lib.rs` (`walk_level`) + `btree.rs` — one corrupt node kills the entire
  `walk()`
- `apfs/src/catalog.rs` — `Err(_) => continue` drops entries with no
  counter
- `apfs/src/superblock.rs` — silent `continue`s; a fully corrupt
  checkpoint area falls back to the block-0 superblock and the caller sees a
  successful open on stale metadata
- `hfsplus/src/catalog.rs` — `?` aborts the listing and discards entries
  already collected; a non-leaf forward link truncates the listing
  and returns `Ok`
- `hfsplus/src/lib.rs` (`walk`) — one unreadable subdirectory aborts the whole walk
- `udif/src/reader.rs` — out-of-bounds block runs dropped with a bare
  `continue`
- `pbzx/src/cpio.rs` — device nodes, FIFOs and sockets silently consumed
  and not counted
- `pbzx/src/cpio.rs` `peek_format` guards — a garbage archive lists as empty
  rather than erroring

## Performance

**Done (Dec 2026):** separator-key pruning in B-tree scans, a bounded cache of
verified nodes (`set_node_cache_limit`, 64 MiB default), and an inode plus its
decmpfs/symlink xattr read in one cursor descent that crosses leaf boundaries.
Measured with `apfs/examples/apfs_perf.rs` in release builds: median of 5 runs
(3 for rootfs), fresh volume per run, node counts from a
`--cfg apfs_stats` build. Each cell is ms / node reads (/ node hashes on sealed
images). Golden output (full walk with sizes, SHA-256 of every file) was
identical after every step on all four images.

| image | workload | baseline | 1: pruning | 2: cache | 3: cursor |
|---|---|---|---|---|---|
| iOS 16.5 cryptex (sealed) | walk | 738 / 42,919 / 15,703 | 256 / 14,698 / 6,296 | 7.9 / 94 / 92 | 7.0 / 94 / 92 |
| | list 20 dirs | 215 / 13,135 / 4,631 | 46 / 2,701 / 1,153 | 2.3 / 41 / 39 | 2.4 / 41 / 39 |
| | stat 200 | 1,141 / 69,713 / 24,311 | 206 / 11,906 / 5,042 | 8.1 / 91 / 89 | 10.9 / 91 / 89 |
| | read all | 5,539 / 354,510 / 122,236 | 1,049 / 60,175 / 24,800 | 43 / 101 / 92 | 47 / 101 / 92 |
| macOS 14.6 cryptex (sealed) | walk | 4,172 / 248,859 / 86,783 | 699 / 40,344 / 17,278 | 19.6 / 233 / 229 | 17.6 / 233 / 229 |
| | list 20 dirs | 1,230 / 43,085 / 14,581 | 40 / 2,324 / 994 | 2.8 / 66 / 62 | 2.8 / 66 / 62 |
| | stat 200 | 7,115 / 289,475 / 97,823 | 263 / 14,813 / 6,269 | 15.9 / 226 / 222 | 15.6 / 226 / 222 |
| | read all | 57,875 / 3,644,193 / 1,225,977 | 3,389 / 190,410 / 78,954 | 179 / 251 / 232 | 195 / 251 / 232 |
| appfs.raw | walk | 63.7 / 7,601 | 15.3 / 1,833 | 1.2 / 44 | 1.5 / 44 |
| | list 20 dirs | 24.6 / 3,002 | 6.0 / 700 | 0.7 / 28 | 0.8 / 28 |
| | stat 200 | 179 / 21,470 | 35 / 4,058 | 2.9 / 44 | 3.6 / 44 |
| | read all | 860 / 28,065 | 679 / 4,445 | 627 / 44 | 638 / 44 |
| iOS 16.5 root fs, 141k files (unsealed) | walk | >900 s, timed out | 70.0 s / 8,303,198 | 4.41 s / 129,592 | 5.56 s\* / 113,936 |
| | list 20 dirs | 62.5 s / 7,378,485 (1 run) | 34 / 3,653 | 7.0 / 336 | 11.6\* / 336 |
| | stat 200 | 571 s / 68,065,814 (1 run) | 440 / 47,074 | 80 / 2,154 | 139\* / 2,154 |
| | read all | >900 s, timed out | 443.5 s / 43,031,925 | 116.3 s / 1,407,867 | 172.6 s\* / 1,598,201 |

\* Taken while other jobs held two of the four cores; the node counts are
unaffected. The fixture step-3 times are from a quiet run.

Step 3 is invisible with the cache on, since the catalog is already cached.
With the cache off (`APFS_PERF_CACHE=0`) it isolates against step 1: walk
reads 8,591 nodes instead of 14,698 on the iOS cryptex, 24,173 instead of
40,344 on macOS, and 1,433 instead of 1,833 on appfs.raw.

The root fs `read all` row is cache-bound: its catalog is larger than the
64 MiB default, so CLOCK churns, and steps 2 and 3 differ by eviction luck.
With a 512 MiB cache, step 3 reads 34,904 nodes in 113.6 s, the rest being
decompression. A synthetic 42,001-record catalog test (CI, counts not times)
pins the pruning: listing the newest directory reads 213 nodes, against 4,548
before.

Left: `lookup_drec` still scans every record of a parent to find one name,
because hashed drec keys need the name hash (normalised CRC-32C) to seek. That
cost now dominates `stat` and path resolution in large directories. Index and
leaf searches are linear in the keys of a node; binary search would cut
comparisons further but was not needed to reach these numbers. Object map
lookups were not memoised: with the node cache, their nodes are hits.

**Memory: batch size done; the rest open.** Investigated 2026-12-18 with a
counting allocator (heaptrack/valgrind were not available):
- Temp-file mode peaked at 165-255 MB. Almost all of it was udif's parallel
  decode batching (`PARALLEL_BATCH_BYTES`, then 64 MiB): the streaming loop in
  `decompress_partition_to_parallel` holds the batch being read, the batch
  being decoded and its decoded output at once. Thread count barely mattered
  (137-193 MB at 1 thread). The walk, plist and catalog were under 1 MB.
  Decoder state was about 1 MB for zlib and about 16 MB for LZMA.
- In-memory mode's floor is the decompressed partition, allocated once and
  moved into the `Cursor` without a copy. The 170-210 MB on top was the same
  batches.
- **Done:** the batch is 16 MiB. Temp-file peaks dropped to 57-89 MB at the
  same or better speed (`pkg ls` on the KDK: 241 MB / 6.0 s became 85 MB /
  4.0 s), and in-memory to 743/836 MB. 4 MiB lost parallelism on the 4 MiB
  LZMA blocks of googlechrome.dmg (14.7 s).

**Further memory work (later):**
1. Size batches by thread count, e.g. about two blocks per thread with a
   floor. Expected 30-60 MB.
2. Stop double-buffering. Drop each block's stored bytes once decoded, or
   decode into reused per-thread buffers. A further ~20-30 MB (inferred).
3. One block of up to `MAX_BLOCK_BYTES` (64 MiB) still overshoots the batch
   cap, because the loop adds a block before checking.
4. glibc arenas and thread stacks account for 30-45 MB of RSS over heap
   (inferred, not measured).
5. A build without `parallel` peaks at 7-23 MB but runs 1.5-3.5x slower. A
   documented "low memory" option could be worth offering.

## Tests and infrastructure

- **No real-image decmpfs coverage, and none possible from `tests/`.** Measured
  Sep 2026 while adding it: `hfsp.raw` has `attributes_file.logical_size == 0`
  — no attributes file at all, so the whole HFS+ Attributes B-tree path is
  synthetic-only. `appfs.raw` has 126 of 129 files carrying attributes (610
  values over seven names, all resolving) but **not one compressed file** on
  either volume. So decompression itself is proved only by `cmpfs`'s unit tests
  and the synthetic `hfsplus` ones. A fixture containing a macOS system volume
  would close both gaps at once; nothing in `tests/` can. Dec 2026: the real
  iOS and macOS cryptex fixtures in `apfs/tests` now cover APFS type-14
  (LZBITMAP) files; the rest of this item was not re-checked.
- Thin real-image XAR coverage. The only XAR fixture, `KernelDebugKit.pkg` in
  `tests/kdk.dmg`, has no symlinks and no `<ea>` blocks, so fixture tests are
  structurally blind to that bug class. It does carry a real RSA signature and
  a three-certificate chain, so it covers capability gap D.
- Decide `#[non_exhaustive]` for data enums. Blocks Tier 2. See External
  dependents below: all three match only on error *strings*, so a new data-enum
  variant breaks them only where they match exhaustively.
- `hfsplus::testutil` multi-node/overflow/straddling builders — **Done (in
  `hfsplus 0.8.0-dev`):** `catalog_records_per_leaf`,
  `attributes_records_per_leaf`, `fragment_catalog_extents`,
  `fragment_attributes_extents`, `fragment_last_file_extents`, and `block_size`
  down to 512 bytes exercise index-node descent, overflow extents, and
  straddling nodes without external fixtures.
- `apfs` has no `docs/FORMATS.md`, unlike the other format crates.

## Capability gaps

Formats and questions the pipeline cannot currently reach. None of these is a
defect — nothing here returns wrong data — so they sit behind everything above.
Worth stating the cost of taking them early: each new parser enlarges the
surface the anomaly channel has to cover, so one landed before the channel is
one more to retrofit. `cmpfs` already added a
`PROVISIONAL(anomaly-channel)` marker and a fifth call site to item 9.

**A. No BOM parser.** Every `.pkg` carries a `Bom`; `xara` extracts it as
opaque bytes and nothing reads it. Two consequences. Listing a payload's
contents currently goes through `PbzxArchive::list`, which materialises the
whole decompressed cpio stream because cpio has no index — a 5 GB payload
costs 5 GB of decompression to answer what is in it, where the BOM answers the
same question from a few hundred KB of random-access B-tree. And the BOM
carries a CRC32 per file, which the `newc` format Apple ships structurally
cannot, so per-file integrity is unavailable from the payload alone.
Separately, `/var/db/receipts/*.bom` on an extracted system volume records
what an installer actually wrote, and is unreachable today. The format is
small and well understood, and `hfsplus/src/attributes.rs` is a recent worked
example of the same shape. The name `bom` is taken on crates.io.

Checked Dec 2026: a reader already exists, `apple-bom` 0.3.0 (MIT OR
Apache-2.0, 2024), but it slices unchecked on-disk offsets, has no cycle guard
on tree descent or the leaf chain, and allocates from untrusted counts — the
panic class this workspace has already removed. Use it as a layout reference,
not a dependency. `bomutils` is GPL-2.0+: behaviour reference only. `bomstore`
and `lsbom` are free names. `tests/kdk.dmg` carries two real BOMs
(`KDK.pkg/Bom` 948 KB over a 966 MB payload, so branch nodes are exercised;
`KDK_SDK.pkg/Bom` 37 KB). Undocumented in every reference: `Size64` (sizes
≥ 4 GiB), `HLIndex` (hardlinks), the fat-binary `architecture` field, and
whether parents always precede children.

Verified on macOS 26.3: the magic is `BOMStore`, and `lsbom -p MUGsc` prints
mode, uid, gid, size and a 32-bit checksum per file. `lsbom` and `mkbom` both
ship with macOS, so unlike decmpfs this work would have an oracle on both
sides — generate with one, cross-check against the other.

**B. Apple Archive (AA01) is read** — done (Dec 2026). `pbzx` decodes every
`pbz?` codec, `apple-aar` reads `AA01`/`YAA1` entry streams, and `dpp`
(`open_payload_file`, `AppleArchive`), `dpp-tool payload` and `dpp-python`
(`AppleArchive`) list and extract them. Digests are verified on extract, not on
list; `AEA1` is refused. Oracles in `tests/apple-archive/` (gitignored): `payload
ls -v` equals `aa list -v` byte for byte on all 7 `aa archive` samples and both
OTA chunks; every sample extracts to `src.sha256`; every file of the OTA chunk
matches its `.ecc` `SH1`. Package payloads stay cpio: none carrying an Apple
Archive has been seen.

What remains:
- Entry types `B`, `C`, `P`, `S` are modelled from `aa`'s type list but
  unobserved; extraction counts them as special and skips them.
- The meaning of `AFT` (every OTA file entry, `AFT=9`) and `YEC` (the `.ecc`
  blob, 82 bytes per file) is unknown. Both are listed, not interpreted.
- A hard link whose entry carries `SIZ` but no `DAT` is refused
  (`PROVISIONAL(anomaly-channel)`); `aa` was only seen duplicating the data.
- Writing archives, and `AEA1` decryption, are out of scope.
- Metadata (mode, times, xattrs) is not applied on extraction, as for
  filesystems.

**C. LZBITMAP has no pure-Rust decoder.** Done, via `apple-lzbitmap`;
`cmpfs` decodes types 13 (provisional layout, no fixture) and 14 (every file on
both cryptexes). The codec is also what `pbzb` needs, for B.

**D. No signature verification for XAR or pkg** `[verified]`. `xara/src/toc.rs`
does not look at `<signature>` at all, so the toolchain cannot say whether a
package was signed or by whom.

Measured against `KernelDebugKit.pkg` inside `tests/kdk.dmg`, which is signed:

```xml
<checksum style="sha1"><offset>0</offset><size>20</size></checksum>
<signature style="RSA"><offset>20</offset><size>256</size>
  <KeyInfo><X509Data><X509Certificate>...   (3 certificates)
```

Correction to what was recorded here before: this is **not** CMS. The style is
`RSA` — a 2048-bit signature over the TOC checksum — and the certificate chain
is inline in the TOC as base64 DER, leaf then Apple Software Update
Certification Authority then Apple Root CA. CMS appears as `<x-signature>`,
which this package does not carry. Any implementation has to handle both, and
only the second needs a CMS parser.

The heap therefore opens with the checksum at 0 and the signature at 20, both
relative to `heap_offset`, which is `pub(crate)` in `xara/src/lib.rs`. That is
the argument for an off-by-default feature on `xara` rather than a separate
crate: a sibling would need `heap_offset` and the raw compressed TOC bytes
made public purely to reach them, pinning the internal layout in semver.

Note the fixture already exists, so this is testable without acquiring
anything: `tests/kdk.dmg` holds a real Apple-signed package.

## Deferred hfsplus backlog (Dec 2026 audit)

From `tools/hfs-edges/findings/25-crate-backlog.md` and `32-consolidation.md`
(A2, B1, B2, C2, and the multi-node/overflow/straddling `testutil` builders
landed in `hfsplus 0.8.0-dev`):

- **A1 / A3 — journal-replay overlay & CNID flagging:** opt-in read-only
  replay overlay (`ReplayMode::Committed` vs default `Home`) for dirty HFS+J
  volumes, plus flagging `.journal` and `.journal_info_block` as system-hidden
  by CNID (still listed, not suppressed).
- **B4 — Unicode-3.2 `resolve_path`:** apply Apple's measured Unicode-3.2
  decomposition (BMP only, excluding U+2000–U+2FFF and U+F900–U+FAFF; 3.2
  combining-class reorder) with verbatim fallback. Stock NFD differs on 1,092
  code points. Case folding already matches Apple on all 65,536 units.
- **B3 — extent-past-EOF typed error policy:** decide explicitly and replace
  the incidental `UnexpectedEof` when an extent lies past the backing end
  (xnu silently truncates to 0; `fsck_hfs` flags `E_ExtEnt`).
- **C1 — `treeDepth` / leaf-`height` warning:** waiting on the anomaly channel;
  keep descent non-fatal so corrupt-header trees remain recoverable.
- **C4 — alternate volume header check:** optional signal comparing primary vs
  alternate VH at `-1024` from the end (primary remains authoritative, matching
  xnu).
- **C5 — special-file `EntryKind`, `rdev`, and date decoding:** batch with
  Tier 2 / `#[non_exhaustive]` (keep raw fields alongside decoded values).
- **C8 — HFS wrapper offset detection:** detect classic `'BD'` MDB and compute
  `drAlBlSt * 512 + drEmbedExtent.startBlock * drAlBlkSiz`; requires an
  explicit xnu (`H+`-only) vs Linux (`H+`/`HX`) decision.
- **C9 — unrecognized attribute `recordType` parity:** `list_xattrs` lists the
  name while `get_xattr` returns `CorruptedData` (xnu returns `ENOATTR`).

## External dependents

Checked Dec 2026 against the crates.io reverse-dependency API. All three pin a
line that predates the input-hardening releases.

| Dependent | Crate | Requirement | Works around |
|---|---|---|---|
| `systemless` 0.133 (classic Mac emulator) | hfsplus | `^0.2.4` | no volume-name accessor; `resolve_path` cannot address names containing `/`; Finder info parsed from raw catalog bytes with an O(n²) leaf scan; own fork/overflow-extent reader |
| `startup-disk` 0.1.7 | apfs | `^0.2.3` (main: `0.3`) | `ApfsVolume::open` reaches only the first volume, so it re-does the open sequence, reading the volume superblock unchecksummed, with no decmpfs or memory bound; `catch_unwind` for panics fixed only in 0.5.0 |
| `archmeld` 1.4.15 | xara | `^0.3`, vendored patch | quick-xml ≥ 0.41 |

The 0.3.3 backport (`release/xara-0.3`, refreshed on
`release/xara-0.3.3-refresh`) will **not** be published: archmeld gets an
upgrade to the current xara line instead. Shipped: APFS volume enumeration
(`volumes`, `open_volume` in `apfs 0.5.1`), `hfsplus` `volume_name()` and
`/`-in-name handling (`hfsplus 0.6.0`). Landed on `dev` (`hfsplus 0.8.0-dev`):
Finder info on catalog records, `read_resource_fork*`, lazy extents loading
with `total_blocks == 0` absent-fork gating, optional `decmpfs` feature, and
`ForkReader::with_overflow_extents`. Once `0.8.0` ships, offer each project an
upgrade.

## From the dependent upgrade drafts (Dec 2026)

Drafts are in `tools/dependent-prs/`. They were written against the 2026-12-18 release and have not been opened.
- **Done (`hfsplus 0.8.0-dev`):** Finder info (`user_info`, `finder_info`) on
  `CatalogFile` and `CatalogFolder`.
- **Done (`hfsplus 0.8.0-dev`):** `HfsVolume::read_resource_fork` and
  `read_resource_fork_by_id`.
- **Done (`hfsplus 0.8.0-dev`):** `HfsVolume::open` loads the extents-overflow
  B-tree lazily and treats `extents_file` / `attributes_file` as absent when
  `total_blocks == 0` (matching xnu, `fsck_hfs`, and Linux).
- **Done (`hfsplus 0.8.0-dev`):** optional default-on `decmpfs` feature
  (`default-features = false` drops `cmpfs` and its codec crates).
- **Done:** `wasm32-unknown-unknown` build verification completed.
- **Open:** No crate declares `rust-version`. The effective floors are apfs 1.88 (`sha2` 0.11), xara 1.86, and hfsplus and cmpfs 1.85.

## Parked: raw images in dpp-tool

`dpp-tool` rejects every raw image (`tests/appfs.raw`, `tests/hfsp.raw`, the cryptexes) with "expected 'koly' trailer": `DmgPipeline::open` assumes UDIF.

The magics tell them apart:
- `NXSB` at 32 is an APFS container;
- `H+`/`HX` at 1024 is an HFS+/HFSX volume;
- `EFI PART` at 512 or 4096 is GPT, `ER`+`PM` is APM, plus MBR;
- `koly` at the end is UDIF.

Options:
- (A) Detect inside `DmgPipeline::open`.
- (B) A detecting `dpp::open_image` returning `Image::{Dmg, Apfs, Hfs}`, opening raw volumes directly with no temp file. Recommended.
- (C) CLI-only detection.

Raw partitioned disks (GPT/APM/MBR) would be a second phase. Parked 2026-12-19 until the dpp-tool architecture review.

## Open in xara

Four behaviours agreed for a follow-up and not yet done as of xara 0.4.0.
Check with the contributor before starting any of them; he may be mid-flight.

1. unrecognised or missing `<type>`, a symlink with no `<link>`, and a
   malformed `id` are fatal, and are coerced to a default; neither should
   happen
2. `<link>` is discarded on non-symlinks. Note the format detail, since the
   obvious assumption is wrong: xar writes `<link>` only for symlinks
   (`xar_prop_set(f, "link", target)` in `lib/stat.c`). Hardlinks instead carry
   `xar_attr_set(f, "type", "link", ...)` — an attribute on `<type>` valued
   `original` for the first occurrence and the original's id for the rest.
   `xara` reads only the *text* of `<type>` and drops that attribute, so
   hardlink identity is lost entirely. Decide whether to model it before
   touching `<link>` handling.
3. `type` and both checksums get `.trim()` while `name` and `link` are
   verbatim
4. `extract.rs` propagates the decode-size errors, so one corrupt entry kills
   the run and leaves a partial tree

`enctype="base64"` on `<name>` is decoded as of xara 0.4.0, and needs no
policy decision: it is `<name>`-only by construction, not a general data
transformation. Both sides of the reference agree — `xar_prop_serialize` gates
the base64 branch on `key == "name"`, `xar_prop_unserialize` honours the
attribute only when `isname`, and libarchive sets `base64text` only in its
`name` branch and decodes only in `case FILE_NAME`. Recorded in
`xara/docs/FORMATS.md`.

Do **not** extend the decode to `<link>` or other elements. No conforming
writer emits them and no reference reader decodes them, so doing so would
reinterpret valid archives and add whole-TOC fatal paths for input that xar
and libarchive read without complaint.
