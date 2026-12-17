# LZBITMAP stream format

## Sources

Apple has not documented LZBITMAP. Three independent readers were used, and
each rule below names the one it comes from:

- **libzbitmap** (commit 2fcb080, MIT, Corellium LLC), `libzbitmap.c`:
  Ernesto A. Fernández's reverse-engineered decoder and encoder. The layout.
- **zbitmap** 0.1.0 (MIT): a Rust port of libzbitmap's decoder, same rules.
- **ferrosys** 0.9.0 (MIT OR Apache-2.0), `src/compress/lzbitmap.rs`: a
  private decoder whose extra rules its authors record as observations of
  what Apple's decoder (libcompression, macOS 15, 26 and 27) refuses. Not
  re-verified here; there is no Mac in this loop.

"Fixtures" means every LZBITMAP stream in `tests/cryptex-ios16.5-appos.dmg`
and `tests/cryptex-macos14.6-appos.dmg`: 1,643 streams, 1,885 chunks, 19.2 MB
decoded, all written by Apple's encoder. A fixtures rule is one no reference
checks but every one of those chunks satisfies; it is also satisfied by the
19 streams in libzbitmap's test suite and the two libcompression streams in
ferrosys's tests. Such rules are the empirical part of this decoder: an
Apple encoder that behaves differently would be refused.

All numbers are little-endian. "u24" is three bytes, least significant first.

## Stream

| Offset | Size | Field |
|-------:|-----:|-------|
| 0 | 3 | `ZBM` |
| 3 | 1 | version |
| 4 | .. | chunks, then the end chunk |

| Rule | Source |
|------|--------|
| Version 9 (any chunks) or 8 (same); 12 or 13 (stored chunks only). Anything else is not a stream. | libzbitmap takes only 9, which all fixtures carry; ferrosys observed the others. |
| The stream ends at the end chunk, and the input must end there too (`decode_into`, `decode_to_vec`). | All three readers stop at the end chunk and ignore what follows; refusing it is this crate's. `stream_len` reports where the stream ends for containers that leave slack. |

Every decmpfs block in the fixtures has 33 to 614 bytes of slack after its
end chunk, zeros or stale bytes, inside the extent the resource-fork offset
table gives it. A decmpfs reader must trim with `stream_len`.

## Chunks

Every chunk opens with:

| Offset | Size | Field |
|-------:|-----:|-------|
| 0 | 3 | u24 length, these six bytes included |
| 3 | 3 | u24 decoded length |

| Kind | Condition |
|------|-----------|
| end | decoded length 0 |
| stored | length = decoded length + 6; the bytes follow as they are |
| compressed | length < decoded length + 6 |

| Rule | Source |
|------|--------|
| The end chunk is exactly 6 bytes. | ferrosys; libzbitmap ends at any chunk decoding to 0. |
| A chunk decodes to at most 32,768 bytes. | libzbitmap `ZBM_MAX_DECMP_CHUNK_SIZE`, all readers |
| A chunk longer than decoded length + 6 is refused. | ferrosys; libzbitmap would try it as compressed. |
| A compressed chunk is at least 15 + 17 bytes. | ferrosys; libzbitmap checks 15 and 17 separately. |
| A compressed chunk in a version 12 or 13 stream is refused. | ferrosys |
| Each chunk's output follows the last; copies may reach into earlier chunks of the same stream. | libzbitmap (`prewritten`) |

## Compressed chunk

| Offset | Size | Field |
|-------:|-----:|-------|
| 0 | 6 | chunk header |
| 6 | 3 | u24 end of literals |
| 9 | 3 | u24 end of distances |
| 12 | 3 | u24 start of selectors (end of masks) |
| 15 | .. | literals, distances, masks, selectors |
| length − 17 | 15 | table: twelve 10-bit entries |
| length − 2 | 2 | unused |

Offsets count from the chunk's first byte.

| Rule | Source |
|------|--------|
| 15 ≤ literals' end ≤ distances' end ≤ selectors' start < table. | ferrosys; libzbitmap requires only each offset < length. |
| Masks end where selectors start. | Fixtures. ferrosys lets masks run on through the selector bytes. |
| Selectors end at the table. | Fixtures. ferrosys lets them run on into it. |
| At most 2,048 selector bytes: one nibble per step of a full chunk. | ferrosys |
| The table's last two bytes are zero. | Fixtures; libzbitmap's encoder writes zeros. No reader checks. |
| No table entry has a distance width of 3, used or not. | libzbitmap `zbm_read_bitmaps`, ferrosys |

