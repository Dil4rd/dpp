//! Unit tests for the parent module, split out of `filehash.rs` for size.
//!
//! Records are written out from the reference layout by hand, not from the
//! module's constants: `info_and_lba` with `APFS_FILE_INFO_DATA_HASH` (1) in
//! the top byte, then `hashed_len` u16 LE, `hash_size` u8 and the digest.
//! SHA-256 (`im_hash_type` 1, 32 bytes) is computed with `sha2` directly.

use super::*;
use crate::catalog::{FileExtentRecord, FileExtentVal};
use crate::extents::ApfsForkReader;
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Seek, SeekFrom};

const BS: u32 = 4096;
const BLOCK: usize = 4096;
/// `APFS_HASH_SHA256`.
const SHA256: u32 = 0x1;
const STREAM: u64 = 0x5A5A;

fn sha256() -> HashType {
    HashType::from_raw(SHA256).unwrap()
}

/// A data-hash record: key word and value, laid out by hand.
fn record(offset: u64, hashed_len: u16, digest: &[u8]) -> (u64, Vec<u8>) {
    let info_and_lba = (1u64 << 56) | offset;
    let mut value = hashed_len.to_le_bytes().to_vec();
    value.push(digest.len() as u8);
    value.extend_from_slice(digest);
    (info_and_lba, value)
}

/// The record for `blocks` whole blocks of `data` starting at `offset`.
fn record_over(data: &[u8], offset: usize, blocks: u16) -> (u64, Vec<u8>) {
    let end = offset + usize::from(blocks) * BLOCK;
    record(offset as u64, blocks, &Sha256::digest(&data[offset..end]))
}

fn extent(logical_addr: u64, length: u64, phys_block_num: u64) -> FileExtentRecord {
    FileExtentRecord {
        logical_addr,
        value: FileExtentVal {
            flags_and_length: length,
            phys_block_num,
            crypto_id: 0,
        },
    }
}

fn parse(records: &[(u64, Vec<u8>)], size: u64) -> Result<DataHashes> {
    DataHashes::parse(records, sha256(), BS, size, STREAM)
}

/// A disk whose block 0 is unused and whose blocks 1.. hold `blocks` of
/// file data, each filled with a distinct byte; the file is one extent.
fn disk(blocks: usize) -> (Vec<u8>, Vec<u8>) {
    let mut data = Vec::with_capacity(blocks * BLOCK);
    for i in 0..blocks {
        data.extend(std::iter::repeat_n(b'a' + i as u8, BLOCK));
    }
    let mut image = vec![0u8; BLOCK];
    image.extend_from_slice(&data);
    (image, data)
}

fn read_all(
    image: &[u8],
    extents: Vec<FileExtentRecord>,
    size: u64,
    hashes: DataHashes,
) -> std::io::Result<Vec<u8>> {
    let mut cursor = Cursor::new(image.to_vec());
    let mut fork = ApfsForkReader::sealed(&mut cursor, BS, extents, size, hashes, STREAM);
    let mut out = Vec::new();
    fork.read_to_end(&mut out)?;
    Ok(out)
}

fn is_hash_mismatch(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::InvalidData
        && error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ApfsError>())
            .is_some_and(|e| matches!(e, ApfsError::CorruptedData(m) if m.contains("data hash")))
}

#[test]
fn a_correct_chunk_verifies() {
    let (image, data) = disk(4);
    let hashes = parse(&[record_over(&data, 0, 4)], 4 * BLOCK as u64).unwrap();
    let out = read_all(&image, vec![extent(0, 4 * BLOCK as u64, 1)], 16384, hashes).unwrap();
    assert_eq!(out, data);
}

#[test]
fn a_corrupt_chunk_fails_and_returns_none_of_its_bytes() {
    let (mut image, data) = disk(8);
    let records = [record_over(&data, 0, 4), record_over(&data, 16384, 4)];
    // One byte in the second chunk, block 6 of the disk.
    image[6 * BLOCK + 100] ^= 0x01;
    let size = 8 * BLOCK as u64;
    let hashes = parse(&records, size).unwrap();

    let mut cursor = Cursor::new(image);
    let extents = vec![extent(0, size, 1)];
    let mut fork = ApfsForkReader::sealed(&mut cursor, BS, extents, size, hashes, STREAM);
    let mut first = vec![0u8; 16384];
    fork.read_exact(&mut first).unwrap();
    assert_eq!(first, data[..16384]);
    // The read reaching into the damaged chunk returns nothing from it, even
    // the bytes in front of the flipped one.
    let mut buf = [0u8; 10];
    let err = fork.read(&mut buf).unwrap_err();
    assert!(is_hash_mismatch(&err), "{err:?}");
    assert_eq!(buf, [0u8; 10]);
    // Seeking back to the verified chunk still works.
    fork.seek(SeekFrom::Start(4096)).unwrap();
    fork.read_exact(&mut buf).unwrap();
    assert_eq!(buf, data[4096..4106]);
}

