//! One test per rule, on streams written out from `docs/FORMATS.md`.
//!
//! The builders here spell the layout with literal numbers — a 15-byte
//! compressed header, a 17-byte table, selectors low nibble first — rather
//! than the decoder's constants, so a wrong constant there cannot make a test
//! agree with it. The first test pins the builders to a stream written out
//! byte by byte.

use std::vec;
use std::vec::Vec;

use super::reason::*;
use super::*;

const END: [u8; 6] = [6, 0, 0, 0, 0, 0];
const LIT8: (u8, u8) = (0xFF, 0);
const COPY8: (u8, u8) = (0x00, 0);

fn u24le(n: usize) -> [u8; 3] {
    [n as u8, (n >> 8) as u8, (n >> 16) as u8]
}

/// Selectors packed two to a byte, the low half first.
fn nibbles(selectors: &[u8]) -> Vec<u8> {
    selectors
        .chunks(2)
        .map(|pair| pair[0] | pair.get(1).map_or(0, |hi| hi << 4))
        .collect()
}

/// A 17-byte table: up to twelve (mask, distance width) entries of ten bits
/// each, from the first byte's lowest bit up, then two zero bytes.
fn table_bytes(entries: &[(u8, u8)]) -> Vec<u8> {
    let mut bits = 0u128;
    for (i, &(mask, width)) in entries.iter().enumerate() {
        bits |= u128::from(u16::from(mask) | u16::from(width) << 8) << (10 * i);
    }
    let mut out = bits.to_le_bytes()[..15].to_vec();
    out.extend_from_slice(&[0, 0]);
    out
}

/// A compressed chunk, areas in order.
#[derive(Clone, Default)]
struct Chunk<'a> {
    decoded: usize,
    literals: &'a [u8],
    distances: &'a [u8],
    masks: &'a [u8],
    /// One selector per element; packed by `nibbles`.
    selectors: &'a [u8],
    /// Raw bytes appended to the selector area after the packed selectors.
    selector_extra: &'a [u8],
    table: &'a [(u8, u8)],
    /// Overrides the three offsets the areas' lengths give.
    offsets: Option<[usize; 3]>,
}

impl Chunk<'_> {
    fn bytes(&self) -> Vec<u8> {
        let o1 = 15 + self.literals.len();
        let o2 = o1 + self.distances.len();
        let o3 = o2 + self.masks.len();
        let [o1, o2, o3] = self.offsets.unwrap_or([o1, o2, o3]);
        let mut body = [self.literals, self.distances, self.masks].concat();
        body.extend(nibbles(self.selectors));
        body.extend_from_slice(self.selector_extra);
        body.extend(table_bytes(self.table));
        let length = 15 + body.len();
        [
            &u24le(length)[..],
            &u24le(self.decoded),
            &u24le(o1),
            &u24le(o2),
            &u24le(o3),
            &body,
        ]
        .concat()
    }
}

fn stored(bytes: &[u8]) -> Vec<u8> {
    [&u24le(bytes.len() + 6)[..], &u24le(bytes.len()), bytes].concat()
}

fn stream(chunks: &[Vec<u8>]) -> Vec<u8> {
    [&b"ZBM\x09"[..], &chunks.concat(), &END].concat()
}

fn decode(src: &[u8], len: usize) -> Result<Vec<u8>, Error> {
    let mut out = vec![0u8; len];
    decode_into(src, &mut out)?;
    Ok(out)
}

/// The rule a stream breaks, or a panic if it decodes or fails otherwise.
fn rule(src: &[u8], len: usize) -> &'static str {
    match decode(src, len) {
        Err(Error::Corrupt { reason, .. }) => reason,
        other => panic!("expected a corrupt chunk, got {other:?}"),
    }
}

