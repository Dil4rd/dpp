//! Reference streams, and corruptions of them that a laxer decoder accepts.
//!
//! The streams in `tests/data/libzbitmap/` come from the test suite of
//! libzbitmap (commit 2fcb080, MIT, Copyright (c) 2022 Corellium LLC; its
//! licence is beside them). They are the streams that suite checks its
//! decoder against.
//!
//! The corruptions reproduce, on those MIT streams, the classes the LZBITMAP
//! assessment found zbitmap 0.1.0 accepting while stricter decoders refuse
//! them. The assessment's own examples were mutations of Apple binaries from
//! the cryptex fixtures, so they are not committed; these are made here
//! instead. zbitmap accepts every corruption below, and decodes most of them
//! to the original bytes, which is exactly why they need refusing: nothing
//! downstream would notice. Set `APPLE_LZBITMAP_DUMP=<dir>` to write them out
//! for checking against another decoder.

use apple_lzbitmap::{Error, decode::stream_len, decode_into};

fn data(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/data/libzbitmap/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn decode(src: &[u8], len: usize) -> Result<Vec<u8>, Error> {
    let mut out = vec![0u8; len];
    decode_into(src, &mut out)?;
    Ok(out)
}

#[test]
fn libzbitmap_reference_streams_decode() {
    for name in ["004", "005", "009"] {
        let original = data(&format!("{name}-original"));
        let got = decode(&data(&format!("{name}-compressed")), original.len());
        assert_eq!(got.as_deref(), Ok(&original[..]), "{name}");
    }
    // Two chunks each. 015 is 32,768 zeros then a stored chunk of 30 bytes,
    // which sit at offset 4 + 178 + 6 in the stream; 016 is a 16-byte line
    // repeated, its second chunk compressed and copying from the first.
    let src = data("015-compressed");
    let mut expected = vec![0u8; 32_768];
    expected.extend_from_slice(&src[188..218]);
    assert_eq!(decode(&src, 32_798).unwrap(), expected);
    let line = b"0123456789abcde\n";
    let expected: Vec<u8> = line.iter().copied().cycle().take(32_968).collect();
    assert_eq!(decode(&data("016-compressed"), 32_968).unwrap(), expected);
}

/// A one-chunk stream whose areas can be grown in place.
struct OneChunk(Vec<u8>);

impl OneChunk {
    const AT: usize = 4;

    fn get(&self, field: usize) -> usize {
        let b = &self.0[Self::AT + field..Self::AT + field + 3];
        usize::from(b[0]) | usize::from(b[1]) << 8 | usize::from(b[2]) << 16
    }

    fn set(&mut self, field: usize, value: usize) {
        let at = Self::AT + field;
        self.0[at..at + 3].copy_from_slice(&value.to_le_bytes()[..3]);
    }

    /// Appends `bytes` to an area: literals (field 6, their end), distances
    /// (9), masks (12, where the selectors start) or selectors (0, the
    /// chunk's length, which places the table). Every boundary from that
    /// area's end on moves.
    fn append(mut self, area_end: usize, bytes: &[u8]) -> Vec<u8> {
        let at = self.get(area_end) - if area_end == 0 { 17 } else { 0 };
        let moved: &[usize] = match area_end {
            6 => &[6, 9, 12, 0],
            9 => &[9, 12, 0],
            12 => &[12, 0],
            _ => &[0],
        };
        for &field in moved {
            let v = self.get(field);
            self.set(field, v + bytes.len());
        }
        let abs = Self::AT + at;
        self.0.splice(abs..abs, bytes.iter().copied());
        self.0
    }
}

/// Each corruption of `009`, which decodes to 224 bytes in one compressed
/// chunk, and the error it must meet.
fn corruptions() -> Vec<(&'static str, Vec<u8>, &'static str)> {
    let base = data("009-compressed");
    let chunk = OneChunk(base.clone());
    let (lit_end, len) = (chunk.get(6), chunk.get(0));
    let mut out = Vec::new();

    // A literal nothing reads. (The assessment's split-i0 and split-i13.)
    out.push((
        "extra literal",
        OneChunk(base.clone()).append(6, &[0x55]),
        "literals are not all used",
    ));
    // The literal area ending one byte early: the last literal is read from
    // the distance area, which zbitmap does not bound. (split-i5.)
    let mut short = OneChunk(base.clone());
    short.set(6, lit_end - 1);
    out.push((
        "literal area short",
        short.0,
        "literals run out before the chunk is decoded",
    ));
    out.push((
        "extra distance",
        OneChunk(base.clone()).append(9, &[0x10]),
        "distances are not all used",
    ));
    out.push((
        "extra mask",
        OneChunk(base.clone()).append(12, &[0x00]),
        "masks are not all used",
    ));
    out.push((
        "extra selector byte",
        OneChunk(base.clone()).append(0, &[0x00]),
        "selector bytes are not all used",
    ));
    let mut padded_table = base.clone();
    padded_table[OneChunk::AT + len - 1] = 0x80;
    out.push((
        "table padding",
        padded_table,
        "table's last two bytes are not zero",
    ));
    // An end chunk zbitmap reads as an empty compressed chunk.
    let end = base.len() - 6;
    let mut long_end = base[..end].to_vec();
    long_end.extend_from_slice(&[32, 0, 0, 0, 0, 0, 15, 0, 0, 15, 0, 0, 15, 0, 0]);
    long_end.extend_from_slice(&[0; 17]);
    out.push((
        "long end chunk",
        long_end,
        "end chunk is not exactly 6 bytes",
    ));
    out
}

#[test]
fn corruptions_a_lax_decoder_accepts_are_refused() {
    let dump = std::env::var_os("APPLE_LZBITMAP_DUMP");
    for (name, src, reason) in corruptions() {
        if let Some(dir) = &dump {
            std::fs::create_dir_all(dir).unwrap();
            let file = format!("corrupt-{}-exp224.bin", name.replace(' ', "-"));
            std::fs::write(std::path::Path::new(dir).join(file), &src).unwrap();
        }
        match decode(&src, 224) {
            Err(Error::Corrupt { reason: r, .. }) => assert_eq!(r, reason, "{name}"),
            other => panic!("{name}: expected {reason:?}, got {other:?}"),
        }
    }
}

#[test]
fn slack_after_the_end_chunk_is_refused_until_trimmed() {
    let mut src = data("009-compressed");
    let n = src.len();
    src.extend_from_slice(&[0, 0, 0, 0x42]);
    assert_eq!(decode(&src, 224), Err(Error::TrailingData { offset: n }));
    assert_eq!(stream_len(&src), Ok(n));
    assert_eq!(decode(&src[..n], 224).unwrap(), data("009-original"));
}