/// A 5-block-and-a-bit file: one 4-block chunk, then a 2-block chunk whose
/// last block holds 100 bytes of file and slack. The slack is hashed with
/// the block, as apfsck hashes whole blocks, and is not returned.
#[test]
fn a_partial_final_chunk_hashes_whole_blocks() {
    let (mut image, _) = disk(6);
    let slack_start = BLOCK + 5 * BLOCK + 100;
    image[slack_start..].fill(0xEE);
    let raw = image[BLOCK..].to_vec();
    let size = 5 * BLOCK as u64 + 100;
    let records = [record_over(&raw, 0, 4), record_over(&raw, 16384, 2)];

    let hashes = parse(&records, size).unwrap();
    assert_eq!(hashes.covered(), 6 * BLOCK as u64);
    let out = read_all(&image, vec![extent(0, 6 * BLOCK as u64, 1)], size, hashes).unwrap();
    assert_eq!(out, raw[..size as usize]);

    // The same final chunk hashed with the slack zeroed does not match.
    let mut zeroed = raw.clone();
    zeroed[5 * BLOCK + 100..].fill(0);
    let records = [record_over(&raw, 0, 4), record_over(&zeroed, 16384, 2)];
    let hashes = parse(&records, size).unwrap();
    let err = read_all(&image, vec![extent(0, 6 * BLOCK as u64, 1)], size, hashes).unwrap_err();
    assert!(is_hash_mismatch(&err), "{err:?}");
}

/// A hole, explicit (physical block 0) or a gap between extents, is hashed
/// as zero blocks (apfsck: "`if (bno == 0) /* A hole */`").
#[test]
fn holes_hash_as_zero_blocks() {
    let (image, data) = disk(4);
    let mut logical = data.clone();
    logical[BLOCK..2 * BLOCK].fill(0); // explicit hole
    logical[2 * BLOCK..3 * BLOCK].fill(0); // gap
    let records = [record_over(&logical, 0, 4)];
    let extents = vec![
        extent(0, BLOCK as u64, 1),
        extent(BLOCK as u64, BLOCK as u64, 0),
        extent(3 * BLOCK as u64, BLOCK as u64, 4),
    ];
    let hashes = parse(&records, 16384).unwrap();
    let out = read_all(&image, extents, 16384, hashes).unwrap();
    assert_eq!(out, logical);
}

#[test]
fn extents_ending_inside_a_chunk_fail() {
    let (image, data) = disk(4);
    let hashes = parse(&[record_over(&data, 0, 4)], 16384).unwrap();
    let err = read_all(&image, vec![extent(0, 2 * BLOCK as u64, 1)], 16384, hashes).unwrap_err();
    assert!(
        matches!(
            err.get_ref().and_then(|e| e.downcast_ref::<ApfsError>()),
            Some(ApfsError::CorruptedData(m)) if m.contains("extents end")
        ),
        "{err:?}"
    );
}

#[test]
fn an_empty_stream_needs_no_records() {
    assert_eq!(parse(&[], 0).unwrap().covered(), 0);
}

#[test]
fn a_stream_with_data_needs_records() {
    assert!(matches!(parse(&[], 1), Err(ApfsError::CorruptedData(_))));
}

#[test]
fn records_of_another_info_type_are_ignored() {
    let (_, data) = disk(1);
    let mut other = record_over(&data, 0, 1);
    other.0 = 2u64 << 56; // type 2 at offset 0
    let hashes = parse(&[other.clone(), record_over(&data, 0, 1)], 4096).unwrap();
    assert_eq!(hashes.covered(), 4096);
    // ...and do not count towards coverage.
    assert!(matches!(
        parse(&[other], 4096),
        Err(ApfsError::CorruptedData(_))
    ));
}

