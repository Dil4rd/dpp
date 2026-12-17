//! Unit tests for the parent module, split out of `lib.rs` for size.

use super::*;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

fn header(compression_type: u32, size: u64) -> Vec<u8> {
    let mut v = MAGIC.to_le_bytes().to_vec();
    v.extend_from_slice(&compression_type.to_le_bytes());
    v.extend_from_slice(&size.to_le_bytes());
    v
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// Payload that zlib will not shrink, so a real writer would store it.
fn incompressible(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(37) ^ (i >> 3)) as u8)
        .collect()
}

#[test]
fn classifies_xattrs() {
    // The header attribute is machinery whether or not the caller has
    // established that the file is compressed.
    assert_eq!(classify_xattr(XATTR_NAME, true), XattrKind::Compression);
    assert_eq!(classify_xattr(XATTR_NAME, false), XattrKind::Compression);

    // The resource fork is machinery only on a compressed file; on an
    // uncompressed one it holds user data.
    assert_eq!(
        classify_xattr(RESOURCE_FORK_XATTR_NAME, true),
        XattrKind::Compression
    );
    assert_eq!(
        classify_xattr(RESOURCE_FORK_XATTR_NAME, false),
        XattrKind::User
    );

    for name in ["com.apple.quarantine", "com.apple.FinderInfo", ""] {
        assert_eq!(classify_xattr(name, true), XattrKind::User, "{name}");
        assert_eq!(classify_xattr(name, false), XattrKind::User, "{name}");
    }
}

#[test]
fn rejects_foreign_attribute() {
    let attr = vec![0u8; HEADER_SIZE];
    assert!(matches!(
        Header::parse(&attr),
        Err(CmpfsError::InvalidMagic(0))
    ));
}

#[test]
fn rejects_short_attribute() {
    let attr = header(3, 10);
    assert!(matches!(
        Header::parse(&attr[..12]),
        Err(CmpfsError::Truncated { .. })
    ));
}

#[test]
fn parses_header() {
    let h = Header::parse(&header(4, 1 << 20)).unwrap();
    assert_eq!(h.compression_type, 4);
    assert_eq!(h.uncompressed_size, 1 << 20);
    assert_eq!(h.storage(), Storage::ResourceFork);
}

#[test]
fn classifies_storage() {
    let storage = |t| Header::parse(&header(t, 0)).unwrap().storage();
    for t in [1, 3, 7, 9, 11, 13] {
        assert_eq!(storage(t), Storage::Xattr, "type {t}");
    }
    for t in [4, 8, 10, 12, 14] {
        assert_eq!(storage(t), Storage::ResourceFork, "type {t}");
    }
    assert_eq!(storage(0x8000_0001), Storage::Dataless);
    assert_eq!(storage(0x8000_0002), Storage::Dataless);
    assert_eq!(storage(2), Storage::Unknown);
    assert_eq!(storage(99), Storage::Unknown);
}

#[test]
fn type_1_is_verbatim() {
    let mut attr = header(1, 5);
    attr.extend_from_slice(b"hello");
    assert_eq!(decompress(&attr, None).unwrap(), b"hello");
}

#[test]
fn type_3_inline_zlib() {
    let data = b"the quick brown fox".repeat(20);
    let mut attr = header(3, data.len() as u64);
    attr.extend_from_slice(&zlib(&data));
    assert_eq!(decompress(&attr, None).unwrap(), data);
}

#[test]
fn type_3_inline_stored() {
    let data = incompressible(64);
    let mut attr = header(3, data.len() as u64);
    attr.push(0xff);
    attr.extend_from_slice(&data);
    assert_eq!(decompress(&attr, None).unwrap(), data);
}

#[test]
fn type_7_inline_stored() {
    let data = incompressible(32);
    let mut attr = header(7, data.len() as u64);
    attr.push(0x06);
    attr.extend_from_slice(&data);
    assert_eq!(decompress(&attr, None).unwrap(), data);
}

