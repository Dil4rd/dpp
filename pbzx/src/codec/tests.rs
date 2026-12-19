//! Codec dispatch. Containers and frames are built from the format's values
//! written out by hand, not from the crate's constants, so a wrong constant
//! cannot pass its own test.

use std::io::{Cursor, Read};

use crate::error::PbzxError;
use crate::format::Codec;
use crate::{Archive, PbzxReader};

/// A container: magic, big-endian block size, then (raw, compressed, data).
fn container(magic: &[u8; 4], chunks: &[(u64, &[u8])]) -> Vec<u8> {
    let mut out = magic.to_vec();
    out.extend_from_slice(&0x10000u64.to_be_bytes());
    for (raw, data) in chunks {
        out.extend_from_slice(&raw.to_be_bytes());
        out.extend_from_slice(&(data.len() as u64).to_be_bytes());
        out.extend_from_slice(data);
    }
    out
}

fn decode(file: &[u8]) -> crate::Result<Vec<u8>> {
    PbzxReader::new(Cursor::new(file))?.decompress()
}

fn is_invalid_chunk(r: crate::Result<Vec<u8>>) -> bool {
    matches!(
        r,
        Err(PbzxError::InvalidChunk { .. } | PbzxError::Decompression(_))
    )
}

fn xz(data: &[u8]) -> Vec<u8> {
    use lzma_rust2::{XzOptions, XzWriter};
    use std::io::Write;
    let mut w = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut w = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    w.write_all(data).unwrap();
    w.finish().unwrap()
}

fn lzfse(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzfse_rust::encode_bytes(data, &mut out).unwrap();
    out
}

/// "hello" as one stored LZBITMAP chunk plus the end chunk.
const ZBM_HELLO: &[u8] = b"ZBM\x09\x0b\x00\x00\x05\x00\x00hello\x06\x00\x00\x00\x00\x00";

/// One `bv41` block: magic, u32 LE raw size, u32 LE block size, the block.
fn bv41_block(raw: u32, block: &[u8]) -> Vec<u8> {
    let mut out = b"bv41".to_vec();
    out.extend_from_slice(&raw.to_le_bytes());
    out.extend_from_slice(&(block.len() as u32).to_le_bytes());
    out.extend_from_slice(block);
    out
}

/// An LZ4 block of five literals: token 0x50, then "hello".
const LZ4_HELLO: &[u8] = b"\x50hello";

fn bv41(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = blocks.concat();
    out.extend_from_slice(b"bv4$");
    out
}

#[test]
fn codec_magics_round_trip() {
    for (magic, codec) in [
        (b"pbzx", Codec::Lzma),
        (b"pbze", Codec::Lzfse),
        (b"pbzb", Codec::Lzbitmap),
        (b"pbzz", Codec::Zlib),
        (b"pbz4", Codec::Lz4),
    ] {
        assert_eq!(Codec::from_magic(*magic), Some(codec));
        assert_eq!(&codec.magic(), magic);
    }
    for magic in [b"pbzq", b"AA01", b"YAA1", b"AEA1", b"pbz\0"] {
        assert_eq!(Codec::from_magic(*magic), None);
    }
}

#[test]
fn unknown_pbz_magic_is_invalid() {
    let file = container(b"pbzq", &[]);
    assert!(matches!(
        PbzxReader::new(Cursor::new(&file)),
        Err(PbzxError::InvalidMagic(m)) if &m == b"pbzq"
    ));
}

#[test]
fn every_codec_decodes() {
    let text: Vec<u8> = b"the quick brown fox ".repeat(500);
    let cases: Vec<(&[u8; 4], Vec<u8>, Vec<u8>)> = vec![
        (b"pbzx", xz(&text), text.clone()),
        (b"pbzz", zlib(&text), text.clone()),
        (b"pbze", lzfse(&text), text.clone()),
        (b"pbzb", ZBM_HELLO.to_vec(), b"hello".to_vec()),
        (
            b"pbz4",
            bv41(&[bv41_block(5, LZ4_HELLO), bv41_block(5, LZ4_HELLO)]),
            b"hellohello".to_vec(),
        ),
    ];
    for (magic, chunk, plain) in cases {
        // Two chunks, the second stored, to cover the raw == compressed rule.
        let file = container(magic, &[(plain.len() as u64, &chunk), (3, b"end")]);
        let mut want = plain.clone();
        want.extend_from_slice(b"end");
        let reader = PbzxReader::new(Cursor::new(&file)).unwrap();
        assert_eq!(&reader.header().magic, magic);
        assert_eq!(decode(&file).unwrap(), want, "{magic:?}");

        // The stream, read through a small buffer, gives the same bytes.
        let mut stream = PbzxReader::new(Cursor::new(&file)).unwrap().into_stream();
        let mut got = Vec::new();
        let mut buf = [0u8; 7];
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, want, "stream {magic:?}");

        #[cfg(feature = "parallel")]
        assert_eq!(
            PbzxReader::new(Cursor::new(&file))
                .unwrap()
                .decompress_parallel()
                .unwrap(),
            want,
            "parallel {magic:?}"
        );
    }
}