### Table

Entry `i` is bits `10i .. 10i+9` of the first 15 bytes read as a
little-endian integer: the low eight bits are a mask, the high two a
distance width (bytes). Entries are selectors 3 to 14.

### Steps

The chunk is produced eight bytes at a time; each eight is a *step*. A step
reads a selector nibble (low half of a byte first):

- **0, 1, 2**: the mask is the next byte of the mask area, and the width is
  the selector.
- **3 to 14**: the mask and width of table entry `selector − 3`.
- **15**: never a selector. After a selector, a 15 makes it repeat:
  4, plus every following nibble up to and including the first that is not
  15. (libzbitmap `zbm_read_repetition_count`)

A width above zero reads that many bytes from the distance area as the new
distance (little-endian); zero keeps the distance. Each compressed chunk
starts at distance 8. Bit `i` of the mask, lowest first, makes byte `i` of the
step the next literal when set, and the byte `distance` back when clear. The
last step may be shorter than eight; mask bits past the chunk's end are
ignored.

| Rule | Source |
|------|--------|
| Selector 15 where a step's selector belongs is refused. | libzbitmap `zbm_apply_bitmap_number`, ferrosys |
| A distance of 0 is refused, even for a step that copies nothing. | libzbitmap `zbm_apply_bitmap` |
| A copy reaches back at least 8 bytes. | ferrosys: Apple's decoder answers shorter copies with stale buffer bytes. libzbitmap copies byte by byte, overlapping. |
| A copy reaches no further back than the stream's first output byte. | libzbitmap, ferrosys |
| Literals, distances, masks and selectors running out are refused. | libzbitmap bounds only by the chunk's end; here by each area's end. |

### Padding

Apple's encoder writes each chunk's steps in groups of eight. The steps past
the chunk's end that complete the last group are still written, as selectors
and, for selectors 0 to 2, mask bytes; they produce nothing. They appear
either as a repeat count that runs past the end ("Apple's encoder writes
counts up to seven past it", ferrosys) or as selectors of their own after the
last step. libzbitmap's encoder writes none, so a chunk may also end at its
last step.

libzbitmap reads no count at the chunk's last step and ferrosys reads nothing
past the end, so neither notices padding, and the output is the same. This
decoder reads it, to account for every selector:

| Rule | Source |
|------|--------|
| A 15 after the last step's selector is a count. | Fixtures. libzbitmap does not read it. |
| Steps total either exactly the steps needed or the next multiple of eight. | Fixtures: all 1,885 chunks, the libzbitmap suite, and ferrosys's libcompression stream of 145 bytes (19 steps, written as 24). |
| A padding step has mask 0 and width 0. | Fixtures |
| After padding, the high half of a half-used last selector byte is zero, and nothing else is left. | Fixtures; libzbitmap's encoder leaves it zero. |

### Unused data

| Rule | Source |
|------|--------|
| Every literal is used. | ferrosys (`lzbitmap.rs:278`) |
| Every distance byte is used. | ferrosys (`lzbitmap.rs:281`) |
| Every mask byte is used, padding counted. | Fixtures |
| Every selector byte is used, padding counted. | Fixtures |

## What callers frame

This crate decodes one stream. The framing around it belongs to the caller:

- **decmpfs type 14**: the resource fork opens with `n + 1` u32 offsets, `n`
  the file size divided by 65,536 rounded up; block `k` spans
  `offsets[k]..offsets[k + 1]` and decodes to 64 KiB, the last block to the
  rest. Every block in the fixtures matches, with `offsets[0] = 4(n + 1)` and
  `offsets[n]` the fork's length.
- **decmpfs type 13**: the stream follows the 16-byte attribute header. The
  fixtures hold no type 13 files, so this rests on zbitmap's `decmpfs.rs`
  (after linux-apfs-rw) alone.
- **Stored blocks**: in both, a block whose first byte is `Z` is a stream; one
  whose first byte has a low nibble of `0xF` holds the bytes after it as they
  are. The fixtures hold none; zbitmap and linux-apfs-rw are the source.
- **Compression framework / Apple Archive**: ferrosys's libcompression
  samples are one stream per `compression_encode_buffer` call. No
  multi-stream framing for `compression_stream` or Apple Archive is
  documented, so none is implemented; their callers split streams.