/// Exercises the compressed LZVN branch, not just the stored marker. No
/// Rust LZVN encoder exists, so the stream is hand-built: opcode `0xe5`
/// emits five literals, `0x06` ends the stream, and the trailing zeros
/// stand in for the padding macOS leaves after every block.
#[test]
fn type_7_inline_lzvn() {
    let mut attr = header(7, 5);
    attr.extend_from_slice(&[
        0xe5, b'h', b'e', b'l', b'l', b'o', 0x06, 0, 0, 0, 0, 0, 0, 0,
    ]);
    assert_eq!(decompress(&attr, None).unwrap(), b"hello");
}

#[test]
fn type_9_requires_its_marker() {
    let mut attr = header(9, 3);
    attr.push(0x00);
    attr.extend_from_slice(b"abc");
    assert!(matches!(
        decompress(&attr, None),
        Err(CmpfsError::CorruptedData(_))
    ));

    let mut attr = header(9, 3);
    attr.push(0xCC);
    attr.extend_from_slice(b"abc");
    assert_eq!(decompress(&attr, None).unwrap(), b"abc");
}

#[test]
fn type_11_inline_lzfse() {
    let data = b"lzfse round trip ".repeat(500);
    let mut encoded = Vec::new();
    lzfse_rust::encode_bytes(&data, &mut encoded).unwrap();
    let mut attr = header(11, data.len() as u64);
    attr.extend_from_slice(&encoded);
    assert_eq!(decompress(&attr, None).unwrap(), data);
}

#[test]
fn declared_size_must_match() {
    let data = b"exactly nineteen ch";
    let mut attr = header(3, data.len() as u64 + 1);
    attr.extend_from_slice(&zlib(data));
    assert!(matches!(
        decompress(&attr, None),
        Err(CmpfsError::CorruptedData(_))
    ));
}

#[test]
fn reports_unsupported_and_dataless_apart() {
    assert!(matches!(
        decompress(&header(15, 0), None),
        Err(CmpfsError::Unsupported(15))
    ));
    assert!(matches!(
        decompress(&header(0x8000_0002, 0), None),
        Err(CmpfsError::Dataless(_))
    ));
}

#[test]
fn resource_fork_must_be_supplied() {
    assert!(matches!(
        decompress(&header(4, 10), None),
        Err(CmpfsError::MissingResourceFork(4))
    ));
}

/// Build a type 4 fork the way libarchive's `hfs_write_resource_fork_header`
/// does: 256-byte header, big-endian resource length, then the block table.
fn zlib_fork(blocks: &[Vec<u8>]) -> Vec<u8> {
    let table_len = 4 + blocks.len() * 8;
    let mut table = (blocks.len() as u32).to_le_bytes().to_vec();
    let mut body = Vec::new();
    for block in blocks {
        table.extend_from_slice(&((table_len + body.len()) as u32).to_le_bytes());
        table.extend_from_slice(&(block.len() as u32).to_le_bytes());
        body.extend_from_slice(block);
    }

    let mut fork = 256u32.to_be_bytes().to_vec();
    fork.resize(256, 0);
    fork.extend_from_slice(&((table_len + body.len()) as u32).to_be_bytes());
    fork.extend_from_slice(&table);
    fork.extend_from_slice(&body);
    fork
}

#[test]
fn type_4_resource_fork_zlib() {
    let data: Vec<u8> = (0..BLOCK_SIZE + 1000).map(|i| (i % 251) as u8).collect();
    let blocks: Vec<Vec<u8>> = data.chunks(BLOCK_SIZE).map(zlib).collect();
    assert_eq!(blocks.len(), 2);

    let attr = header(4, data.len() as u64);
    let fork = zlib_fork(&blocks);
    assert_eq!(decompress(&attr, Some(&fork)).unwrap(), data);
}