/// "abcdefgh" eight times: a step of eight literals (table entry 0, mask
/// 0xFF), then entry 1 (mask 0x00, copy eight from eight back) counted
/// 4 + 3 = 7 times. Eight steps, so no padding.
fn run_of_8() -> Chunk<'static> {
    Chunk {
        decoded: 64,
        literals: b"abcdefgh",
        selectors: &[3, 4, 15, 3],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    }
}

/// The same 48 bytes in six steps, with nothing written past the end, as
/// libzbitmap's encoder writes it. `selectors` adds padding after the six.
fn six_steps(selectors: &'static [u8]) -> Chunk<'static> {
    Chunk {
        decoded: 48,
        literals: b"abcdefgh",
        selectors,
        table: &[LIT8, COPY8],
        ..Chunk::default()
    }
}

fn ab64() -> Vec<u8> {
    b"abcdefgh".repeat(8)
}

#[test]
fn a_stream_written_out_by_hand_decodes() {
    #[rustfmt::skip]
    let src = [
        b'Z', b'B', b'M', 0x09,
        // chunk: 42 bytes, decodes to 64; literals end at 23, distances at 23,
        // masks at 23, where the selectors start.
        42, 0, 0, 64, 0, 0, 23, 0, 0, 23, 0, 0, 23, 0, 0,
        b'a', b'b', b'c', b'd', b'e', b'f', b'g', b'h',
        // selectors 3, 4, 15, 3
        0x43, 0x3F,
        // table: entry 0 = mask 0xFF, width 0; entry 1 = mask 0x00, width 0
        0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        // end chunk
        6, 0, 0, 0, 0, 0,
    ];
    assert_eq!(stream(&[run_of_8().bytes()]), src);
    assert_eq!(decode(&src, 64).unwrap(), ab64());
    assert_eq!(stream_len(&src), Ok(src.len()));
}

#[test]
fn the_empty_stream_decodes_to_nothing() {
    assert_eq!(decode(b"ZBM\x09\x06\x00\x00\x00\x00\x00", 0).unwrap(), b"");
}

#[test]
fn stored_chunks_decode_as_they_are_and_chain() {
    let src = stream(&[stored(b"hello "), stored(b"world")]);
    assert_eq!(decode(&src, 11).unwrap(), b"hello world");
}

// ---- signature ------------------------------------------------------------

#[test]
fn the_signature_is_zbm_and_a_known_version() {
    let good = stream(&[stored(b"hi")]);
    let with = |version: u8| [&good[..3], &[version], &good[4..]].concat();
    // libzbitmap: 9. ferrosys: also 8, and 12 or 13 for stored chunks only.
    for version in [0x08, 0x09, 0x0C, 0x0D] {
        assert_eq!(decode(&with(version), 2).unwrap(), b"hi", "{version}");
    }
    for version in [0x00, 0x07, 0x0A, 0x0B, 0x0E, 0xFF] {
        assert_eq!(decode(&with(version), 2), Err(Error::BadSignature));
    }
    let mut other = good.clone();
    other[2] = b'X';
    assert_eq!(decode(&other, 2), Err(Error::BadSignature));
    assert_eq!(decode(b"ZBM", 0), Err(Error::BadSignature));
    assert_eq!(decode(b"", 0), Err(Error::BadSignature));
}

#[test]
fn versions_12_and_13_admit_only_stored_chunks() {
    let mut src = stream(&[run_of_8().bytes()]);
    src[3] = 0x0D;
    assert_eq!(rule(&src, 64), COMPRESSED_IN_RAW_STREAM);
}

// ---- chunk headers --------------------------------------------------------

#[test]
fn a_stream_without_its_end_chunk_is_truncated() {
    let src = stream(&[stored(b"hello")]);
    assert_eq!(decode(&src[..src.len() - 6], 5), Err(Error::Truncated));
    assert_eq!(decode(&src[..src.len() - 1], 5), Err(Error::Truncated));
    // A chunk running past the input.
    assert_eq!(decode(&src[..9], 5), Err(Error::Truncated));
    assert_eq!(stream_len(&src[..9]), Err(Error::Truncated));
}

#[test]
fn bytes_after_the_end_chunk_are_refused_but_stream_len_finds_the_end() {
    let src = stream(&[stored(b"hello")]);
    let mut slack = src.clone();
    slack.extend_from_slice(&[0, 0, 0]);
    assert_eq!(
        decode(&slack, 5),
        Err(Error::TrailingData { offset: src.len() })
    );
    assert_eq!(stream_len(&slack), Ok(src.len()));
}

#[test]
fn the_end_chunk_is_exactly_six_bytes() {
    // libzbitmap would end the stream at a 7-byte chunk that decodes to 0.
    let src = [&b"ZBM\x09"[..], &stored(b"hi"), &[7, 0, 0, 0, 0, 0, 0xEE]].concat();
    assert_eq!(rule(&src, 2), END_CHUNK_LENGTH);
    assert_eq!(
        stream_len(&src),
        Err(Error::Corrupt {
            chunk_offset: 12,
            reason: END_CHUNK_LENGTH
        })
    );
}

#[test]
fn a_chunk_decodes_to_at_most_32_kib() {
    let big = vec![7u8; 0x8001];
    assert_eq!(rule(&stream(&[stored(&big)]), 0x8001), CHUNK_TOO_LARGE);
    let max = vec![7u8; 0x8000];
    assert_eq!(decode(&stream(&[stored(&max)]), 0x8000).unwrap(), max);
}

#[test]
fn a_chunk_longer_than_stored_is_refused() {
    // 7 + 6 bytes for 6 decoded: one byte more than storing them takes.
    let src = [&b"ZBM\x09"[..], &[13, 0, 0, 6, 0, 0], b"abcdefg", &END].concat();
    assert_eq!(rule(&src, 6), LONGER_THAN_STORED);
    // The same for a well-formed compressed chunk of 42 bytes decoding to 35.
    let chunk = Chunk {
        decoded: 35,
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 35), LONGER_THAN_STORED);
}

