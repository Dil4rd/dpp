//! Decoding LZBITMAP streams.
//!
//! One call decodes one *stream*: the signature `ZBM` plus a version byte,
//! then chunks of at most 32 KiB decoded each, then an empty end chunk. That
//! is the unit Apple's `compression_encode_buffer` produces and the unit a
//! decmpfs block holds. Splitting a file into streams is the container's job;
//! see the crate documentation.
//!
//! # Sources
//!
//! The layout is the one [libzbitmap] decodes (MIT, Copyright (c) 2022
//! Corellium LLC, Ernesto A. Fernández), which [zbitmap] 0.1.0 ports to Rust
//! (MIT, Copyright (c) 2026 Valentino Grande). The stricter rules come from
//! the decoder private to [ferrosys] 0.9.0 (MIT OR Apache-2.0, Copyright (c)
//! 2026 The ferrosys Authors), which records them as observations of what
//! Apple's own decoder refuses. Rules found in neither are properties of
//! every stream Apple's encoder wrote into the workspace's two cryptex
//! fixtures (1,643 streams, 1,885 chunks), and say so. Each rule names its
//! source beside the check.
//!
//! [libzbitmap]: https://github.com/eafer/libzbitmap
//! [zbitmap]: https://crates.io/crates/zbitmap
//! [ferrosys]: https://crates.io/crates/ferrosys

use alloc::vec::Vec;

use crate::Error;

/// The first three bytes of every stream.
const SIGNATURE: &[u8; 3] = b"ZBM";

/// The signature and its version byte.
const SIGNATURE_LEN: usize = 4;

/// Every chunk's header: its length, header included, then its decoded
/// length, each a 24-bit little-endian number.
const CHUNK_HEADER: usize = 6;

/// A compressed chunk's header: the chunk header and three area offsets.
const COMPRESSED_HEADER: usize = 15;

/// The table at the end of a compressed chunk: twelve 10-bit entries in
/// 15 bytes, then two bytes no decoder reads.
const TABLE_LEN: usize = 17;

/// Bytes of the table that hold its twelve entries.
const TABLE_ENTRY_BYTES: usize = 15;

/// Entries in the table, which selectors 3 to 14 name.
const TABLE_ENTRIES: usize = 12;

/// The first selector that names a table entry. Selectors below it take
/// their mask from the mask area.
const FIRST_TABLE_SELECTOR: u8 = 3;

/// The selector that, after a step's own, makes it repeat.
const REPEAT: u8 = 15;

/// The fewest times a counted step runs.
const REPEAT_BASE: usize = 4;

/// The most one chunk decodes to.
const MAX_CHUNK_DECODED: usize = 0x8000;

/// The bytes one step produces.
const STEP: usize = 8;

/// Apple's encoder writes each chunk's steps in groups of this many.
const STEP_GROUP: usize = 8;

/// The most selector bytes a chunk can use: one nibble per step of a full
/// chunk.
const MAX_SELECTOR_BYTES: usize = MAX_CHUNK_DECODED / STEP / 2;