#[test]
fn type_4_mixes_stored_and_compressed_blocks() {
    let mut data = vec![0u8; BLOCK_SIZE];
    data.extend_from_slice(&incompressible(500));

    let mut stored = vec![0xff];
    stored.extend_from_slice(&data[BLOCK_SIZE..]);
    let blocks = vec![zlib(&data[..BLOCK_SIZE]), stored];

    let attr = header(4, data.len() as u64);
    assert_eq!(decompress(&attr, Some(&zlib_fork(&blocks))).unwrap(), data);
}

#[test]
fn type_4_block_count_must_match_size() {
    let data = vec![7u8; 100];
    let attr = header(4, (data.len() + BLOCK_SIZE) as u64);
    let fork = zlib_fork(&[zlib(&data)]);
    assert!(matches!(
        decompress(&attr, Some(&fork)),
        Err(CmpfsError::CorruptedData(_))
    ));
}

/// Build a type 8/10/12 fork: a table of little-endian offsets at the
/// start, each block running to the next offset.
fn offset_fork(blocks: &[Vec<u8>]) -> Vec<u8> {
    let table_len = (blocks.len() + 1) * 4;
    let mut table = Vec::new();
    let mut body = Vec::new();
    for block in blocks {
        table.extend_from_slice(&((table_len + body.len()) as u32).to_le_bytes());
        body.extend_from_slice(block);
    }
    table.extend_from_slice(&((table_len + body.len()) as u32).to_le_bytes());
    table.extend_from_slice(&body);
    table
}

#[test]
fn type_8_resource_fork_stored() {
    let data: Vec<u8> = (0..BLOCK_SIZE + 7).map(|i| (i % 97) as u8).collect();
    let blocks: Vec<Vec<u8>> = data
        .chunks(BLOCK_SIZE)
        .map(|c| {
            let mut b = vec![0x06];
            b.extend_from_slice(c);
            b
        })
        .collect();

    let attr = header(8, data.len() as u64);
    assert_eq!(
        decompress(&attr, Some(&offset_fork(&blocks))).unwrap(),
        data
    );
}

#[test]
fn type_12_resource_fork_lzfse() {
    let data: Vec<u8> = b"lzfse in a resource fork ".repeat(4000);
    let blocks: Vec<Vec<u8>> = data
        .chunks(BLOCK_SIZE)
        .map(|c| {
            let mut out = Vec::new();
            lzfse_rust::encode_bytes(c, &mut out).unwrap();
            out
        })
        .collect();
    assert!(blocks.len() > 1);

    let attr = header(12, data.len() as u64);
    assert_eq!(
        decompress(&attr, Some(&offset_fork(&blocks))).unwrap(),
        data
    );
}

#[test]
fn rejects_backwards_offsets() {
    let mut fork = 8u32.to_le_bytes().to_vec();
    fork.extend_from_slice(&4u32.to_le_bytes());
    fork.extend_from_slice(&[0u8; 16]);
    assert!(matches!(
        decompress(&header(8, 10), Some(&fork)),
        Err(CmpfsError::CorruptedData(_))
    ));
}

#[test]
fn rejects_oversized_block() {
    let mut fork = 8u32.to_le_bytes().to_vec();
    fork.extend_from_slice(&((8 + BLOCK_SIZE + 2) as u32).to_le_bytes());
    fork.resize(8 + BLOCK_SIZE + 2, 0);
    assert!(matches!(
        decompress(&header(8, 10), Some(&fork)),
        Err(CmpfsError::CorruptedData(_))
    ));
}

#[test]
fn rejects_block_past_end_of_fork() {
    let fork = zlib_fork(&[vec![0xff, 1, 2, 3]]);
    let attr = header(4, 1000);
    assert!(matches!(
        decompress(&attr, Some(&fork[..fork.len() - 2])),
        Err(CmpfsError::TruncatedResourceFork { .. } | CmpfsError::CorruptedData(_))
    ));
}