#[test]
fn a_compressed_chunk_holds_its_header_and_table() {
    // 31 bytes: one short of 15 + 17, decoding to 100.
    let mut chunk = vec![31, 0, 0, 100, 0, 0, 15, 0, 0, 15, 0, 0, 15, 0, 0];
    chunk.extend_from_slice(&[0; 16]);
    assert_eq!(rule(&stream(&[chunk]), 100), COMPRESSED_TOO_SHORT);
    // And a chunk shorter than its own header, which must not stall the walk.
    let src = [&b"ZBM\x09"[..], &[0, 0, 0, 1, 0, 0], &END].concat();
    assert_eq!(rule(&src, 1), COMPRESSED_TOO_SHORT);
    assert!(stream_len(&src).is_err());
}

// ---- areas ----------------------------------------------------------------

#[test]
fn the_areas_are_in_order_and_inside_the_chunk() {
    // Literals starting before byte 15; distances ending before the
    // literals; masks ending before the distances; selectors starting at the
    // table (byte 42 - 17 = 25).
    for offsets in [[14, 23, 23], [23, 22, 23], [23, 23, 22], [23, 23, 25]] {
        let chunk = Chunk {
            offsets: Some(offsets),
            ..run_of_8()
        };
        assert_eq!(
            rule(&stream(&[chunk.bytes()]), 64),
            AREAS_OUT_OF_ORDER,
            "{offsets:?}"
        );
    }
}

