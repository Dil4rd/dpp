//! Unit tests for the parent module, split out of `reader.rs` for size.

use super::*;
use std::io::Cursor;

fn create_minimal_pbzx() -> Vec<u8> {
    let mut data = Vec::new();
    // Magic
    data.extend_from_slice(&PBZX_MAGIC);
    // Chunk size (8 bytes, big-endian): 16 MiB, as Apple's tooling writes.
    data.extend_from_slice(&0x0100_0000u64.to_be_bytes());
    data
}

#[test]
fn test_zero_chunk_header_at_eof_ends_the_stream() {
    let mut data = create_minimal_pbzx();
    data.extend_from_slice(&[0u8; 16]);

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();

    assert_eq!(reader.decompress_to(&mut out).unwrap(), 0);
    assert!(out.is_empty());
}

#[test]
fn test_zero_chunk_header_followed_by_data_is_rejected() {
    // Apple's payloads end at EOF rather than with a marker, so a zero
    // header with data behind it is corruption. Accepting it would report
    // a truncated archive as a complete one.
    let mut data = create_minimal_pbzx();
    data.extend_from_slice(&[0u8; 16]);
    data.extend_from_slice(&[0u8; 8]);
    data.extend_from_slice(b"more chunks would follow");

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();

    let err = reader.decompress_to(&mut out).unwrap_err();

    assert!(
        matches!(err, PbzxError::InvalidChunk { .. }),
        "expected InvalidChunk, got {err:?}"
    );
}

#[test]
fn test_header_parsing() {
    let data = create_minimal_pbzx();
    let cursor = Cursor::new(data);
    let reader = PbzxReader::new(cursor).unwrap();

    assert!(reader.header().is_valid());
    assert_eq!(reader.chunk_size(), 0x0100_0000);
}

#[test]
fn test_invalid_magic() {
    let data = vec![0x00, 0x00, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0];
    let cursor = Cursor::new(data);
    let result = PbzxReader::new(cursor);

    assert!(matches!(result, Err(PbzxError::InvalidMagic(_))));
}

/// Append a chunk header and its data to an archive.
pub(super) fn push_chunk(archive: &mut Vec<u8>, uncompressed: u64, compressed: u64, data: &[u8]) {
    archive.extend_from_slice(&uncompressed.to_be_bytes());
    archive.extend_from_slice(&compressed.to_be_bytes());
    archive.extend_from_slice(data);
}

/// An xz stream of `len` zero bytes: a few KiB that inflates to `len`.
pub(super) fn xz_zeros(len: usize) -> Vec<u8> {
    use lzma_rust2::{XzOptions, XzWriter};

    let mut compressed = Vec::new();
    let mut encoder = XzWriter::new(&mut compressed, XzOptions::with_preset(1)).unwrap();
    encoder.write_all(&vec![0u8; len]).unwrap();
    encoder.finish().unwrap();
    compressed
}

#[test]
fn test_chunk_info_rejects_compressed_size_past_i64_max() {
    // Cast to i64, this size is -16: a seek back onto the same header, which
    // used to loop forever in release and overflow `current_offset` in debug.
    let mut data = create_minimal_pbzx();
    push_chunk(&mut data, 1, (-16i64) as u64, &[0u8; 32]);

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let err = reader.chunk_info().unwrap_err();

    assert!(matches!(err, PbzxError::InvalidChunk { .. }), "{err}");
}

#[test]
fn test_xz_bomb_stops_one_byte_past_declared_size() {
    // 4 MiB of zeros declared as 1 byte. The old decoder inflated all of it
    // before comparing, reporting "got 4194304"; it must stop after one extra
    // byte and write nothing past the declared size.
    let bomb = xz_zeros(4 << 20);
    let mut data = create_minimal_pbzx();
    push_chunk(&mut data, 1, bomb.len() as u64, &bomb);

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();
    let err = reader.decompress_to(&mut out).unwrap_err();

    assert!(matches!(err, PbzxError::InvalidChunk { .. }), "{err}");
    assert!(err.to_string().contains("got more"), "{err}");
    assert!(out.len() <= 1, "wrote {} bytes", out.len());
}

#[test]
fn test_xz_chunk_shorter_than_declared_is_rejected() {
    let stream = xz_zeros(1000);
    let mut data = create_minimal_pbzx();
    push_chunk(&mut data, 1001, stream.len() as u64, &stream);

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let err = reader.decompress_to(&mut Vec::new()).unwrap_err();

    assert!(err.to_string().contains("expected 1001, got 1000"), "{err}");
}

#[test]
fn test_xz_chunk_of_declared_size_decodes() {
    let stream = xz_zeros(100_000);
    let mut data = create_minimal_pbzx();
    push_chunk(&mut data, 100_000, stream.len() as u64, &stream);

    let mut reader = PbzxReader::new(Cursor::new(data)).unwrap();
    let mut out = Vec::new();

    assert_eq!(reader.decompress_to(&mut out).unwrap(), 100_000);
    assert_eq!(out, vec![0u8; 100_000]);
}