/// What each [`Error::Corrupt`] says. Kept together so the unit tests can
/// name the rule they expect without repeating its wording.
pub(crate) mod reason {
    pub(crate) const END_CHUNK_LENGTH: &str = "end chunk is not exactly 6 bytes";
    pub(crate) const CHUNK_TOO_LARGE: &str = "chunk decodes to more than 32 KiB";
    pub(crate) const LONGER_THAN_STORED: &str =
        "chunk is longer than its decoded bytes stored as they are";
    pub(crate) const COMPRESSED_IN_RAW_STREAM: &str =
        "compressed chunk in a stream whose version admits only stored chunks";
    pub(crate) const COMPRESSED_TOO_SHORT: &str =
        "compressed chunk is shorter than its header and table";
    pub(crate) const AREAS_OUT_OF_ORDER: &str =
        "areas are not literals, distances, masks, selectors, table in that order";
    pub(crate) const TOO_MANY_SELECTOR_BYTES: &str =
        "selector area is larger than a full chunk can use";
    pub(crate) const TABLE_WIDTH: &str = "table entry reads three distance bytes";
    pub(crate) const TABLE_PADDING: &str = "table's last two bytes are not zero";
    pub(crate) const SELECTORS_EXHAUSTED: &str = "selectors run out before the chunk is decoded";
    pub(crate) const SELECTOR_15: &str = "selector 15 names no step";
    pub(crate) const MASKS_EXHAUSTED: &str = "masks run out before the chunk is decoded";
    pub(crate) const DISTANCES_EXHAUSTED: &str = "distances run out before the chunk is decoded";
    pub(crate) const LITERALS_EXHAUSTED: &str = "literals run out before the chunk is decoded";
    pub(crate) const ZERO_DISTANCE: &str = "distance of zero";
    pub(crate) const SHORT_DISTANCE: &str = "copy from fewer than 8 bytes back";
    pub(crate) const DISTANCE_BEFORE_START: &str = "copy from before the start of the output";
    pub(crate) const PADDING_STEP: &str = "step past the chunk's end has a literal or a distance";
    pub(crate) const PADDING_COUNT: &str =
        "steps past the chunk's end do not complete a group of eight";
    pub(crate) const LITERALS_LEFT: &str = "literals are not all used";
    pub(crate) const DISTANCES_LEFT: &str = "distances are not all used";
    pub(crate) const MASKS_LEFT: &str = "masks are not all used";
    pub(crate) const SELECTORS_LEFT: &str = "selector bytes are not all used";
    pub(crate) const SELECTOR_PADDING: &str = "unused last selector nibble is not zero";
}

/// Decodes one LZBITMAP stream into `dst`, which must be exactly the decoded
/// length.
///
/// `src` must be exactly one stream: bytes after its end chunk are an error.
/// Containers that leave slack after a stream, as decmpfs does, trim it with
/// [`stream_len`] first.
///
/// Returns the bytes written, which on success is always `dst.len()`. A
/// stream that would produce more fails with [`Error::OutputTooLong`] as soon
/// as a chunk header says so, before that chunk is decoded; one that produces
/// fewer fails with [`Error::OutputTooShort`]. On any error the contents of
/// `dst` are unspecified.
///
/// ```
/// // "hello" in one stored chunk, then the end chunk.
/// let src = b"ZBM\x09\x0b\x00\x00\x05\x00\x00hello\x06\x00\x00\x00\x00\x00";
/// let mut out = [0u8; 5];
/// assert_eq!(apple_lzbitmap::decode::decode_into(src, &mut out), Ok(5));
/// assert_eq!(&out, b"hello");
/// ```
pub fn decode_into(src: &[u8], dst: &mut [u8]) -> Result<usize, Error> {
    let expected = dst.len();
    let actual = decode_stream(src, &mut SliceSink(dst))?;
    if actual != expected {
        return Err(Error::OutputTooShort { expected, actual });
    }
    Ok(actual)
}

/// Decodes one LZBITMAP stream into a new vector of at most `limit` bytes.
///
/// For callers that do not know the decoded length. The vector grows one
/// chunk at a time, by at most 32 KiB and never past `limit`, so a header's
/// claims cannot drive an allocation the input does not back. A stream that
/// would decode past `limit` fails with [`Error::OutputTooLong`]. As with
/// [`decode_into`], `src` must be exactly one stream.
///
/// ```
/// let src = b"ZBM\x09\x0b\x00\x00\x05\x00\x00hello\x06\x00\x00\x00\x00\x00";
/// assert_eq!(apple_lzbitmap::decode::decode_to_vec(src, 1 << 20).unwrap(), b"hello");
/// assert!(apple_lzbitmap::decode::decode_to_vec(src, 4).is_err());
/// ```
pub fn decode_to_vec(src: &[u8], limit: usize) -> Result<Vec<u8>, Error> {
    let mut sink = VecSink {
        buf: Vec::new(),
        limit,
    };
    decode_stream(src, &mut sink)?;
    Ok(sink.buf)
}