#[test]
fn the_selector_area_is_at_most_2048_bytes() {
    let full = |extra: usize| {
        let pad = vec![0u8; extra];
        let selectors = [[3, 4].as_slice(), &[15; 273], &[11]].concat();
        let chunk = Chunk {
            decoded: 0x8000,
            literals: b"abcdefgh",
            selectors: &selectors,
            selector_extra: &pad,
            table: &[LIT8, COPY8],
            ..Chunk::default()
        };
        decode(&stream(&[chunk.bytes()]), 0x8000)
    };
    // Selectors 3, 4, then a 15 and a count of 4 + 15 * 272 + 11 = 4,095:
    // one literal step and 4,095 copies, 4,096 steps in 276 nibbles (138
    // bytes). 1,910
    // unused bytes reach 2,048; one more passes it. Both are refused, for
    // different rules.
    assert_eq!(full(0).unwrap(), b"abcdefgh".repeat(4096));
    assert!(matches!(
        full(1910),
        Err(Error::Corrupt {
            reason: SELECTORS_LEFT,
            ..
        })
    ));
    assert!(matches!(
        full(1911),
        Err(Error::Corrupt {
            reason: TOO_MANY_SELECTOR_BYTES,
            ..
        })
    ));
}

#[test]
fn a_table_entry_never_reads_three_distance_bytes() {
    let chunk = Chunk {
        // Entry 2 is never used.
        table: &[LIT8, COPY8, (0, 3)],
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), TABLE_WIDTH);
}

#[test]
fn the_tables_last_two_bytes_are_zero() {
    let mut chunk = run_of_8().bytes();
    let last = chunk.len() - 1;
    chunk[last] = 0x01;
    assert_eq!(rule(&stream(&[chunk]), 64), TABLE_PADDING);
}

// ---- steps ----------------------------------------------------------------

#[test]
fn selectors_running_out_is_refused() {
    let chunk = Chunk {
        decoded: 72,
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 72), SELECTORS_EXHAUSTED);
    // A count whose closing nibble is missing.
    let chunk = Chunk {
        selectors: &[3, 4, 15],
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), SELECTORS_EXHAUSTED);
}

#[test]
fn a_lone_selector_15_is_refused() {
    // First, where nothing precedes it to count.
    let chunk = Chunk {
        selectors: &[15, 4, 15, 3],
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), SELECTOR_15);
    // After a count has closed: 3, then 4 counted 4 + 2 = 6 times, then a 15
    // where the next selector belongs.
    let chunk = Chunk {
        selectors: &[3, 4, 15, 2, 15],
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), SELECTOR_15);
}

#[test]
fn a_count_is_four_plus_nibbles_through_the_first_that_is_not_15() {
    // 3, then 4 counted 4 + 15 + 2 = 21 times: 22 steps, 176 bytes, then two
    // padding steps of entry 1 to make 24.
    let chunk = Chunk {
        decoded: 176,
        selectors: &[3, 4, 15, 15, 2, 4, 4],
        ..run_of_8()
    };
    assert_eq!(
        decode(&stream(&[chunk.bytes()]), 176).unwrap(),
        b"abcdefgh".repeat(22)
    );
}

#[test]
fn selectors_0_to_2_take_a_mask_and_that_many_distance_bytes() {
    // Two steps of literals. Selector 1: mask 0x0F and distance 16, so four
    // literals then the four bytes 16 back, "EFGH". Selector 2: mask 0x00 and
    // distance 0x0018 = 24, "ABCDEFGH". Then entry 1 counted 4 + 0 = 4 times,
    // still at distance 24.
    let chunk = Chunk {
        decoded: 64,
        literals: b"ABCDEFGHIJKLMNOPwxyz",
        distances: &[16, 24, 0],
        masks: &[0x0F, 0x00],
        selectors: &[3, 3, 1, 2, 4, 15, 0],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    };
    assert_eq!(
        decode(&stream(&[chunk.bytes()]), 64).unwrap(),
        b"ABCDEFGHIJKLMNOPwxyzEFGHABCDEFGHIJKLMNOPwxyzEFGHABCDEFGHIJKLMNOP"
    );
}

/// 24 bytes from two literal steps and selector 1 (mask 0x0F, distance 16),
/// then entry 1 counted 4 + 1 = 5 times at distance 16.
fn explicit() -> Chunk<'static> {
    Chunk {
        decoded: 64,
        literals: b"ABCDEFGHIJKLMNOPwxyz",
        distances: &[16],
        masks: &[0x0F],
        selectors: &[3, 3, 1, 4, 15, 1],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    }
}

