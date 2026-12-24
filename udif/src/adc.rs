//! Apple Data Compression (ADC), the legacy codec of `UDCO` images.
//!
//! ADC is an LZSS variant. Each opcode starts with a byte `b`:
//!
//! - `b & 0x80`: a literal run of `(b & 0x7f) + 1` bytes, which follow.
//! - `b & 0x40`: a long match of `(b & 0x3f) + 4` bytes. The next two bytes
//!   are a big-endian offset.
//! - otherwise: a short match of `((b >> 2) & 0x0f) + 3` bytes. The offset is
//!   `(b & 0x03) << 8` followed by the next byte.
//!
//! A match copies from `offset + 1` bytes back, byte by byte, so it may overlap
//! the bytes it writes. The layout follows dmg2img's `adc.c`, checked against
//! an image `hdiutil` wrote (`udif/tests/fixtures.rs`).

use crate::error::{DppError, Result};

fn adc_err(msg: String) -> DppError {
    DppError::Decompression(format!("ADC: {msg}"))
}

/// Decode an ADC stream into `out`, which must be filled exactly.
///
/// Every length is checked against the space left in `out`, and every match
/// against the bytes already produced. Decoding stops when `out` is full, and
/// any input after that is ignored. Nothing is allocated, so hostile input
/// costs at most one pass over `out`.
pub(crate) fn decode_adc_exact(input: &[u8], out: &mut [u8]) -> Result<()> {
    let mut ip = 0usize;
    let mut op = 0usize;
    while op < out.len() {
        let Some(&b) = input.get(ip) else {
            return Err(adc_err(format!(
                "stream ended after {op} of {} bytes",
                out.len()
            )));
        };
        let room = out.len() - op;
        if b & 0x80 != 0 {
            let len = usize::from(b & 0x7f) + 1;
            if len > room {
                return Err(adc_err(format!(
                    "literal of {len} bytes at output byte {op} overruns the {}-byte block",
                    out.len()
                )));
            }
            let src = input.get(ip + 1..ip + 1 + len).ok_or_else(|| {
                adc_err(format!(
                    "literal of {len} bytes at input byte {ip} is truncated"
                ))
            })?;
            out[op..op + len].copy_from_slice(src);
            ip += 1 + len;
            op += len;
            continue;
        }
        let (len, offset, opcode_len) = if b & 0x40 != 0 {
            let [hi, lo] = input
                .get(ip + 1..ip + 3)
                .and_then(|s| <[u8; 2]>::try_from(s).ok())
                .ok_or_else(|| adc_err(format!("long match at input byte {ip} is truncated")))?;
            (
                usize::from(b & 0x3f) + 4,
                usize::from(u16::from_be_bytes([hi, lo])),
                3,
            )
        } else {
            let lo = *input
                .get(ip + 1)
                .ok_or_else(|| adc_err(format!("short match at input byte {ip} is truncated")))?;
            (
                usize::from((b >> 2) & 0x0f) + 3,
                (usize::from(b & 0x03) << 8) | usize::from(lo),
                2,
            )
        };
        let distance = offset + 1;
        if distance > op {
            return Err(adc_err(format!(
                "match at output byte {op} reaches {distance} bytes back, before the block start"
            )));
        }
        if len > room {
            return Err(adc_err(format!(
                "match of {len} bytes at output byte {op} overruns the {}-byte block",
                out.len()
            )));
        }
        if distance >= len {
            out.copy_within(op - distance..op - distance + len, op);
        } else {
            // Overlapping copy: each byte may be one this match just wrote.
            for i in op..op + len {
                out[i] = out[i - distance];
            }
        }
        ip += opcode_len;
        op += len;
    }
    // Input left after the block is full is ignored, as dmg2img does. The
    // format has no end marker, so the output size is the only end signal,
    // and leftover bytes cannot change the output.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::decode_adc_exact;
    use crate::error::DppError;

    fn decode(input: &[u8], len: usize) -> crate::error::Result<Vec<u8>> {
        let mut out = vec![0u8; len];
        decode_adc_exact(input, &mut out).map(|()| out)
    }

    fn assert_adc_error(input: &[u8], len: usize) {
        match decode(input, len) {
            Err(DppError::Decompression(msg)) => assert!(msg.starts_with("ADC:"), "{msg}"),
            other => panic!("expected an ADC error, got {other:?}"),
        }
    }

    #[test]
    fn literal_runs() {
        assert_eq!(decode(&[0x82, b'a', b'b', b'c'], 3).unwrap(), b"abc");
        // The longest literal, 128 bytes, then a one-byte literal.
        let mut input = vec![0xff];
        input.extend(0..128u8);
        input.extend([0x80, 0xaa]);
        let mut want: Vec<u8> = (0..128u8).collect();
        want.push(0xaa);
        assert_eq!(decode(&input, 129).unwrap(), want);
    }

    #[test]
    fn short_match() {
        // "abcd", then a short match of 4 bytes ((1 << 2) + 3), offset 3
        // (distance 4): copies "abcd".
        let input = [0x83, b'a', b'b', b'c', b'd', 0x04, 0x03];
        assert_eq!(decode(&input, 8).unwrap(), b"abcdabcd");
        // The 2-bit high part of the offset: distance 0x101 + 1 = 258.
        let mut input = vec![0xff];
        input.extend((0..128u8).map(|i| i.wrapping_mul(3)));
        input.push(0xff);
        input.extend((0..128u8).map(|i| i.wrapping_mul(5)));
        input.push(0xff);
        input.extend((0..128u8).map(|i| i.wrapping_mul(7)));
        input.extend([0x01, 0x01]); // length 3, offset 0x101
        let out = decode(&input, 387).unwrap();
        assert_eq!(out[384..], out[384 - 258..384 - 258 + 3]);
    }

    #[test]
    fn long_match() {
        // "xyz", then a long match of 67 bytes (0x3f + 4) at offset 2
        // (distance 3): an overlapping repeat of "xyz".
        let input = [0x82, b'x', b'y', b'z', 0x7f, 0x00, 0x02];
        let out = decode(&input, 70).unwrap();
        let want: Vec<u8> = b"xyz".iter().copied().cycle().take(70).collect();
        assert_eq!(out, want);
        // A 16-bit offset: distance 0x0100 + 1 = 257, length 4.
        let mut input = Vec::new();
        for chunk in 0..3u8 {
            input.push(0xff);
            input.extend((0..128u8).map(|i| i ^ chunk.wrapping_mul(0x55)));
        }
        input.extend([0x40, 0x01, 0x00]);
        let out = decode(&input, 388).unwrap();
        assert_eq!(out[384..], out[384 - 257..384 - 257 + 4]);
    }

    #[test]
    fn overlapping_match_repeats_last_byte() {
        // Offset 0 is distance 1: a run of the previous byte.
        let input = [0x80, 0x5a, 0x3c, 0x00];
        assert_eq!(decode(&input, 19).unwrap(), vec![0x5a; 19]);
        // Short match, distance 2, length 6, over "ab".
        let input = [0x81, b'a', b'b', 0x0c, 0x01];
        assert_eq!(decode(&input, 8).unwrap(), b"abababab");
    }

    #[test]
    fn rejects_offset_before_start() {
        // A match as the first opcode has nothing to copy from.
        assert_adc_error(&[0x00, 0x00], 3);
        // Distance 3 after two bytes.
        assert_adc_error(&[0x81, 1, 2, 0x00, 0x02], 5);
        // Long match with the largest offset.
        assert_adc_error(&[0x80, 1, 0x40, 0xff, 0xff], 5);
    }

    #[test]
    fn rejects_length_past_output() {
        // Literal of 3 into a 2-byte block.
        assert_adc_error(&[0x82, 1, 2, 3], 2);
        // Match of 4 with only 2 bytes of room.
        assert_adc_error(&[0x80, 7, 0x04, 0x00], 3);
        // Long match of 67 with 10 bytes of room.
        assert_adc_error(&[0x80, 7, 0x7f, 0x00, 0x00], 11);
    }

    #[test]
    fn rejects_truncated_stream() {
        // Empty input for a non-empty block.
        assert_adc_error(&[], 1);
        // Literal missing its last byte.
        assert_adc_error(&[0x82, 1, 2], 3);
        // Short and long matches missing their offset bytes.
        assert_adc_error(&[0x80, 1, 0x00], 4);
        assert_adc_error(&[0x80, 1, 0x40, 0x00], 5);
        // Valid opcodes that produce too little.
        assert_adc_error(&[0x81, 1, 2], 3);
    }

    #[test]
    fn ignores_trailing_input() {
        assert_eq!(decode(&[0x80, 1, 0x80, 2], 1).unwrap(), [1]);
    }

    #[test]
    fn empty_block() {
        assert_eq!(decode(&[], 0).unwrap(), b"");
    }

    /// Arbitrary bytes into blocks of several sizes: every result is a value,
    /// never a panic, and a success fills the block exactly.
    #[test]
    fn hostile_input_never_panics() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..20_000 {
            let len = (next() % 64) as usize;
            let input: Vec<u8> = (0..len).map(|_| next() as u8).collect();
            let out_len = (next() % 300) as usize;
            let mut out = vec![0u8; out_len];
            let _ = decode_adc_exact(&input, &mut out);
        }
    }
}