/// The length of the stream at the start of `src`, through its end chunk.
///
/// Walks the chunk headers only, applying the same header rules as
/// [`decode_into`]; chunk contents are checked when decoding. Bytes after the
/// end chunk are ignored, so a container that stores a stream followed by
/// slack can find where the stream stops:
///
/// ```
/// let mut block = b"ZBM\x09\x0b\x00\x00\x05\x00\x00hello\x06\x00\x00\x00\x00\x00".to_vec();
/// block.extend_from_slice(&[0xAA; 7]); // slack after the stream
/// let n = apple_lzbitmap::decode::stream_len(&block)?;
/// assert_eq!(n, block.len() - 7);
/// let mut out = [0u8; 5];
/// apple_lzbitmap::decode_into(&block[..n], &mut out)?;
/// # Ok::<(), apple_lzbitmap::Error>(())
/// ```
///
/// Apple's decmpfs writer leaves such slack: every one of the 1,643
/// resource-fork blocks in the workspace's cryptex fixtures runs on 33 to
/// 614 bytes past its stream's end chunk, holding zeros or stale bytes.
pub fn stream_len(src: &[u8]) -> Result<usize, Error> {
    let raw_only = signature(src)?;
    let mut at = SIGNATURE_LEN;
    loop {
        match chunk_at(src, at, raw_only)? {
            Chunk::End => return Ok(at + CHUNK_HEADER),
            Chunk::Stored { bytes, .. } | Chunk::Compressed { bytes, .. } => at += bytes.len(),
        }
    }
}

/// Where decoded chunks go. `grow` hands back the whole output so far,
/// extended to `end` bytes, so back-references can reach earlier chunks.
trait Sink {
    fn grow(&mut self, end: usize) -> Result<&mut [u8], Error>;
}

struct SliceSink<'a>(&'a mut [u8]);

impl Sink for SliceSink<'_> {
    fn grow(&mut self, end: usize) -> Result<&mut [u8], Error> {
        let limit = self.0.len();
        self.0.get_mut(..end).ok_or(Error::OutputTooLong { limit })
    }
}

struct VecSink {
    buf: Vec<u8>,
    limit: usize,
}

impl Sink for VecSink {
    fn grow(&mut self, end: usize) -> Result<&mut [u8], Error> {
        if end > self.limit {
            return Err(Error::OutputTooLong { limit: self.limit });
        }
        // `end` is at most 32 KiB past what earlier chunks produced.
        self.buf.resize(end, 0);
        Ok(&mut self.buf)
    }
}

/// A 24-bit little-endian number.
fn u24(bytes: [u8; 3]) -> usize {
    usize::from(bytes[0]) | usize::from(bytes[1]) << 8 | usize::from(bytes[2]) << 16
}

/// Checks the signature and returns whether the stream may hold only stored
/// chunks.
fn signature(src: &[u8]) -> Result<bool, Error> {
    // The version byte. libzbitmap and zbitmap take only 9, which is what
    // Apple's encoder writes and all 1,643 fixture streams carry. ferrosys
    // observed Apple's decoder also taking 8 (same meaning) and 12 or 13
    // (stored chunks only); followed here so as not to refuse what Apple's
    // own decoder reads. Not verified by us.
    match src.get(..SIGNATURE_LEN) {
        Some(&[s0, s1, s2, version]) if [s0, s1, s2] == *SIGNATURE => match version {
            0x08 | 0x09 => Ok(false),
            0x0C | 0x0D => Ok(true),
            _ => Err(Error::BadSignature),
        },
        _ => Err(Error::BadSignature),
    }
}