/// A crafted inline header declaring a huge `uncompressed_size` must fail, not
/// try to allocate (or zero-fill) that many bytes. Without the prealloc cap the
/// LZVN path's `vec![0u8; uncompressed_size]` would abort the process.
#[test]
fn rejects_huge_inline_lzvn_without_allocating() {
    let mut attr = header(7, u64::MAX);
    attr.push(0x00); // not the 0x06 stored-data marker, so it reaches the decoder
    assert!(decompress(&attr, None).is_err());
}

/// Same for the inline zlib path, whose `Vec::with_capacity(uncompressed_size)`
/// would otherwise reserve gigabytes up front.
#[test]
fn rejects_huge_inline_zlib_without_allocating() {
    let mut attr = header(3, u64::MAX);
    attr.push(0x08); // low nibble != 0xf, so it reaches the zlib decoder
    assert!(decompress(&attr, None).is_err());
}

/// The LZVN output buffer is capped by the payload length times
/// `LZVN_MAX_EXPANSION`. A stream made almost entirely of the densest opcode
/// must still fit, or the cap would reject real data.
#[test]
fn lzvn_expansion_cap_fits_the_densest_stream() {
    let repeats = 100;
    // One literal, then a 3-byte match at distance 1 to set the distance,
    // then large matches (0xf0, 255 + 16 bytes each) reusing it, then EOS.
    let mut stream = vec![0xe1, b'a', 0x00, 0x01];
    for _ in 0..repeats {
        stream.extend_from_slice(&[0xf0, 0xff]);
    }
    stream.push(0x06);
    let expected = vec![b'a'; 1 + 3 + 271 * repeats];
    assert!(
        expected.len() > stream.len() * 130,
        "stream must be near the bound"
    );

    let mut attr = header(7, expected.len() as u64);
    attr.extend_from_slice(&stream);
    assert_eq!(decompress(&attr, None).unwrap(), expected);
}

// --- LZBITMAP, types 13 and 14 ---------------------------------------------

/// A libzbitmap reference stream (MIT; licence beside it) and what it decodes
/// to.
const ZBM: &[u8] = include_bytes!("../tests/data/libzbitmap/004-compressed");
const ZBM_ORIGINAL: &[u8] = include_bytes!("../tests/data/libzbitmap/004-original");

fn zbm_attr(size: u64, payload: &[u8]) -> Vec<u8> {
    let mut attr = header(13, size);
    attr.extend_from_slice(payload);
    attr
}

#[test]
fn type_13_inline_lzbitmap() {
    let attr = zbm_attr(ZBM_ORIGINAL.len() as u64, ZBM);
    assert_eq!(decompress(&attr, None).unwrap(), ZBM_ORIGINAL);
}

#[test]
fn type_13_ignores_slack_after_the_end_chunk() {
    for slack in [&[0u8; 40][..], &[0xA5; 3], b"ZBM\x09stale"] {
        let payload = [ZBM, slack].concat();
        let attr = zbm_attr(ZBM_ORIGINAL.len() as u64, &payload);
        assert_eq!(decompress(&attr, None).unwrap(), ZBM_ORIGINAL);
    }
}

#[test]
fn type_13_stored_marker() {
    let attr = zbm_attr(5, b"\xffhello");
    assert_eq!(decompress(&attr, None).unwrap(), b"hello");
}

#[test]
fn type_13_rejects_truncated_stream() {
    for cut in [1, 6, ZBM.len() / 2, ZBM.len() - 1] {
        let attr = zbm_attr(ZBM_ORIGINAL.len() as u64, &ZBM[..cut]);
        assert!(
            matches!(decompress(&attr, None), Err(CmpfsError::Decompression(_))),
            "cut at {cut}"
        );
    }
}

#[test]
fn type_13_rejects_wrong_decoded_size() {
    let n = ZBM_ORIGINAL.len() as u64;
    for size in [n + 1, n - 1] {
        assert!(
            matches!(
                decompress(&zbm_attr(size, ZBM), None),
                Err(CmpfsError::CorruptedData(_))
            ),
            "declared {size}"
        );
    }
}