#[test]
fn malformed_records_are_rejected() {
    let digest = [0u8; 32];
    let corrupt = |records: &[(u64, Vec<u8>)], size: u64| {
        assert!(
            matches!(parse(records, size), Err(ApfsError::CorruptedData(_))),
            "{records:?} for {size}: {:?}",
            parse(records, size)
        );
    };
    // hash_size disagrees with SHA-256's 32 bytes.
    corrupt(&[record(0, 1, &[0u8; 48])], 4096);
    // hash_size says 32 but the value is cut short.
    let mut short = record(0, 1, &digest);
    short.1.truncate(20);
    corrupt(&[short], 4096);
    // Trailing bytes past the digest.
    let mut long = record(0, 1, &digest);
    long.1.push(0);
    corrupt(&[long], 4096);
    // A value too short for the header.
    corrupt(&[(1u64 << 56, vec![1, 0])], 4096);
    // hashed_len 0.
    corrupt(&[record(0, 0, &digest)], 4096);
    // Not starting at 0.
    corrupt(&[record(4096, 1, &digest)], 8192);
    // A gap.
    corrupt(&[record(0, 1, &digest), record(8192, 1, &digest)], 12288);
    // An overlap, and a duplicate.
    corrupt(&[record(0, 2, &digest), record(4096, 1, &digest)], 8192);
    corrupt(&[record(0, 1, &digest), record(0, 1, &digest)], 4096);
    // Short of the size, and past it.
    corrupt(&[record(0, 1, &digest)], 4097);
    corrupt(&[record(0, 2, &digest)], 4096);
    // Records for an empty stream.
    corrupt(&[record(0, 1, &digest)], 0);
    // A chunk whose end overflows: the largest 56-bit offset.
    corrupt(
        &[
            record(0, 1, &digest),
            record(0x00FF_FFFF_FFFF_F000, 1, &digest),
        ],
        4096,
    );
}

#[test]
fn chunks_larger_than_the_read_buffer_are_unsupported() {
    // 65535 blocks, 256 MiB: never buffered.
    let records = [record(0, u16::MAX, &[0u8; 32])];
    assert!(matches!(
        parse(&records, u64::from(u16::MAX) * 4096),
        Err(ApfsError::Unsupported(_))
    ));
}

#[test]
fn sizes_that_overflow_when_rounded_are_rejected() {
    assert!(matches!(
        parse(&[], u64::MAX),
        Err(ApfsError::CorruptedData(_))
    ));
}

/// Decompressed data: each block past the end zero-padded (apfsck
/// `verify_compressed_dstream_info_hash`: `memset(block + res, 0, ...)`).
#[test]
fn a_buffer_verifies_with_zero_padding() {
    let data: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
    let mut padded = data.clone();
    padded.resize(2 * BLOCK, 0);
    let hashes = parse(&[record_over(&padded, 0, 2)], 5000).unwrap();
    hashes.verify_buffer(&data, STREAM).unwrap();

    let mut flipped = data.clone();
    flipped[4999] ^= 1;
    assert!(matches!(
        hashes.verify_buffer(&flipped, STREAM),
        Err(ApfsError::CorruptedData(_))
    ));
    // A short buffer must not pass on zero padding.
    let mut zero_tail = data.clone();
    zero_tail[4990..].fill(0);
    let hashes = parse(
        &[record_over(
            &{
                let mut p = zero_tail.clone();
                p.resize(2 * BLOCK, 0);
                p
            },
            0,
            2,
        )],
        5000,
    )
    .unwrap();
    assert!(matches!(
        hashes.verify_buffer(&zero_tail[..4990], STREAM),
        Err(ApfsError::CorruptedData(_))
    ));
}

#[test]
fn chunk_lookup_finds_the_covering_chunk() {
    let digest = [0u8; 32];
    let hashes = parse(
        &[record(0, 4, &digest), record(16384, 1, &digest)],
        16384 + 10,
    )
    .unwrap();
    assert_eq!(hashes.chunk_at(0).unwrap().offset, 0);
    assert_eq!(hashes.chunk_at(16383).unwrap().offset, 0);
    assert_eq!(hashes.chunk_at(16384).unwrap().offset, 16384);
    assert_eq!(hashes.chunk_at(20479).unwrap().offset, 16384);
    assert!(hashes.chunk_at(20480).is_none());
}