/// One chunk, its header checked.
enum Chunk<'a> {
    End,
    Stored { bytes: &'a [u8], decoded: usize },
    Compressed { bytes: &'a [u8], decoded: usize },
}

/// Reads and checks the header of the chunk at `at`.
fn chunk_at(src: &[u8], at: usize, raw_only: bool) -> Result<Chunk<'_>, Error> {
    let rest = src.get(at..).ok_or(Error::Truncated)?;
    let Some(&[l0, l1, l2, d0, d1, d2]) = rest.get(..CHUNK_HEADER) else {
        return Err(Error::Truncated);
    };
    let length = u24([l0, l1, l2]);
    let decoded = u24([d0, d1, d2]);
    let corrupt = |reason| Error::Corrupt {
        chunk_offset: at,
        reason,
    };

    if decoded == 0 {
        // The end chunk. libzbitmap and zbitmap end the stream at any chunk
        // that decodes to nothing, whatever its length; ferrosys requires the
        // six bytes, as does every end chunk in the fixtures.
        if length != CHUNK_HEADER {
            return Err(corrupt(reason::END_CHUNK_LENGTH));
        }
        return Ok(Chunk::End);
    }
    // libzbitmap `ZBM_MAX_DECMP_CHUNK_SIZE`; all three references.
    if decoded > MAX_CHUNK_DECODED {
        return Err(corrupt(reason::CHUNK_TOO_LARGE));
    }
    // ferrosys: a chunk longer than its bytes stored as they are is refused.
    // libzbitmap would try to decode it as compressed.
    if length > decoded + CHUNK_HEADER {
        return Err(corrupt(reason::LONGER_THAN_STORED));
    }
    let bytes = rest.get(..length).ok_or(Error::Truncated)?;
    if length == decoded + CHUNK_HEADER {
        // libzbitmap `zbm_chunk_is_uncompressed`: stored as is.
        return Ok(Chunk::Stored { bytes, decoded });
    }
    if raw_only {
        return Err(corrupt(reason::COMPRESSED_IN_RAW_STREAM));
    }
    // libzbitmap checks the header (15) and table (17) separately; ferrosys
    // requires room for both, which also keeps every chunk at least 32 bytes
    // long, so the walk always advances.
    if length < COMPRESSED_HEADER + TABLE_LEN {
        return Err(corrupt(reason::COMPRESSED_TOO_SHORT));
    }
    Ok(Chunk::Compressed { bytes, decoded })
}

fn decode_stream(src: &[u8], sink: &mut impl Sink) -> Result<usize, Error> {
    let raw_only = signature(src)?;
    let mut at = SIGNATURE_LEN;
    let mut produced = 0usize;
    loop {
        let (bytes, decoded, stored) = match chunk_at(src, at, raw_only)? {
            Chunk::End => {
                // libzbitmap, zbitmap and ferrosys all stop reading here and
                // ignore what follows. Here the input must be exactly the
                // stream; `stream_len` serves containers that leave slack.
                let after = at + CHUNK_HEADER;
                if after != src.len() {
                    return Err(Error::TrailingData { offset: after });
                }
                return Ok(produced);
            }
            Chunk::Stored { bytes, decoded } => (bytes, decoded, true),
            Chunk::Compressed { bytes, decoded } => (bytes, decoded, false),
        };
        // `produced` never exceeds the sink's limit, itself a `usize`, and
        // `decoded` is at most 32 KiB; overflow means the limit is crossed.
        let end = produced
            .checked_add(decoded)
            .ok_or(Error::OutputTooLong { limit: usize::MAX })?;
        let out = sink.grow(end)?;
        let corrupt = |reason| Error::Corrupt {
            chunk_offset: at,
            reason,
        };
        if stored {
            let (Some(to), Some(from)) = (out.get_mut(produced..end), bytes.get(CHUNK_HEADER..))
            else {
                return Err(corrupt(reason::COMPRESSED_TOO_SHORT));
            };
            to.copy_from_slice(from);
        } else {
            compressed(bytes, out, produced).map_err(corrupt)?;
        }
        produced = end;
        // `bytes` is a slice of `src` starting at `at`, so this stays in range.
        at += bytes.len();
    }
}

/// The areas of a compressed chunk still to be read.
struct Areas<'a> {
    literals: &'a [u8],
    distances: &'a [u8],
    masks: &'a [u8],
    selectors: Nibbles<'a>,
    table: [(u8, usize); TABLE_ENTRIES],
}

