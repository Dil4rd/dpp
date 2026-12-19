# Format Specifications

This document describes the binary formats supported by the pbzx library.

## Supported Formats

| Format | Magic | Description |
|--------|-------|-------------|
| PBZX | `pbzx` | Apple's streaming XZ compression |
| pbz? family | `pbze` `pbzb` `pbzz` `pbz4` | The same container with LZFSE, LZBITMAP, zlib or LZ4 chunks (read only) |
| CPIO odc | `070707` | POSIX.1 portable format |
| CPIO newc | `070701` | SVR4 format (no CRC) |
| CPIO crc | `070702` | SVR4 format (with CRC) |

## PBZX Structure

PBZX is Apple's streaming compression format used in macOS software updates and installer packages (`.pkg` files). The format wraps XZ-compressed chunks of a CPIO archive.

```
+------------------+
| Header (12 bytes)|  Magic "pbzx" + chunk size (u64 BE)
+------------------+
| Chunk 1          |  uncompressed_size (u64 BE) + compressed_size (u64 BE) + XZ data
+------------------+
| Chunk 2          |
+------------------+
| ...              |
+------------------+
| Chunk N          |
+------------------+
```

The concatenated decompressed chunks form a CPIO archive.

The stream ends at EOF: there is no terminator record. The payload fixture is
255 chunks running exactly to the end of the file with no marker. A chunk
header of all zeroes is therefore only meaningful as the very last bytes of a
stream; one appearing with data behind it is corruption, and treating it as a
clean end would silently truncate the archive.

### Header

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 4 | ASCII | Magic bytes `pbzx` |
| 4 | 8 | u64 BE | Flags (chunk size hint) |

### Chunk

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 8 | u64 BE | Uncompressed size |
| 8 | 8 | u64 BE | Compressed size |
| 16 | varies | bytes | XZ-compressed data |

If `compressed_size == uncompressed_size`, the chunk data is stored uncompressed.

## The pbz? Family

Apple Archive (`aa archive -a <codec>`, macOS 26.3) writes the same container
with the fourth magic byte naming the codec. Measured on the samples in
`tests/apple-archive/` (each 73 chunks, 5 of them stored, first chunk raw size
`0x10000`):

| Magic | `-a` | Chunk payload | First payload bytes, at file offset `0x1c` |
|-------|------|---------------|---------------------------------------------|
| `pbzx` | `lzma` | one XZ stream | `fd 37 7a 58 5a 00` |
| `pbze` | `lzfse` | one LZFSE stream | `62 76 78 32` (`bvx2`) |
| `pbzb` | `lzbitmap` | exactly one LZBITMAP stream, no slack | `5a 42 4d 09` (`ZBM\x09`) |
| `pbzz` | `zlib` | one zlib-wrapped deflate stream | `78 5e` |
| `pbz4` | `lz4` | `bv41` blocks, then `bv4$` | `62 76 34 31` (`bv41`) |

The stored rule (`compressed_size == uncompressed_size`) applies to every codec.

Every chunk must decode to exactly its `uncompressed_size`. The reader stops
one byte past it, so a chunk that inflates further is refused without being
decoded in full, and it refuses bytes left over after the codec's stream ends
(XZ, zlib, LZBITMAP, LZ4).

### `bv41` (LZ4)

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0 | 4 | ASCII | `bv41` |
| 4 | 4 | u32 LE | Raw size of this block |
| 8 | 4 | u32 LE | Compressed size of this block |
| 12 | varies | bytes | One LZ4 block (no frame) |

Blocks repeat until the four bytes `bv4$`, which must be the chunk's last.
In `lz4.aar` the first chunk's only block opens at `0x1c` with raw size
`0x10000`, and `bv4$` sits at `0x43f`, ending the chunk. A block whose raw
size would take the chunk past its `uncompressed_size`, or past 255 times its
own compressed size (the most an LZ4 block can expand), is refused before
anything is allocated for it.

`bv4-` (stored block: magic, u32 LE raw size, raw bytes) is accepted by
analogy with LZFSE's `bvx-`. It has not been observed in any sample, so the
layout is provisional.

An Apple Archive payload decompresses to an `AA01` (or, in OTA payloads,
`YAA1`) entry stream, not cpio. `Archive` refuses one with `Unsupported`
naming it; the entry stream is parsed by the `apple-aar` crate.

## CPIO odc Format (070707)

The POSIX.1 portable format uses octal ASCII for all numeric fields.

```
+------------------+
| Header (76 bytes)|  Magic + metadata in octal ASCII
+------------------+
| Filename         |  namesize bytes (null-terminated)
+------------------+
| File data        |  filesize bytes
+------------------+
| ... repeat ...   |
+------------------+
| TRAILER!!!       |  End marker
+------------------+
```

### Header Fields

| Offset | Size | Field | Description |
|--------|------|-------|-------------|
| 0 | 6 | magic | `070707` |
| 6 | 6 | dev | Device number |
| 12 | 6 | ino | Inode number |
| 18 | 6 | mode | File mode and type |
| 24 | 6 | uid | User ID |
| 30 | 6 | gid | Group ID |
| 36 | 6 | nlink | Number of links |
| 42 | 6 | rdev | Device number (for special files) |
| 48 | 11 | mtime | Modification time |
| 59 | 6 | namesize | Length of filename (including null) |
| 65 | 11 | filesize | File size in bytes |

`mtime` and `filesize` are 11 octal digits, so both hold values up to
8,589,934,591 — 33 bits. Neither fits in a `u32`, and a truncated `filesize`
misstates how many bytes of entry data follow, desynchronising every later
header.

Unlike newc and crc, odc pads nothing: the filename follows the header
immediately, and the file data follows the filename immediately.

## CPIO newc/crc Format (070701/070702)

The SVR4 formats use hexadecimal ASCII and support larger files.

### Header Fields

| Offset | Size | Field | Description |
|--------|------|-------|-------------|
| 0 | 6 | magic | `070701` (newc) or `070702` (crc) |
| 6 | 8 | ino | Inode number |
| 14 | 8 | mode | File mode and type |
| 22 | 8 | uid | User ID |
| 30 | 8 | gid | Group ID |
| 38 | 8 | nlink | Number of links |
| 46 | 8 | mtime | Modification time |
| 54 | 8 | filesize | File size |
| 62 | 8 | devmajor | Major device number |
| 70 | 8 | devminor | Minor device number |
| 78 | 8 | rdevmajor | Major rdev number |
| 86 | 8 | rdevminor | Minor rdev number |
| 94 | 8 | namesize | Length of filename |
| 102 | 8 | check | CRC (crc format only, 0 for newc) |

Header and filename are padded to 4-byte boundaries. File data is also padded to 4-byte boundaries.