#[test]
fn type_13_rejects_foreign_payload_oversize_and_empty() {
    assert!(matches!(
        decompress(&zbm_attr(4, b"not a stream"), None),
        Err(CmpfsError::Decompression(_))
    ));
    assert!(matches!(
        decompress(&header(13, BLOCK_SIZE as u64 + 1), None),
        Err(CmpfsError::CorruptedData(_))
    ));
    assert!(matches!(
        decompress(&header(13, 0), None),
        Err(CmpfsError::Truncated { .. })
    ));
}

#[test]
fn type_13_huge_declared_size_is_bounded() {
    assert!(decompress(&zbm_attr(u64::MAX, ZBM), None).is_err());
}

#[test]
fn type_14_resource_fork() {
    // Block 0 is a full 64 KiB stored behind the marker; block 1 is the
    // compressed reference stream.
    let full: Vec<u8> = (0..BLOCK_SIZE).map(|i| (i % 251) as u8).collect();
    let block0 = [&[0xff][..], &full].concat();
    let data = [&full[..], ZBM_ORIGINAL].concat();
    let attr = header(14, data.len() as u64);

    let fork = offset_fork(&[block0.clone(), ZBM.to_vec()]);
    assert_eq!(decompress(&attr, Some(&fork)).unwrap(), data);

    // Apple leaves 33 to 614 bytes of slack after every stream, inside the
    // extent its offset table gives the block; zeros or stale bytes.
    for slack in [vec![0; 33], (0..614).map(|i| (i * 7) as u8).collect()] {
        let padded = [ZBM.to_vec(), slack].concat();
        let fork = offset_fork(&[block0.clone(), padded]);
        assert_eq!(decompress(&attr, Some(&fork)).unwrap(), data);
    }
}

#[test]
fn type_14_stored_block() {
    let block = [&[0xff][..], ZBM_ORIGINAL].concat();
    let attr = header(14, ZBM_ORIGINAL.len() as u64);
    let fork = offset_fork(&[block]);
    assert_eq!(decompress(&attr, Some(&fork)).unwrap(), ZBM_ORIGINAL);
}

#[test]
fn type_14_rejects_truncated_stream() {
    let attr = header(14, ZBM_ORIGINAL.len() as u64);
    let fork = offset_fork(&[ZBM[..ZBM.len() - 3].to_vec()]);
    assert!(matches!(
        decompress(&attr, Some(&fork)),
        Err(CmpfsError::Decompression(_))
    ));
}

#[test]
fn type_14_rejects_wrong_decoded_size() {
    let n = ZBM_ORIGINAL.len() as u64;
    for size in [n + 1, n - 1] {
        let fork = offset_fork(&[ZBM.to_vec()]);
        assert!(
            matches!(
                decompress(&header(14, size), Some(&fork)),
                Err(CmpfsError::CorruptedData(_))
            ),
            "declared {size}"
        );
    }
}

#[test]
fn type_14_rejects_offsets_out_of_bounds() {
    let attr = header(14, ZBM_ORIGINAL.len() as u64);
    let good = offset_fork(&[ZBM.to_vec()]);

    // The last block runs past the end of the fork.
    assert!(matches!(
        decompress(&attr, Some(&good[..good.len() - 1])),
        Err(CmpfsError::TruncatedResourceFork { .. })
    ));
    // The end offset points outside the fork.
    let mut far = good.clone();
    far[4..8].copy_from_slice(&0x4000u32.to_le_bytes());
    assert!(matches!(
        decompress(&attr, Some(&far)),
        Err(CmpfsError::TruncatedResourceFork { .. })
    ));
    // Offsets that run backwards.
    let mut back = good.clone();
    back[0..4].copy_from_slice(&0x4000u32.to_le_bytes());
    assert!(matches!(
        decompress(&attr, Some(&back)),
        Err(CmpfsError::CorruptedData(_))
    ));
    // A table cut short.
    assert!(matches!(
        decompress(&attr, Some(&good[..6])),
        Err(CmpfsError::Truncated { .. })
    ));
}