#[test]
fn masks_distances_and_literals_running_out_are_refused() {
    assert_eq!(
        decode(&stream(&[explicit().bytes()]), 64).unwrap(),
        b"ABCDEFGHIJKLMNOPwxyzEFGHIJKLMNOPwxyzEFGHIJKLMNOPwxyzEFGHIJKLMNOP"
    );
    let masks = Chunk {
        masks: &[],
        ..explicit()
    };
    assert_eq!(rule(&stream(&[masks.bytes()]), 64), MASKS_EXHAUSTED);
    let distances = Chunk {
        distances: &[],
        ..explicit()
    };
    assert_eq!(rule(&stream(&[distances.bytes()]), 64), DISTANCES_EXHAUSTED);
    let literals = Chunk {
        literals: b"ABCDEFGHIJKLMNOPwxy",
        ..explicit()
    };
    assert_eq!(rule(&stream(&[literals.bytes()]), 64), LITERALS_EXHAUSTED);
}

#[test]
fn a_distance_of_zero_is_refused_even_without_a_copy() {
    // Selector 1 with mask 0xFF copies nothing, but reads distance 0.
    let chunk = Chunk {
        decoded: 64,
        literals: b"0123456789abcdef",
        distances: &[0],
        masks: &[0xFF],
        selectors: &[3, 1, 4, 15, 2],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), ZERO_DISTANCE);
}

#[test]
fn a_copy_reaches_8_or_more_bytes_back_and_not_before_the_start() {
    for (distance, expected) in [
        (1, Err(SHORT_DISTANCE)),
        (7, Err(SHORT_DISTANCE)),
        (8, Ok(b"89abcdef")),
        (16, Ok(b"01234567")),
        (17, Err(DISTANCE_BEFORE_START)),
    ] {
        let chunk = Chunk {
            literals: b"0123456789abcdef",
            distances: &[distance],
            masks: &[0x00],
            ..explicit()
        };
        let got = decode(&stream(&[chunk.bytes()]), 64);
        match expected {
            Ok(step) => assert_eq!(&got.unwrap()[16..24], step, "distance {distance}"),
            Err(reason) => assert!(
                matches!(got, Err(Error::Corrupt { reason: r, .. }) if r == reason),
                "distance {distance}: {got:?}"
            ),
        }
    }
    // The stream's first step cannot copy at all: distance 8, position 0.
    let chunk = Chunk {
        selectors: &[4, 4, 15, 3],
        ..run_of_8()
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 64), DISTANCE_BEFORE_START);
}

#[test]
fn copies_reach_into_earlier_chunks_and_each_chunk_starts_at_distance_8() {
    let first = stored(b"0123456789abcdef");
    // Selector 1 with mask 0 and distance 16, then entry 1 counted 7 times:
    // all 64 bytes come from 16 back, the first eight from the stored chunk.
    let second = Chunk {
        decoded: 64,
        distances: &[16],
        masks: &[0x00],
        selectors: &[1, 4, 15, 3],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    };
    // No distance read: copies from 8 back, not 16.
    let third = Chunk {
        decoded: 64,
        selectors: &[4, 15, 4],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    };
    let out = decode(&stream(&[first, second.bytes(), third.bytes()]), 144).unwrap();
    assert_eq!(&out[..80], b"0123456789abcdef".repeat(5));
    assert_eq!(&out[80..], b"89abcdef".repeat(8));
}

#[test]
fn mask_bits_past_the_chunks_end_are_ignored() {
    // 44 bytes: eight literals, four copy steps, then a step of four whose
    // mask is 0xFF; two padding steps make eight.
    let chunk = Chunk {
        decoded: 44,
        literals: b"abcdefghijkl",
        selectors: &[3, 4, 4, 4, 4, 3, 4, 4],
        table: &[LIT8, COPY8],
        ..Chunk::default()
    };
    let mut expected = b"abcdefgh".repeat(5);
    expected.extend_from_slice(b"ijkl");
    assert_eq!(decode(&stream(&[chunk.bytes()]), 44).unwrap(), expected);
}