#[test]
fn every_codec_refuses_a_lying_raw_size() {
    let text: Vec<u8> = b"0123456789".repeat(100);
    let cases: Vec<(&[u8; 4], Vec<u8>, u64)> = vec![
        (b"pbzx", xz(&text), 1000),
        (b"pbzz", zlib(&text), 1000),
        (b"pbze", lzfse(&text), 1000),
        (b"pbzb", ZBM_HELLO.to_vec(), 5),
        (b"pbz4", bv41(&[bv41_block(5, LZ4_HELLO)]), 5),
    ];
    for (magic, chunk, real) in cases {
        for declared in [real - 1, real + 1] {
            // Never equal to the compressed length, which would mean stored.
            assert_ne!(declared, chunk.len() as u64);
            let file = container(magic, &[(declared, &chunk)]);
            assert!(is_invalid_chunk(decode(&file)), "{magic:?} {declared}");
        }
    }
}

#[test]
fn zlib_trailing_bytes_are_refused() {
    let mut chunk = zlib(b"abcdefgh".repeat(20).as_slice());
    chunk.extend_from_slice(b"junk");
    let file = container(b"pbzz", &[(160, &chunk)]);
    assert!(is_invalid_chunk(decode(&file)));
}

#[test]
fn lzbitmap_trailing_bytes_are_refused() {
    let mut chunk = ZBM_HELLO.to_vec();
    chunk.push(0);
    let file = container(b"pbzb", &[(5, &chunk)]);
    assert!(is_invalid_chunk(decode(&file)));
}

#[test]
fn bv41_blocks_overrunning_the_chunk_are_refused() {
    let chunk = bv41(&[bv41_block(5, LZ4_HELLO), bv41_block(5, LZ4_HELLO)]);
    let file = container(b"pbz4", &[(7, &chunk)]);
    assert!(matches!(decode(&file), Err(PbzxError::InvalidChunk { .. })));
}

#[test]
fn bv41_raw_size_beyond_any_lz4_ratio_is_refused() {
    // Six bytes of block cannot decode to 4 GiB; refused before allocating.
    let chunk = bv41(&[bv41_block(u32::MAX, LZ4_HELLO)]);
    let file = container(b"pbz4", &[(u64::from(u32::MAX), &chunk)]);
    assert!(matches!(decode(&file), Err(PbzxError::InvalidChunk { .. })));
}

#[test]
fn bv41_block_raw_size_must_match_its_block() {
    // The frame says 6 bytes, the block holds 5.
    let chunk = bv41(&[bv41_block(6, LZ4_HELLO)]);
    let file = container(b"pbz4", &[(6, &chunk)]);
    assert!(is_invalid_chunk(decode(&file)));
}

#[test]
fn bv41_needs_its_end_marker_and_nothing_after() {
    let unterminated = bv41_block(5, LZ4_HELLO);
    let file = container(b"pbz4", &[(5, &unterminated)]);
    assert!(matches!(decode(&file), Err(PbzxError::InvalidChunk { .. })));

    let mut trailing = bv41(&[bv41_block(5, LZ4_HELLO)]);
    trailing.push(0);
    let file = container(b"pbz4", &[(5, &trailing)]);
    assert!(matches!(decode(&file), Err(PbzxError::InvalidChunk { .. })));

    let mut unknown = b"bv4?".to_vec();
    unknown.extend_from_slice(&[0; 8]);
    let file = container(b"pbz4", &[(5, &unknown)]);
    assert!(matches!(decode(&file), Err(PbzxError::InvalidChunk { .. })));
}

#[test]
fn bv4_stored_block_decodes() {
    let mut stored = b"bv4-".to_vec();
    stored.extend_from_slice(&3u32.to_le_bytes());
    stored.extend_from_slice(b"abc");
    let chunk = bv41(&[stored, bv41_block(5, LZ4_HELLO)]);
    let file = container(b"pbz4", &[(8, &chunk)]);
    assert_eq!(decode(&file).unwrap(), b"abchello");
}

#[test]
fn stream_reports_a_decode_error() {
    let chunk = bv41(&[bv41_block(6, LZ4_HELLO)]);
    let file = container(b"pbz4", &[(6, &chunk)]);
    let mut stream = PbzxReader::new(Cursor::new(&file)).unwrap().into_stream();
    let err = stream.read_to_end(&mut Vec::new()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.into_inner().unwrap().is::<PbzxError>());
}

#[test]
fn apple_archive_payload_is_named_not_parsed_as_cpio() {
    // "AA01", header size 0x0010, then TYP type '1' value 'F', PAT type 'P'
    // length 0: the start of any `aa archive -a lzma` stream.
    for magic in [b"AA01", b"YAA1"] {
        let mut entry = magic.to_vec();
        entry.extend_from_slice(b"\x10\x00TYP1FPATP\x00\x00");
        let file = container(b"pbzx", &[(entry.len() as u64, &xz(&entry))]);
        match Archive::from_reader(Cursor::new(&file)) {
            Err(PbzxError::Unsupported(m)) => assert!(m.contains("Apple Archive"), "{m}"),
            Err(e) => panic!("wrong error {e}"),
            Ok(_) => panic!("accepted an Apple Archive as cpio"),
        }
    }
}