impl Areas<'_> {
    /// The mask and distance width a step with `selector` uses, taking the
    /// mask from the mask area for selectors 0-2 (libzbitmap
    /// `zbm_apply_bitmap_number`).
    fn step(&mut self, selector: u8) -> Result<(u8, usize), &'static str> {
        if selector < FIRST_TABLE_SELECTOR {
            let (&mask, rest) = self.masks.split_first().ok_or(reason::MASKS_EXHAUSTED)?;
            self.masks = rest;
            Ok((mask, usize::from(selector)))
        } else {
            self.table
                .get(usize::from(selector - FIRST_TABLE_SELECTOR))
                .copied()
                .ok_or(reason::SELECTOR_15)
        }
    }

    /// The next selector and how many steps it runs for.
    fn run(&mut self) -> Result<(u8, usize), &'static str> {
        let selector = self.selectors.next()?;
        // libzbitmap and ferrosys: no step is named 15. A 15 is only ever a
        // repeat marker, so one where a step's selector belongs is refused
        // rather than skipped.
        if selector == REPEAT {
            return Err(reason::SELECTOR_15);
        }
        Ok((selector, self.selectors.count()?))
    }
}

/// Decodes the compressed chunk `chunk` into `out[start..]`. The bytes before
/// `start` are the earlier chunks' output, which copies may reach into.
fn compressed(chunk: &[u8], out: &mut [u8], start: usize) -> Result<(), &'static str> {
    let header = |at: usize| match chunk.get(at..at + 3) {
        Some(&[a, b, c]) => Ok(u24([a, b, c])),
        _ => Err(reason::COMPRESSED_TOO_SHORT),
    };
    let literals_end = header(6)?;
    let distances_end = header(9)?;
    let selectors_at = header(12)?;
    let table_at = chunk
        .len()
        .checked_sub(TABLE_LEN)
        .ok_or(reason::COMPRESSED_TOO_SHORT)?;

    // The areas tile the chunk in order: literals from byte 15, distances,
    // masks, selectors, then the table (ferrosys). libzbitmap only requires
    // each offset to lie inside the chunk. Masks end where the selectors
    // start, which ferrosys does not require (it lets masks run on through
    // the selector bytes); every fixture chunk has it.
    if !(COMPRESSED_HEADER <= literals_end
        && literals_end <= distances_end
        && distances_end <= selectors_at
        && selectors_at < table_at)
    {
        return Err(reason::AREAS_OUT_OF_ORDER);
    }
    // ferrosys: one nibble per step of a full chunk at most.
    if table_at - selectors_at > MAX_SELECTOR_BYTES {
        return Err(reason::TOO_MANY_SELECTOR_BYTES);
    }
    let area = |from: usize, to: usize| chunk.get(from..to).ok_or(reason::AREAS_OUT_OF_ORDER);
    let mut areas = Areas {
        literals: area(COMPRESSED_HEADER, literals_end)?,
        distances: area(literals_end, distances_end)?,
        masks: area(distances_end, selectors_at)?,
        // Selectors end at the table. ferrosys lets them run on into it, as
        // it observed Apple's decoder doing; every fixture chunk stops short.
        selectors: Nibbles {
            bytes: area(selectors_at, table_at)?,
            at: 0,
        },
        table: table(area(table_at, chunk.len())?)?,
    };

    let end = out.len();
    let mut at = start;
    // libzbitmap `zbm_handle_compressed_chunk`: every compressed chunk starts
    // at a distance of 8, whatever the chunk before it used.
    let mut distance = STEP;
    let mut steps = 0usize;
    while at < end {
        let (selector, repeats) = areas.run()?;
        for _ in 0..repeats {
            let (mask, width) = areas.step(selector)?;
            steps += 1;
            if at == end {
                // A count that runs past the chunk's end: padding, below.
                padding_step(mask, width)?;
                continue;
            }
            if width > 0 {
                let (bytes, rest) = areas
                    .distances
                    .split_at_checked(width)
                    .ok_or(reason::DISTANCES_EXHAUSTED)?;
                areas.distances = rest;
                distance = bytes
                    .iter()
                    .rev()
                    .fold(0, |sum, &b| sum << 8 | usize::from(b));
                // libzbitmap `zbm_apply_bitmap`: a zero period is refused even
                // for a step that copies nothing.
                if distance == 0 {
                    return Err(reason::ZERO_DISTANCE);
                }
            }

            let n = (end - at).min(STEP);
            // Bit i of the mask, lowest first, is byte i of the step: set for
            // the next literal, clear for a copy from `distance` back. Bits
            // past the chunk's end are ignored (libzbitmap, ferrosys).
            let live = 0xFFu8 >> (STEP - n);
            let literal_bits = mask & live;
            let (head, tail) = out.split_at_mut(at);
            let step = tail.get_mut(..n).ok_or(reason::SELECTORS_EXHAUSTED)?;
            if literal_bits != live {
                // ferrosys: a copy reaches back at least 8 bytes, so it never
                // reads bytes its own step writes (Apple's decoder returns
                // stale buffer contents there), and no further than the start
                // of the stream's output (also libzbitmap).
                if distance < STEP {
                    return Err(reason::SHORT_DISTANCE);
                }
                let from = at
                    .checked_sub(distance)
                    .ok_or(reason::DISTANCE_BEFORE_START)?;
                // `distance >= 8 >= n`, so the source ends at or before `at`.
                let source = head
                    .get(from..from + n)
                    .ok_or(reason::DISTANCE_BEFORE_START)?;
                step.copy_from_slice(source);
            }
            if literal_bits != 0 {
                let count = literal_bits.count_ones() as usize;
                let (taken, rest) = areas
                    .literals
                    .split_at_checked(count)
                    .ok_or(reason::LITERALS_EXHAUSTED)?;
                areas.literals = rest;
                if count == n {
                    step.copy_from_slice(taken);
                } else {
                    let mut taken = taken.iter();
                    for (i, byte) in step.iter_mut().enumerate() {
                        if literal_bits >> i & 1 == 1
                            && let Some(&literal) = taken.next()
                        {
                            *byte = literal;
                        }
                    }
                }
            }
            at += n;
        }
    }

    // Padding. Apple's encoder writes each chunk's steps in groups of eight:
    // the steps past the chunk's end that complete the last group are still
    // written, as selectors (and masks, for selectors 0-2), but produce
    // nothing. This holds for all 1,885 fixture chunks and for the
    // libcompression stream in ferrosys's tests (145 bytes: 19 steps, written
    // as 24). libzbitmap's encoder writes no padding, so a chunk may also end
    // exactly at its last step. Either way nothing else may follow.
    //
    // libzbitmap stops reading counts at the last step ("Don't confuse the
    // trailing bitmaps with a repetition count") and ferrosys reads nothing
    // past the end, so neither sees padding; the output is the same.
    let real_steps = (end - start).div_ceil(STEP);
    let grouped = real_steps.next_multiple_of(STEP_GROUP);
    while steps < grouped && !areas.selectors.only_padding_left(areas.masks.is_empty()) {
        let (selector, repeats) = areas.run()?;
        for _ in 0..repeats {
            let (mask, width) = areas.step(selector)?;
            padding_step(mask, width)?;
            steps += 1;
        }
    }
    if steps != real_steps && steps != grouped {
        return Err(reason::PADDING_COUNT);
    }

    // Every area is used to its last byte. Literals and distances: ferrosys
    // (lzbitmap.rs:278-283), which observed Apple's decoder refusing
    // leftovers. Masks and selectors, once padding is counted: stricter than
    // any reference, and true of every fixture chunk.
    if !areas.literals.is_empty() {
        return Err(reason::LITERALS_LEFT);
    }
    if !areas.distances.is_empty() {
        return Err(reason::DISTANCES_LEFT);
    }
    if !areas.masks.is_empty() {
        return Err(reason::MASKS_LEFT);
    }
    areas.selectors.finish()
}