// ---- padding --------------------------------------------------------------

#[test]
fn a_chunk_may_end_at_its_last_step_or_pad_to_a_group_of_eight() {
    let expected = b"abcdefgh".repeat(6);
    // 3, then 4 counted 4 + 1 = 5 times: six steps, nothing past the end.
    // Then two padding steps of entry 1 (mask 0, width 0), either inside the
    // last count (4 + 3 = 7) or as selectors of their own.
    for selectors in [&[3, 4, 15, 1][..], &[3, 4, 15, 3], &[3, 4, 15, 1, 4, 4]] {
        let chunk = Chunk {
            selectors,
            ..six_steps(&[])
        };
        assert_eq!(
            decode(&stream(&[chunk.bytes()]), 48).unwrap(),
            expected,
            "{selectors:?}"
        );
    }
}

#[test]
fn padding_with_selector_0_takes_a_zero_mask_byte() {
    let chunk = Chunk {
        masks: &[0, 0],
        ..six_steps(&[3, 4, 15, 1, 0, 0])
    };
    assert_eq!(
        decode(&stream(&[chunk.bytes()]), 48).unwrap(),
        b"abcdefgh".repeat(6)
    );
    // A padding mask with a literal bit is not padding.
    let chunk = Chunk {
        masks: &[0, 1],
        ..chunk
    };
    assert_eq!(rule(&stream(&[chunk.bytes()]), 48), PADDING_STEP);
}

#[test]
fn padding_steps_have_no_literal_and_no_distance() {
    // Entry 0 has literal bits; selector 1 reads a distance byte.
    for selectors in [&[3, 4, 15, 1, 3, 3][..], &[3, 4, 15, 1, 1, 1]] {
        let chunk = Chunk {
            masks: &[0, 0],
            distances: &[8, 8],
            ..six_steps(selectors)
        };
        assert_eq!(rule(&stream(&[chunk.bytes()]), 48), PADDING_STEP);
    }
}

#[test]
fn padding_ends_exactly_at_a_group_of_eight() {
    // Seven steps; nine; twenty.
    for selectors in [&[3, 4, 15, 1, 4][..], &[3, 4, 15, 4], &[3, 4, 15, 15, 0]] {
        let chunk = six_steps(selectors);
        assert_eq!(
            rule(&stream(&[chunk.bytes()]), 48),
            PADDING_COUNT,
            "{selectors:?}"
        );
    }
}

// ---- unused data ----------------------------------------------------------

#[test]
fn every_area_is_used_to_its_last_byte() {
    let left = |chunk: Chunk| rule(&stream(&[chunk.bytes()]), 64);
    assert_eq!(
        left(Chunk {
            literals: b"abcdefghi",
            ..run_of_8()
        }),
        LITERALS_LEFT
    );
    assert_eq!(
        left(Chunk {
            distances: &[8],
            ..run_of_8()
        }),
        DISTANCES_LEFT
    );
    assert_eq!(
        left(Chunk {
            masks: &[0x00, 0x00],
            ..run_of_8()
        }),
        MASKS_LEFT
    );
    // A whole selector byte past a complete group of eight steps.
    assert_eq!(
        left(Chunk {
            selector_extra: &[0x00],
            ..run_of_8()
        }),
        SELECTORS_LEFT
    );
}

#[test]
fn an_unused_last_selector_nibble_is_zero() {
    // Eight steps written as five selectors: 3, 4, 4 counted 4 + 2 = 6
    // times. The sixth nibble is the high half of the third byte.
    for (high, ok) in [(0u8, true), (5, false)] {
        let chunk = Chunk {
            selectors: &[3, 4, 4, 15, 2, high],
            ..run_of_8()
        };
        let got = decode(&stream(&[chunk.bytes()]), 64);
        if ok {
            assert_eq!(got.unwrap(), ab64());
        } else {
            assert!(matches!(
                got,
                Err(Error::Corrupt {
                    reason: SELECTOR_PADDING,
                    ..
                })
            ));
        }
    }
}

