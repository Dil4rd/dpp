# Implementation Notes

Tricky parts encountered while implementing the HFS+ parser.

## B-tree traversal

HFS+ B-trees use variable-size keys. The node descriptor contains the number of records, but offset entries are stored at the **end** of the node (growing backwards). Each offset is a `u16 BE` pointing to the record start within the node.

```
Node layout:
+------------------+
| Node descriptor  |  14 bytes
+------------------+
| Record 0         |
+------------------+
| Record 1         |
+------------------+
| ...              |
+------------------+
| Free space       |
+------------------+
| Offset[N]        |  2 bytes, growing from end
| Offset[N-1]      |
| ...              |
| Offset[0]        |
+------------------+
```

## Extent overflow

Files with more than 8 extents store additional extent records in the extents overflow B-tree. The key is `(fork type, file ID, start block)`. When reading a file, you must check if the inline extents cover the full logical size — if not, look up overflow records.

- **System-fork B-tree overflow:** The Extents Overflow B-tree (CNID 3) is always read strictly from its 8 inline extent descriptors (matching xnu and `fsck_hfs`). Catalog (CNID 4) and Attributes (CNID 8) B-trees resolve overflow extents lazily from CNID 3 via the shared `ExtentMap` (`extent_map.rs`) on the first node read past inline coverage, capped at `extents::MAX_FORK_EXTENTS` (65,536 descriptors). Callers that build headers directly can use `btree::read_btree_header_with_extents` or `BTreeHeaderRecord::resolve_overflow_extents`.
- **Straddling B-tree nodes:** `btree::read_node` reads through `ExtentMap::read_exact_at`, taking a single `seek` + `read_exact` fast path when a node fits inside one contiguous extent and reading piece-by-piece across boundaries when a node straddles non-adjacent extents.
- **`ForkReader::with_overflow_extents`:** `ForkReader::new` maps only the 8 inline extents. `ForkReader::with_overflow_extents` resolves overflow extents into the same `ExtentMap` when inline coverage is smaller than `fork.logical_size`, giving `O(log E)` segment lookup (`partition_point`) during `Read`. `HfsVolume::open_file` uses it automatically whenever inline descriptors do not cover the fork.

## Unicode key comparison

HFSX uses binary comparison (straightforward), but HFS+ uses case-insensitive comparison with Apple's custom Unicode folding. Our implementation handles HFSX correctly. HFS+ case-insensitive matching follows Apple's FastUnicodeCompare and its folding table (see FORMATS.md).

## Catalog thread records

Thread records in the catalog map a CNID back to its parent CNID and name. They're essential for path resolution — to find `/a/b/c`, we resolve each component by looking up (parent_cnid, "name") in the catalog, starting from CNID 2 (root).

## Block size alignment

Data fork reads must be aligned to the volume's block size. The logical size may be less than `total_blocks * block_size` — the last block can be partially used.

A block is any power of two from 512 bytes to 2 GiB (`HFSMAXBSIZE`), so nothing allocates a whole block: each extent is read as one contiguous byte range in pieces of at most 64 KiB (`extents::MAX_READ_BUFFER`).

## Date conversion

HFS+ epoch is 1904-01-01 00:00:00 UTC. The offset from Unix epoch (1970-01-01) is **2082844800 seconds**. Dates can be 0 (meaning "not set").