/// A step past the chunk's end copies everything and reads no distance:
/// its mask is zero and its width is zero, as in every fixture chunk. It
/// produces nothing either way, so anything else is not Apple's padding.
fn padding_step(mask: u8, width: usize) -> Result<(), &'static str> {
    if mask != 0 || width != 0 {
        return Err(reason::PADDING_STEP);
    }
    Ok(())
}

/// The table at a chunk's end: each entry's mask and its count of distance
/// bytes, packed as ten bits from the lowest bit of the first byte up
/// (libzbitmap `zbm_read_bitmaps`).
fn table(bytes: &[u8]) -> Result<[(u8, usize); TABLE_ENTRIES], &'static str> {
    let (entries, padding) = bytes
        .split_at_checked(TABLE_ENTRY_BYTES)
        .ok_or(reason::COMPRESSED_TOO_SHORT)?;
    // The last two bytes hold no entry. libzbitmap's encoder zeroes them, as
    // does every fixture chunk; no decoder reads them.
    if padding.iter().any(|&b| b != 0) {
        return Err(reason::TABLE_PADDING);
    }
    let mut word = [0u8; 16];
    for (w, &b) in word.iter_mut().zip(entries) {
        *w = b;
    }
    let bits = u128::from_le_bytes(word);
    let mut table = [(0u8, 0usize); TABLE_ENTRIES];
    for (i, entry) in table.iter_mut().enumerate() {
        let field = (bits >> (10 * i)) as u16 & 0x3FF;
        let width = usize::from(field >> 8);
        // libzbitmap and ferrosys: a byte count of 3 is refused, whether or
        // not any step names the entry.
        if width > 2 {
            return Err(reason::TABLE_WIDTH);
        }
        *entry = (field as u8, width);
    }
    Ok(table)
}