// ---- output bounds --------------------------------------------------------

#[test]
fn output_must_be_exactly_the_buffer() {
    let src = stream(&[run_of_8().bytes()]);
    assert_eq!(decode(&src, 63), Err(Error::OutputTooLong { limit: 63 }));
    assert_eq!(
        decode(&src, 65),
        Err(Error::OutputTooShort {
            expected: 65,
            actual: 64
        })
    );
}

#[test]
fn decode_to_vec_stops_at_its_limit_before_decoding_the_chunk() {
    let src = stream(&[run_of_8().bytes()]);
    assert_eq!(decode_to_vec(&src, 64).unwrap(), ab64());
    assert_eq!(
        decode_to_vec(&src, 63),
        Err(Error::OutputTooLong { limit: 63 })
    );
    // A header claiming 32 KiB from 42 bytes is refused at the header by a
    // small limit, not after allocating.
    let mut claims = run_of_8().bytes();
    claims[3..6].copy_from_slice(&[0x00, 0x80, 0x00]);
    assert_eq!(
        decode_to_vec(&stream(&[claims]), 1024),
        Err(Error::OutputTooLong { limit: 1024 })
    );
}

// ---- streams other encoders wrote ----------------------------------------

/// Two streams libcompression wrote on macOS 15, 26 and 27, from the tests
/// of ferrosys 0.9.0 (`src/compress/lzbitmap.rs`, MIT OR Apache-2.0,
/// Copyright (c) 2026 The ferrosys Authors). Both pad to 24 steps.
#[test]
fn streams_libcompression_wrote_decode() {
    let hex = |s: &str| -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    };
    // 145 bytes of 'a': eight literals, then one entry counted 23 times.
    let run = hex(concat!(
        "5a424d092b0000910000170000170000170000616161616161616134ff0400fc0300000000000000",
        "00000000000000060000000000"
    ));
    assert_eq!(decode(&run, 145).unwrap(), vec![b'a'; 145]);
    // 145 bytes of text.
    let text = hex(concat!(
        "5a424d096700009100004b00004f00004f00006c696e6520303030303030206f662073656420313a",
        "74686520717569636b62726f776e2066786a756d70736f7665726c617a7920646f670a6c696e310d",
        "1e1f45776a4b5897f30a00ac038f3fffec059867fb010000000000060000000000"
    ));
    let mut expected = Vec::new();
    for line in 0..3 {
        let text = std::format!(
            "line {line:06} of seed 100: the quick brown fox jumps over the lazy dog\n"
        );
        expected.extend_from_slice(text.as_bytes());
    }
    expected.truncate(145);
    assert_eq!(decode(&text, 145).unwrap(), expected);
}

// ---- no panics ------------------------------------------------------------

#[test]
fn every_single_byte_change_and_truncation_refuses_or_fits() {
    let sources = [
        stream(&[run_of_8().bytes()]),
        stream(&[stored(b"0123456789abcdef"), explicit().bytes()]),
        stream(&[six_steps(&[3, 4, 15, 3]).bytes()]),
    ];
    for src in &sources {
        assert!(decode_to_vec(src, 1 << 16).is_ok());
        for cut in 0..src.len() {
            assert!(decode_to_vec(&src[..cut], 1 << 16).is_err());
        }
        for i in 0..src.len() {
            for value in 0..=255u8 {
                let mut s = src.clone();
                s[i] = value;
                for len in [0, 48, 64, 80, 1 << 15] {
                    let _ = decode(&s, len);
                }
                let _ = decode_to_vec(&s, 1 << 16);
                let _ = stream_len(&s);
            }
        }
    }
}