/// The selector area: four bits each, a byte's low half first.
struct Nibbles<'a> {
    bytes: &'a [u8],
    /// Index of the next nibble, two to a byte.
    at: usize,
}

impl Nibbles<'_> {
    fn peek(&self) -> Option<u8> {
        let byte = self.bytes.get(self.at / 2)?;
        Some(if self.at.is_multiple_of(2) {
            byte & 0x0F
        } else {
            byte >> 4
        })
    }

    fn next(&mut self) -> Result<u8, &'static str> {
        let nibble = self.peek().ok_or(reason::SELECTORS_EXHAUSTED)?;
        self.at += 1;
        Ok(nibble)
    }

    /// How many times the step whose selector was just read runs: once, or,
    /// after a 15, four plus every nibble up to and including the first that
    /// is not 15 (libzbitmap `zbm_read_repetition_count`).
    ///
    /// libzbitmap reads no count at the chunk's last step. Here a 15 there is
    /// still a count, because Apple's padding (see `compressed`) puts the
    /// last step's count after it; a 15 can never be a selector anyway.
    fn count(&mut self) -> Result<usize, &'static str> {
        if self.peek() != Some(REPEAT) {
            return Ok(1);
        }
        self.at += 1;
        let mut total = REPEAT_BASE;
        loop {
            let more = self.next()?;
            // At most 4,096 nibbles, so this cannot overflow; checked anyway.
            total = total
                .checked_add(usize::from(more))
                .ok_or(reason::SELECTORS_EXHAUSTED)?;
            if more != REPEAT {
                return Ok(total);
            }
        }
    }

    /// Whether all that is left is nothing, or the zero high half of the
    /// last byte. That half is a selector 0 instead if a mask remains for it.
    fn only_padding_left(&self, masks_empty: bool) -> bool {
        let left = self.bytes.len() * 2 - self.at;
        left == 0 || (left == 1 && masks_empty && self.peek() == Some(0))
    }

    /// Checks the selector area was used to its end: no byte left unread, and
    /// a half-used last byte's high nibble zero, as libzbitmap's encoder
    /// writes it and as every fixture chunk has it.
    fn finish(&self) -> Result<(), &'static str> {
        if self.at.div_ceil(2) != self.bytes.len() {
            return Err(reason::SELECTORS_LEFT);
        }
        if !self.at.is_multiple_of(2) && self.peek() != Some(0) {
            return Err(reason::SELECTOR_PADDING);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
