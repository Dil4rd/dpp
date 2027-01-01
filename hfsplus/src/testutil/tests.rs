//! Unit tests for the parent module, split out of `testutil.rs` for size.

use super::*;
use crate::{EntryKind, HfsVolume};
#[cfg(feature = "decmpfs")]
use crate::{XattrEntry, XattrKind};
use std::io::Cursor;

fn make_test_image() -> Vec<u8> {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file("hello.txt", b"Hello, World!\n", 0o644)
        .add_file("test.pkg", b"FAKE_PKG_DATA", 0o644);
    builder.build()
}

#[test]
fn test_synthetic_volume_header() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let vol = HfsVolume::open(cursor).unwrap();
    let hdr = vol.volume_header();

    assert!(hdr.is_hfsx);
    assert_eq!(hdr.signature, 0x4858);
    assert_eq!(hdr.version, 5);
    assert_eq!(hdr.block_size, 4096);
    assert_eq!(hdr.file_count, 2);
    assert_eq!(hdr.folder_count, 1);
}

#[test]
fn test_synthetic_list_root() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let entries = vol.list_directory("/").unwrap();
    let names: Vec<String> = entries.iter().map(|e| e.name_str().unwrap()).collect();
    assert_eq!(names, vec!["hello.txt", "test.pkg"]);

    assert_eq!(entries[0].kind, EntryKind::File);
    assert_eq!(entries[0].size, 14);
    assert_eq!(entries[1].kind, EntryKind::File);
    assert_eq!(entries[1].size, 13);
}

#[test]
fn test_list_directory_records_match_list_directory() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let records = crate::catalog::list_directory_records(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        crate::catalog::CNID_ROOT_FOLDER,
    )
    .unwrap();
    let entries = vol.list_directory("/").unwrap();

    assert_eq!(records.len(), entries.len());
    for (r, entry) in records.iter().zip(&entries) {
        assert_eq!(r.name, entry.name);
        let crate::catalog::CatalogRecord::File(f) = &r.record else {
            panic!("{:04X?} is not a file record", r.name);
        };
        assert_eq!(f.file_id, entry.cnid);
        assert_eq!(f.data_fork.logical_size, entry.size);
        // What a DirEntry does not carry.
        assert_eq!(f.permissions.file_mode, 0o100644);
    }
}

#[test]
fn test_synthetic_read_file() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let data = vol.read_file("/hello.txt").unwrap();
    assert_eq!(data, b"Hello, World!\n");

    let data = vol.read_file("/test.pkg").unwrap();
    assert_eq!(data, b"FAKE_PKG_DATA");
}

#[test]
fn test_read_file_rejects_a_fork_that_ends_early() {
    // The fork claims 1 MiB but only one block is allocated, as happens
    // when an extent chain is damaged or its overflow records are lost.
    // Returning the short buffer would be indistinguishable from a
    // complete 1 MiB file that happens to end in zeros.
    let mut builder = HfsPlusImageBuilder::new();
    builder.add_file_with_declared_size("short.bin", b"only this much", 0o644, 1024 * 1024);
    let cursor = Cursor::new(builder.build());
    let mut vol = HfsVolume::open(cursor).unwrap();

    let err = vol.read_file("/short.bin").unwrap_err();
    assert!(
        matches!(err, crate::HfsPlusError::CorruptedData(_)),
        "expected CorruptedData, got {err:?}"
    );
    let message = err.to_string();
    assert!(message.contains("1048576"), "got {message:?}");
    assert!(message.contains("short.bin"), "got {message:?}");
}

#[test]
fn test_read_file_to_still_reports_the_partial_count() {
    // read_file_to keeps the streaming contract: it hands back what it
    // recovered plus the count, so a caller can compare against the
    // declared size itself. Only read_file, whose Vec<u8> cannot express
    // partiality, treats the shortfall as an error.
    let mut builder = HfsPlusImageBuilder::new();
    builder.add_file_with_declared_size("short.bin", b"only this much", 0o644, 1024 * 1024);
    let cursor = Cursor::new(builder.build());
    let mut vol = HfsVolume::open(cursor).unwrap();

    let mut buf = Vec::new();
    let bytes_read = vol.read_file_to("/short.bin", &mut buf).unwrap();
    assert_eq!(bytes_read, buf.len() as u64);
    assert!(bytes_read < 1024 * 1024);
    assert!(buf.starts_with(b"only this much"));
}

#[test]
fn test_synthetic_walk() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let entries = vol.walk().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path_str().unwrap(), "/hello.txt");
    assert_eq!(entries[1].path_str().unwrap(), "/test.pkg");
}

#[test]
fn test_synthetic_stat() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let stat = vol.stat("/hello.txt").unwrap();
    assert_eq!(stat.kind, EntryKind::File);
    assert_eq!(stat.size, 14);
    assert_eq!(stat.permissions.mode, 0o100644);
    assert_eq!(stat.data_fork_extents, 1);
    assert_eq!(stat.resource_fork_size, 0);

    let root_stat = vol.stat("/").unwrap();
    assert_eq!(root_stat.kind, EntryKind::Directory);
}

#[test]
fn test_ignorable_only_name_is_not_found() {
    let mut image = make_test_image();
    // Case-insensitive HFS+: signature "H+", version 4. The names are lower
    // case, so the builder's catalog order holds.
    image[1024..1028].copy_from_slice(&[b'H', b'+', 0, 4]);
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    assert!(vol.exists("/hello.txt").unwrap());
    assert!(!vol.exists("/\u{FEFF}").unwrap());
}

#[test]
fn test_synthetic_exists() {
    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    assert!(vol.exists("/hello.txt").unwrap());
    assert!(vol.exists("/test.pkg").unwrap());
    assert!(!vol.exists("/nonexistent").unwrap());
}

#[test]
fn test_synthetic_empty_file() {
    let mut builder = HfsPlusImageBuilder::new();
    builder.add_file("empty.txt", b"", 0o644);
    let image = builder.build();

    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let entries = vol.list_directory("/").unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name_str().unwrap(), "empty.txt");
    assert_eq!(entries[0].size, 0);

    let data = vol.read_file("/empty.txt").unwrap();
    assert!(data.is_empty());
}

#[test]
fn test_synthetic_large_file() {
    // File spanning 2 blocks
    let content = vec![0xAB; 5000];
    let mut builder = HfsPlusImageBuilder::new();
    builder.add_file("large.bin", &content, 0o755);
    let image = builder.build();

    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let data = vol.read_file("/large.bin").unwrap();
    assert_eq!(data.len(), 5000);
    assert_eq!(data, content);

    let stat = vol.stat("/large.bin").unwrap();
    assert_eq!(stat.permissions.mode, 0o100755);
}

// -----------------------------------------------------------------
// decmpfs
//
// These use decmpfs's stored-block form (the `0xff` / `0x06` markers)
// rather than a real codec: what they exercise is the HFS+ plumbing —
// attribute lookup, resource-fork read, block table — while `cmpfs`
// covers the codecs against synthetic streams of its own. It also keeps
// hfsplus free of a compressor dependency.
// -----------------------------------------------------------------

/// A `com.apple.decmpfs` attribute: magic, type, uncompressed size.
#[cfg(feature = "decmpfs")]
fn decmpfs_attr(compression_type: u32, size: u64, payload: &[u8]) -> Vec<u8> {
    let mut attr = 0x636d_7066u32.to_le_bytes().to_vec();
    attr.extend_from_slice(&compression_type.to_le_bytes());
    attr.extend_from_slice(&size.to_le_bytes());
    attr.extend_from_slice(payload);
    attr
}

/// A type 4 resource fork: 256-byte header holding the offset to the
/// resource data, its big-endian length, then the block table.
#[cfg(feature = "decmpfs")]
fn decmpfs_resource_fork(blocks: &[Vec<u8>]) -> Vec<u8> {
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

#[cfg(feature = "decmpfs")]
#[test]
fn test_decmpfs_inline_is_decompressed() {
    let content = b"contents of a compressed file";
    let mut payload = vec![0xff];
    payload.extend_from_slice(content);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "small.txt",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(3, content.len() as u64, &payload),
            )],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    assert_eq!(vol.read_file("/small.txt").unwrap(), content);

    let mut streamed = Vec::new();
    assert_eq!(
        vol.read_file_to("/small.txt", &mut streamed).unwrap(),
        content.len() as u64
    );
    assert_eq!(streamed, content);
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_decmpfs_resource_fork_is_decompressed() {
    // Two blocks, so the block table is actually walked.
    let content: Vec<u8> = (0..70_000).map(|i| (i % 251) as u8).collect();
    let blocks: Vec<Vec<u8>> = content
        .chunks(0x1_0000)
        .map(|chunk| {
            let mut block = vec![0xff];
            block.extend_from_slice(chunk);
            block
        })
        .collect();
    assert_eq!(blocks.len(), 2);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "big.bin",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(4, content.len() as u64, &[]),
            )],
            &decmpfs_resource_fork(&blocks),
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    assert_eq!(vol.read_file("/big.bin").unwrap(), content);
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_stat_reports_the_decompressed_size() {
    let content = b"nineteen characters";
    let mut payload = vec![0xff];
    payload.extend_from_slice(content);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "c.txt",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(3, content.len() as u64, &payload),
            )],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .add_file("plain.txt", b"plain", 0o644)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    // The data fork is empty, so an uncompressed read would report 0.
    let stat = vol.stat("/c.txt").unwrap();
    assert_eq!(stat.size, content.len() as u64);
    let compression = stat.compression.expect("file is compressed");
    assert_eq!(compression.compression_type, 3);
    assert_eq!(compression.uncompressed_size, content.len() as u64);

    let stat = vol.stat("/plain.txt").unwrap();
    assert_eq!(stat.size, 5);
    assert!(stat.compression.is_none());
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_list_directory_and_walk_agree_with_stat() {
    // A compressed file's data fork is empty, so a listing that reports the
    // raw fork would say 0 where stat says the decompressed size.
    let content = b"nineteen characters";
    let mut payload = vec![0xff];
    payload.extend_from_slice(content);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "c.txt",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(3, content.len() as u64, &payload),
            )],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .add_file("plain.txt", b"plain", 0o644)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    for entry in vol.list_directory("/").unwrap() {
        let name = entry.name_str().unwrap();
        let stat = vol.stat(&format!("/{name}")).unwrap();
        assert_eq!(entry.size, stat.size, "{name}");
        assert_eq!(entry.kind, stat.kind, "{name}");
    }
    for walked in vol.walk().unwrap() {
        let path = walked.path_str().unwrap();
        let stat = vol.stat(&path).unwrap();
        assert_eq!(walked.entry.size, stat.size, "{path}");
        assert_eq!(walked.entry.kind, stat.kind, "{path}");
    }
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_compression_attributes_are_classified_apart() {
    let content = b"compressed body";
    let mut payload = vec![0xff];
    payload.extend_from_slice(content);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "c.txt",
            b"",
            0o644,
            &[
                (
                    "com.apple.decmpfs",
                    &decmpfs_attr(3, content.len() as u64, &payload),
                ),
                ("com.apple.quarantine", b"0081;deadbeef;Safari;"),
            ],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let attrs = vol.list_xattrs("/c.txt").unwrap();

    // Nothing is hidden: both are still reported, but only one is
    // machinery, and the user attribute is unaffected by the file being
    // compressed.
    assert_eq!(attrs.len(), 2);
    let kind = |name: &str| {
        attrs
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("{name} missing"))
            .kind
    };
    assert_eq!(kind("com.apple.decmpfs"), XattrKind::Compression);
    assert_eq!(kind("com.apple.quarantine"), XattrKind::User);
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_open_file_rejects_a_compressed_file() {
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "c.txt",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(3, 2, &[0xff, b'h', b'i']),
            )],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    // Streaming the data fork would succeed and yield nothing.
    assert!(vol.open_file("/c.txt").is_err());
}

#[cfg(feature = "decmpfs")]
#[test]
fn test_read_and_list_extended_attributes() {
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "tagged.txt",
            b"body",
            0o644,
            &[
                ("com.apple.quarantine", b"0081;deadbeef;Safari;"),
                ("com.apple.metadata:kMDItemWhereFroms", b"bplist00"),
            ],
            b"",
        )
        .add_file("bare.txt", b"body", 0o644)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    assert_eq!(
        vol.get_xattr("/tagged.txt", "com.apple.quarantine")
            .unwrap(),
        Some(b"0081;deadbeef;Safari;".to_vec())
    );
    assert_eq!(
        vol.get_xattr("/tagged.txt", "com.apple.absent").unwrap(),
        None
    );

    // Sorted by the 16-bit binary name comparison, so "metadata:" first.
    // Neither attribute is compression machinery on an uncompressed file.
    assert_eq!(
        vol.list_xattrs("/tagged.txt").unwrap(),
        vec![
            XattrEntry {
                name: "com.apple.metadata:kMDItemWhereFroms".to_string(),
                kind: XattrKind::User,
            },
            XattrEntry {
                name: "com.apple.quarantine".to_string(),
                kind: XattrKind::User,
            },
        ]
    );
    assert!(vol.list_xattrs("/bare.txt").unwrap().is_empty());

    // An uncompressed file is unaffected by any of this.
    assert_eq!(vol.read_file("/tagged.txt").unwrap(), b"body");
}

#[test]
fn test_synthetic_open_file_streaming() {
    use std::io::Read;

    let image = make_test_image();
    let cursor = Cursor::new(image);
    let mut vol = HfsVolume::open(cursor).unwrap();

    let mut reader = vol.open_file("/hello.txt").unwrap();
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, b"Hello, World!\n");
}

#[test]
fn read_file_honors_max_in_memory() {
    use crate::HfsPlusError;
    let image = make_test_image();
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    // "Hello, World!\n" is 14 bytes; a 4-byte limit must reject it up front.
    vol.set_max_in_memory(Some(4));
    let err = vol.read_file("/hello.txt").unwrap_err();
    assert!(
        matches!(err, HfsPlusError::OutputTooLarge { .. }),
        "{err:?}"
    );

    // A generous limit still reads the file.
    vol.set_max_in_memory(Some(1 << 20));
    assert_eq!(vol.read_file("/hello.txt").unwrap(), b"Hello, World!\n");
}

// -----------------------------------------------------------------
// Crafted damage. Each image below is a valid builder image with one
// structure rewritten so a reader trusting it would recurse, loop or
// return the wrong bytes. All of them must fail with an error instead.
// -----------------------------------------------------------------

/// Byte offset of `extentsFile` within the volume header, which starts at
/// 1024: 112 bytes of scalar fields, then `allocationFile` (80 bytes).
const VH_EXTENTS_FILE: usize = 1024 + 112 + 80;

/// Catalog leaf (node 1 of the catalog fork) and Attributes leaf (node 1 of
/// the attributes fork), as `HfsPlusImageBuilder` lays them out.
const CATALOG_LEAF_BLOCK: usize = 3;
const ATTRIBUTES_LEAF_BLOCK: usize = 5;

fn block_mut(image: &mut [u8], block: usize) -> &mut [u8] {
    &mut image[block * BLOCK_SIZE..(block + 1) * BLOCK_SIZE]
}

fn set_forward_link(image: &mut [u8], block: usize, link: u32) {
    block_mut(image, block)[0..4].copy_from_slice(&link.to_be_bytes());
}

/// Append one block filled with `byte` and return its block number.
fn append_block(image: &mut Vec<u8>, byte: u8) -> u32 {
    let block = (image.len() / BLOCK_SIZE) as u32;
    image.resize(image.len() + BLOCK_SIZE, byte);
    block
}

/// Eight extent descriptors, the first ones from `extents`.
fn push_extent_record(buf: &mut Vec<u8>, extents: &[(u32, u32)]) {
    for i in 0..8 {
        let (start, count) = extents.get(i).copied().unwrap_or((0, 0));
        push_u32(buf, start);
        push_u32(buf, count);
    }
}

/// `HFSPlusExtentKey` (keyLength 10) followed by an eight-entry extent record.
fn extent_record(file_id: u32, fork_type: u8, start_block: u32, extents: &[(u32, u32)]) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u16(&mut buf, 10);
    buf.push(fork_type);
    buf.push(0);
    push_u32(&mut buf, file_id);
    push_u32(&mut buf, start_block);
    push_extent_record(&mut buf, extents);
    buf
}

/// Replace the empty Extents Overflow B-tree with one leaf of `records`, in
/// two blocks appended to the image.
fn install_extents_tree(image: &mut Vec<u8>, records: &[Vec<u8>]) {
    let header = append_block(image, 0);
    append_block(image, 0);
    let offset = header as usize * BLOCK_SIZE;
    write_btree_header_node(image, offset, 1, records.len() as u32, 10, 0);
    write_leaf_node(image, offset + BLOCK_SIZE, records);

    let mut fork = Vec::new();
    push_fork_data(&mut fork, 2 * BLOCK_SIZE as u64, 2, header, 2);
    image[VH_EXTENTS_FILE..VH_EXTENTS_FILE + fork.len()].copy_from_slice(&fork);
}

/// A volume whose catalog leaf is replaced by `records`.
fn with_catalog_records(records: &[Vec<u8>]) -> Vec<u8> {
    let mut image = HfsPlusImageBuilder::new().build();
    block_mut(&mut image, CATALOG_LEAF_BLOCK).fill(0);
    write_leaf_node(&mut image, CATALOG_LEAF_BLOCK * BLOCK_SIZE, records);
    image
}

fn root_records(valence: u32) -> Vec<Vec<u8>> {
    vec![
        build_catalog_entry(
            CNID_ROOT_PARENT,
            "TestVolume",
            &build_folder_record(CNID_ROOT_FOLDER, valence, 0o040755),
        ),
        build_catalog_entry(
            CNID_ROOT_FOLDER,
            "",
            &build_thread_record(RECORD_TYPE_FOLDER_THREAD, CNID_ROOT_PARENT, "TestVolume"),
        ),
    ]
}

#[test]
fn walk_rejects_a_folder_that_contains_itself() {
    use crate::HfsPlusError;
    // Root (CNID 2) lists a child folder whose ID is 2 again. Following it
    // recursed until the stack overflowed, an abort no caller can catch.
    let mut records = root_records(1);
    records.push(build_catalog_entry(
        CNID_ROOT_FOLDER,
        "loop",
        &build_folder_record(CNID_ROOT_FOLDER, 1, 0o040755),
    ));
    let image = with_catalog_records(&records);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let err = vol.walk().unwrap_err();
    assert!(matches!(err, HfsPlusError::CorruptedData(_)), "{err:?}");
}

#[test]
fn walk_still_visits_nested_folders_in_order() {
    // The cycle check must not change what a valid tree yields, or its order.
    let mut records = root_records(2);
    records.extend([
        build_catalog_entry(CNID_ROOT_FOLDER, "a", &build_folder_record(16, 1, 0o040755)),
        build_catalog_entry(CNID_ROOT_FOLDER, "z", &build_folder_record(18, 0, 0o040755)),
        build_catalog_entry(16, "b", &build_folder_record(17, 0, 0o040755)),
    ]);
    let image = with_catalog_records(&records);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let paths: Vec<String> = vol
        .walk()
        .unwrap()
        .into_iter()
        .map(|e| e.path_str().unwrap())
        .collect();
    assert_eq!(paths, ["/a", "/a/b", "/z"]);
}

#[test]
fn nested_folder_with_slash_round_trips() {
    // Folder "x/y" (16) holds folder "in" (17). Its path is "/x:y", and
    // listing and stat by that path reach it rather than looking for "x".
    let mut records = root_records(1);
    records.extend([
        build_catalog_entry(
            CNID_ROOT_FOLDER,
            "x/y",
            &build_folder_record(16, 1, 0o040755),
        ),
        build_catalog_entry(16, "in", &build_folder_record(17, 0, 0o040755)),
    ]);
    let image = with_catalog_records(&records);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let walked = vol.walk().unwrap();
    let paths: Vec<String> = walked.iter().map(|e| e.path_str().unwrap()).collect();
    assert_eq!(paths, ["/x:y", "/x:y/in"]);
    for entry in &walked {
        assert_eq!(
            vol.stat(&entry.path_str().unwrap()).unwrap().cnid,
            entry.entry.cnid
        );
    }
    let names: Vec<String> = vol
        .list_directory("/x:y")
        .unwrap()
        .into_iter()
        .map(|e| e.name_str().unwrap())
        .collect();
    assert_eq!(names, ["in"]);
}

#[cfg(feature = "decmpfs")]
#[test]
fn leaf_scan_rejects_a_self_linked_attributes_leaf() {
    use crate::HfsPlusError;
    // The only attributes leaf links forward to itself. The scan collected
    // the same names again on every pass, growing without bound.
    let mut image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs("f", b"x", 0o644, &[("user.tag", b"v")], b"")
        .build();
    set_forward_link(&mut image, ATTRIBUTES_LEAF_BLOCK, 1);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let err = vol.list_xattrs("/f").unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn list_directory_rejects_a_self_linked_catalog_leaf() {
    use crate::HfsPlusError;
    // Listing the last CNID reaches the end of the leaf still matching, so
    // the scan follows forward_link — back to the same leaf, forever.
    let mut image = HfsPlusImageBuilder::new()
        .add_file("f", b"x", 0o644)
        .build();
    set_forward_link(&mut image, CATALOG_LEAF_BLOCK, 1);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let err = vol.list_directory("/f").unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn descent_rejects_an_index_node_that_points_to_itself() {
    use crate::HfsPlusError;
    use crate::{btree, catalog, volume::VolumeHeader};
    // The catalog's root becomes an index node whose only record points back
    // at the root. Every lookup descended into it forever.
    let mut index_record = Vec::new();
    push_u16(&mut index_record, 6); // keyLength: parentID + empty name
    push_u32(&mut index_record, CNID_ROOT_PARENT);
    push_u16(&mut index_record, 0);
    push_u32(&mut index_record, 1); // child: this node
    let mut image = with_catalog_records(&[index_record]);
    let node = block_mut(&mut image, CATALOG_LEAF_BLOCK);
    node[8] = btree::NODE_KIND_INDEX;
    node[9] = 2; // height

    let mut vol = HfsVolume::open(Cursor::new(image.clone())).unwrap();
    let err = vol.exists("/f").unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");

    // list_directory descends through its own leaf search.
    let mut reader = Cursor::new(image);
    reader.set_position(1024);
    let header = VolumeHeader::parse(&mut reader).unwrap();
    let catalog_header =
        btree::read_btree_header(&mut reader, &header.catalog_file, header.block_size).unwrap();
    let err = catalog::list_directory(&mut reader, &header, &catalog_header, CNID_ROOT_FOLDER)
        .unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn overflow_record_without_extents_is_an_error() {
    use crate::HfsPlusError;
    // The file declares three blocks but its inline extents cover one. The
    // overflow record for the rest holds only empty extents, so the lookup
    // for block 1 returned the same nothing forever.
    let mut image = HfsPlusImageBuilder::new()
        .add_file_with_declared_size("f", &[b'A'; BLOCK_SIZE], 0o644, 3 * BLOCK_SIZE as u64)
        .build();
    install_extents_tree(&mut image, &[extent_record(CNID_FIRST_USER, 0x00, 1, &[])]);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let err = vol.read_file_to("/f", std::io::sink()).unwrap_err();
    assert!(matches!(err, HfsPlusError::CorruptedData(_)), "{err:?}");
}

#[test]
fn resource_fork_reads_its_own_overflow_extents() {
    use crate::extents::{self, FORK_TYPE_RESOURCE};
    use crate::volume::{ExtentDescriptor, ForkData, VolumeHeader};
    // Both forks of file 16 have an overflow record for block 1. The resource
    // fork must get its own, not the data fork's.
    let mut image = HfsPlusImageBuilder::new().build();
    let first = append_block(&mut image, 0xCC);
    let data_overflow = append_block(&mut image, 0xAA);
    let rsrc_overflow = append_block(&mut image, 0xBB);
    install_extents_tree(
        &mut image,
        &[
            extent_record(CNID_FIRST_USER, 0x00, 1, &[(data_overflow, 1)]),
            extent_record(CNID_FIRST_USER, 0xFF, 1, &[(rsrc_overflow, 1)]),
        ],
    );

    let mut reader = Cursor::new(image);
    reader.set_position(1024);
    let header = VolumeHeader::parse(&mut reader).unwrap();
    let extents_header =
        crate::btree::read_btree_header(&mut reader, &header.extents_file, header.block_size)
            .unwrap();
    let mut fork_extents = [ExtentDescriptor {
        start_block: 0,
        block_count: 0,
    }; 8];
    fork_extents[0] = ExtentDescriptor {
        start_block: first,
        block_count: 1,
    };
    let fork = ForkData {
        logical_size: 2 * BLOCK_SIZE as u64,
        clump_size: 0,
        total_blocks: 2,
        extents: fork_extents,
    };

    let mut out = Vec::new();
    extents::read_fork_data(
        &mut reader,
        &header,
        Some(&extents_header),
        &fork,
        CNID_FIRST_USER,
        FORK_TYPE_RESOURCE,
        &mut out,
    )
    .unwrap();
    assert_eq!(out.len(), 2 * BLOCK_SIZE);
    assert!(out[..BLOCK_SIZE].iter().all(|&b| b == 0xCC));
    assert!(
        out[BLOCK_SIZE..].iter().all(|&b| b == 0xBB),
        "read the data fork's overflow extents"
    );
}

/// An Attributes B-tree key, padded to even length.
fn attribute_key(file_id: u32, name: &str, start_block: u32) -> Vec<u8> {
    let name_bytes = encode_utf16be(name);
    let mut buf = Vec::new();
    push_u16(&mut buf, (12 + name_bytes.len()) as u16);
    push_u16(&mut buf, 0);
    push_u32(&mut buf, file_id);
    push_u32(&mut buf, start_block);
    push_u16(&mut buf, (name_bytes.len() / 2) as u16);
    buf.extend_from_slice(&name_bytes);
    if !buf.len().is_multiple_of(2) {
        buf.push(0);
    }
    buf
}

/// `kHFSPlusAttrForkData`: the value lives in `extents`, `logical_size` long.
fn attribute_fork_record(
    file_id: u32,
    name: &str,
    logical_size: u64,
    extents: &[(u32, u32)],
) -> Vec<u8> {
    let mut buf = attribute_key(file_id, name, 0);
    push_u32(&mut buf, 0x20);
    push_u32(&mut buf, 0);
    push_u64(&mut buf, logical_size);
    push_u32(&mut buf, 0); // clump size
    push_u32(&mut buf, extents.iter().map(|e| e.1).sum());
    push_extent_record(&mut buf, extents);
    buf
}

/// `kHFSPlusAttrExtents`: overflow extents of an attribute fork.
fn attribute_extents_record(
    file_id: u32,
    name: &str,
    start_block: u32,
    extents: &[(u32, u32)],
) -> Vec<u8> {
    let mut buf = attribute_key(file_id, name, start_block);
    push_u32(&mut buf, 0x30);
    push_u32(&mut buf, 0);
    push_extent_record(&mut buf, extents);
    buf
}

/// File 16 with a two-block attribute "com.example.big": the first block via
/// the fork record, the second via a `kHFSPlusAttrExtents` record.
fn image_with_overflowing_attribute() -> Vec<u8> {
    let mut image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs("f", b"x", 0o644, &[("user.tag", b"v")], b"")
        .build();
    let first = append_block(&mut image, 0x11);
    let second = append_block(&mut image, 0x22);
    let name = "com.example.big";
    block_mut(&mut image, ATTRIBUTES_LEAF_BLOCK).fill(0);
    write_leaf_node(
        &mut image,
        ATTRIBUTES_LEAF_BLOCK * BLOCK_SIZE,
        &[
            attribute_fork_record(CNID_FIRST_USER, name, 2 * BLOCK_SIZE as u64, &[(first, 1)]),
            attribute_extents_record(CNID_FIRST_USER, name, 1, &[(second, 1)]),
        ],
    );
    image
}

#[test]
fn attribute_fork_reads_overflow_extents_from_the_attributes_tree() {
    // The second block is reachable only through the attributes tree's
    // extents record. Looking in the Extents Overflow tree found nothing and
    // returned half the value as if it were all of it.
    let mut vol = HfsVolume::open(Cursor::new(image_with_overflowing_attribute())).unwrap();
    let value = vol.get_xattr("/f", "com.example.big").unwrap().unwrap();
    assert_eq!(value.len(), 2 * BLOCK_SIZE);
    assert!(value[..BLOCK_SIZE].iter().all(|&b| b == 0x11));
    assert!(value[BLOCK_SIZE..].iter().all(|&b| b == 0x22));
}

#[test]
fn limit_applies_to_attribute_forks() {
    use crate::HfsPlusError;
    let mut vol = HfsVolume::open(Cursor::new(image_with_overflowing_attribute())).unwrap();
    vol.set_max_in_memory(Some(BLOCK_SIZE as u64));
    let err = vol.get_xattr("/f", "com.example.big").unwrap_err();
    assert!(
        matches!(err, HfsPlusError::OutputTooLarge { size, limit }
            if size == 2 * BLOCK_SIZE as u64 && limit == BLOCK_SIZE as u64),
        "{err:?}"
    );
}

#[cfg(feature = "decmpfs")]
#[test]
fn limit_counts_the_resource_fork_not_just_the_declared_size() {
    use crate::HfsPlusError;
    // The decmpfs header declares 16 bytes, so the declared-size check
    // passes, but the resource fork read to produce them is 32 KiB.
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "c.bin",
            b"",
            0o644,
            &[("com.apple.decmpfs", &decmpfs_attr(4, 16, &[]))],
            &[0u8; 32 * 1024],
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    vol.set_max_in_memory(Some(1024));
    let err = vol.read_file("/c.bin").unwrap_err();
    assert!(
        matches!(
            err,
            HfsPlusError::OutputTooLarge {
                size: 32768,
                limit: 1024
            }
        ),
        "{err:?}"
    );
}

#[cfg(feature = "decmpfs")]
#[test]
fn read_file_to_honours_the_limit_on_compressed_files() {
    use crate::HfsPlusError;
    // A compressed file is decompressed whole before it is written, so the
    // streaming call buffers it too and must respect the limit.
    let content = b"contents of a compressed file";
    let mut payload = vec![0xff];
    payload.extend_from_slice(content);
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "small.txt",
            b"",
            0o644,
            &[(
                "com.apple.decmpfs",
                &decmpfs_attr(3, content.len() as u64, &payload),
            )],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    vol.set_max_in_memory(Some(8));
    let err = vol.read_file_to("/small.txt", std::io::sink()).unwrap_err();
    assert!(
        matches!(err, HfsPlusError::OutputTooLarge { size: 29, limit: 8 }),
        "{err:?}"
    );

    // An uncompressed file still streams past the limit: nothing is buffered.
    let image = HfsPlusImageBuilder::new()
        .add_file("plain.txt", content, 0o644)
        .build();
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    vol.set_max_in_memory(Some(8));
    assert_eq!(vol.read_file_to("/plain.txt", std::io::sink()).unwrap(), 29);
}

#[test]
fn volumes_open_with_the_default_limit() {
    use crate::DEFAULT_MAX_IN_MEMORY;
    assert_eq!(DEFAULT_MAX_IN_MEMORY, 4 << 30);
    let mut vol = HfsVolume::open(Cursor::new(make_test_image())).unwrap();
    assert_eq!(vol.max_in_memory(), Some(DEFAULT_MAX_IN_MEMORY));
    vol.set_max_in_memory(None);
    assert_eq!(vol.max_in_memory(), None);
    assert_eq!(vol.read_file("/hello.txt").unwrap(), b"Hello, World!\n");
}

#[test]
fn large_block_volumes_open_and_read() {
    use std::io::Read;
    // Blocks above 64 KiB are valid HFS+ (`newfs_hfs -b`), and used to be
    // rejected outright. The file spans two blocks, so the read crosses one.
    for block_size in [128 << 10, 1 << 20] {
        let content: Vec<u8> = (0..block_size as usize + 300)
            .map(|i| (i % 251) as u8)
            .collect();
        let image = HfsPlusImageBuilder::new()
            .block_size(block_size)
            .add_file("big.bin", &content, 0o644)
            .add_file("small.txt", b"hi", 0o644)
            .build();

        let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
        assert_eq!(vol.volume_header().block_size, block_size);
        let names: Vec<String> = vol
            .list_directory("/")
            .unwrap()
            .into_iter()
            .map(|e| e.name_str().unwrap())
            .collect();
        assert_eq!(names, ["big.bin", "small.txt"]);

        assert_eq!(vol.read_file("/big.bin").unwrap(), content);
        assert_eq!(vol.read_file("/small.txt").unwrap(), b"hi");
        let mut streamed = Vec::new();
        vol.read_file_to("/big.bin", &mut streamed).unwrap();
        assert_eq!(streamed, content);
        let mut forked = Vec::new();
        vol.open_file("/big.bin")
            .unwrap()
            .read_to_end(&mut forked)
            .unwrap();
        assert_eq!(forked, content);
    }
}

#[test]
fn read_buffers_never_take_the_block_size() {
    use crate::extents::{MAX_READ_BUFFER, read_buffer_len};
    // A 2 GiB block size is valid, but must not size a 2 GiB buffer.
    assert_eq!(MAX_READ_BUFFER, 64 << 10);
    assert_eq!(read_buffer_len(1 << 31), MAX_READ_BUFFER);
    assert_eq!(read_buffer_len(4096), 4096);
}

#[test]
fn volume_name_is_the_root_thread_name() {
    let mut vol = HfsVolume::open(Cursor::new(make_test_image())).unwrap();
    assert_eq!(vol.volume_name().unwrap(), "TestVolume");

    // Stored as is: a '/' in a volume name is not swapped for ':'.
    let mut builder = HfsPlusImageBuilder::new();
    builder.volume_name("Disk 1/2").add_file("f", b"x", 0o644);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();
    assert_eq!(vol.volume_name().unwrap(), "Disk 1/2");
    let low_level =
        crate::catalog::volume_name(&mut vol.reader, &vol.header, &vol.catalog_btree_header)
            .unwrap();
    assert_eq!(low_level, "Disk 1/2");
}

#[test]
fn undecodable_volume_name_is_an_error() {
    let mut builder = HfsPlusImageBuilder::new();
    builder.volume_name_utf16(&[0x0056, 0xD800]);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();
    assert!(matches!(
        vol.volume_name(),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));
}

/// Root holding a name with '/', one with a literal ':', and a plain one.
fn slash_colon_image() -> Vec<u8> {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file("a/b", b"slash", 0o644)
        .add_file("c:d", b"colon", 0o644)
        .add_file("plain", b"plain", 0o644);
    builder.build()
}

#[test]
fn names_with_slash_are_presented_with_colon() {
    let mut vol = HfsVolume::open(Cursor::new(slash_colon_image())).unwrap();

    // Listings report the on-disk name.
    let names: Vec<String> = vol
        .list_directory("/")
        .unwrap()
        .into_iter()
        .map(|e| e.name_str().unwrap())
        .collect();
    assert_eq!(names, ["a/b", "c:d", "plain"]);

    // Paths swap '/' for ':', as macOS does.
    let paths: Vec<String> = vol
        .walk()
        .unwrap()
        .into_iter()
        .map(|e| e.path_str().unwrap())
        .collect();
    assert_eq!(paths, ["/a:b", "/c:d", "/plain"]);

    assert_eq!(vol.read_file("/a:b").unwrap(), b"slash");
    // The '/' in the name is not a separator.
    assert!(matches!(
        vol.read_file("/a/b"),
        Err(crate::HfsPlusError::FileNotFound(_))
    ));
    // A literal ':' on disk is still found by its own path.
    assert_eq!(vol.read_file("/c:d").unwrap(), b"colon");
}

#[test]
fn walk_paths_round_trip() {
    let mut vol = HfsVolume::open(Cursor::new(slash_colon_image())).unwrap();
    for entry in vol.walk().unwrap() {
        let path = entry.path_str().unwrap();
        let stat = vol.stat(&path).unwrap();
        assert_eq!(stat.cnid, entry.entry.cnid, "{path}");
        assert!(vol.exists(&path).unwrap());
        let data = vol.read_file(&path).unwrap();
        assert_eq!(data.len() as u64, entry.entry.size, "{path}");
        let (_, name) = crate::catalog::resolve_path(
            &mut vol.reader,
            &vol.header,
            &vol.catalog_btree_header,
            &path,
        )
        .unwrap();
        assert_eq!(name, entry.entry.name_str().unwrap());
    }
}

#[test]
fn colon_path_prefers_the_slash_name() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file("x/y", b"slash", 0o644)
        .add_file("x:y", b"colon", 0o644);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();
    // Both present as "x:y", so walk and listings refuse the folder rather
    // than report two entries one path cannot tell apart.
    assert!(matches!(
        vol.walk(),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));
    assert!(matches!(
        vol.list_directory("/"),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));
    // macOS's reading of "/x:y" is the on-disk "x/y".
    assert_eq!(vol.read_file("/x:y").unwrap(), b"slash");
    // The other is reachable by (parent, name), with no path at all.
    let record = crate::catalog::lookup_catalog(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        crate::catalog::CNID_ROOT_FOLDER,
        "x:y",
    )
    .unwrap();
    let Some(crate::catalog::CatalogRecord::File(file)) = record else {
        panic!("x:y not found by its raw name");
    };
    assert_eq!(file.data_fork.logical_size, 5);
}

#[test]
fn lookup_by_parent_and_raw_name() {
    let mut vol = HfsVolume::open(Cursor::new(slash_colon_image())).unwrap();
    let records = crate::catalog::list_directory_records(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        crate::catalog::CNID_ROOT_FOLDER,
    )
    .unwrap();
    assert_eq!(records.len(), 3);
    for listed in records {
        let crate::catalog::CatalogRecord::File(ref listed_file) = listed.record else {
            panic!("{:04X?} is not a file", listed.name);
        };
        let found = crate::catalog::lookup_catalog(
            &mut vol.reader,
            &vol.header,
            &vol.catalog_btree_header,
            crate::catalog::CNID_ROOT_FOLDER,
            &listed.name_str().unwrap(),
        )
        .unwrap();
        let Some(crate::catalog::CatalogRecord::File(found)) = found else {
            panic!("{:04X?} not found by its raw name", listed.name);
        };
        assert_eq!(found.file_id, listed_file.file_id);
    }
}

#[test]
fn undecodable_names_stay_distinct_and_keep_raw_utf16() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file_utf16(&[0x0061, 0xD800], b"bad1", 0o644)
        .add_file_utf16(&[0x0061, 0xD801], b"bad2", 0o644)
        .add_file(r"a\u{d800}", b"escaped", 0o644)
        .add_file("a\u{FFFD}", b"fffd", 0o644)
        .add_file("ok", b"ok", 0o644);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();

    let entries = vol.list_directory("/").unwrap();
    let walked = vol.walk().unwrap();
    assert_eq!(entries.len(), 5);
    assert_eq!(walked.len(), 5);

    // Valid entries decode strictly without escaping backslashes.
    let valid_names: Vec<String> = entries.iter().filter_map(|e| e.name_str().ok()).collect();
    assert_eq!(valid_names, [r"a\u{d800}", "a\u{FFFD}", "ok"]);

    for (raw, expected) in [
        (&[0x0061, 0xD800][..], &b"bad1"[..]),
        (&[0x0061, 0xD801][..], &b"bad2"[..]),
    ] {
        let entry = entries.iter().find(|e| e.name == raw).unwrap();
        assert!(matches!(
            entry.name_str(),
            Err(crate::HfsPlusError::CorruptedData(_))
        ));
        let w = walked.iter().find(|w| w.entry.cnid == entry.cnid).unwrap();
        assert_eq!(w.components, vec![raw.to_vec()]);
        assert!(matches!(
            w.path_str(),
            Err(crate::HfsPlusError::CorruptedData(_))
        ));
        let found = crate::catalog::lookup_catalog_utf16(
            &mut vol.reader,
            &vol.header,
            &vol.catalog_btree_header,
            crate::catalog::CNID_ROOT_FOLDER,
            &entry.name,
        )
        .unwrap();
        assert!(matches!(
            found,
            Some(crate::catalog::CatalogRecord::File(f)) if f.file_id == entry.cnid
        ));
        assert_eq!(vol.read_file_by_id(entry.cnid).unwrap(), expected);
        assert_eq!(vol.stat_by_id(entry.cnid).unwrap().cnid, entry.cnid);
        let mut data = Vec::new();
        vol.read_file_to_by_id(entry.cnid, &mut data).unwrap();
        assert_eq!(data, expected);
    }

    // list_directory_by_id lists folders without going through a path, and
    // rejects file or missing CNIDs.
    let by_id = vol
        .list_directory_by_id(crate::catalog::CNID_ROOT_FOLDER)
        .unwrap();
    assert_eq!(by_id.len(), 5);
    assert!(matches!(
        vol.list_directory_by_id(entries[0].cnid),
        Err(crate::HfsPlusError::NotADirectory(_))
    ));
    assert!(matches!(
        vol.list_directory_by_id(9999),
        Err(crate::HfsPlusError::FileNotFound(_))
    ));
}

#[test]
fn walk_rejects_excessive_cumulative_path_bytes() {
    let mut records = root_records(1);
    records.extend([
        build_catalog_entry(
            CNID_ROOT_FOLDER,
            "folder_with_long_name",
            &build_folder_record(16, 1, 0o040755),
        ),
        build_catalog_entry(
            16,
            "child_with_long_name",
            &build_folder_record(17, 0, 0o040755),
        ),
    ]);
    let mut vol = HfsVolume::open(Cursor::new(with_catalog_records(&records))).unwrap();
    let err = vol.walk_with_max_path_bytes(32).unwrap_err();
    assert!(
        matches!(err, crate::HfsPlusError::CorruptedData(_)),
        "{err:?}"
    );
    assert_eq!(vol.walk_with_max_path_bytes(1024).unwrap().len(), 2);
}

#[cfg(feature = "decmpfs")]
#[test]
fn oversize_decmpfs_fork_attribute_is_rejected_on_listing_and_stat() {
    use crate::{HfsPlusError, MAX_DECMPFS_XATTR_BYTES};
    let mut image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs("f", b"x", 0o644, &[("user.tag", b"v")], b"")
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();
    block_mut(&mut image, ATTRIBUTES_LEAF_BLOCK).fill(0);
    write_leaf_node(
        &mut image,
        ATTRIBUTES_LEAF_BLOCK * BLOCK_SIZE,
        &[attribute_fork_record(
            CNID_FIRST_USER,
            cmpfs::XATTR_NAME,
            MAX_DECMPFS_XATTR_BYTES + 1,
            &[],
        )],
    );

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    vol.set_max_in_memory(None);
    assert!(matches!(
        vol.list_directory("/"),
        Err(HfsPlusError::CorruptedData(_))
    ));
    assert!(matches!(
        vol.stat("/f"),
        Err(HfsPlusError::CorruptedData(_))
    ));
    assert!(matches!(vol.walk(), Err(HfsPlusError::CorruptedData(_))));
    assert!(matches!(
        vol.read_file("/f"),
        Err(HfsPlusError::CorruptedData(_))
    ));
}

#[cfg(feature = "decmpfs")]
#[test]
fn valid_decmpfs_fork_attribute_reads_only_header_during_listing() {
    let mut image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs("f", b"x", 0o644, &[("user.tag", b"v")], b"")
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();
    let header_block = append_block(&mut image, 0);
    let hdr = decmpfs_attr(4, 1234, &[]);
    block_mut(&mut image, header_block as usize)[..hdr.len()].copy_from_slice(&hdr);

    // Second extent points far past EOF; listing and stat must read only the
    // 16-byte header from the first block and succeed.
    block_mut(&mut image, ATTRIBUTES_LEAF_BLOCK).fill(0);
    write_leaf_node(
        &mut image,
        ATTRIBUTES_LEAF_BLOCK * BLOCK_SIZE,
        &[attribute_fork_record(
            CNID_FIRST_USER,
            cmpfs::XATTR_NAME,
            2 * BLOCK_SIZE as u64,
            &[(header_block, 1), (999_999, 1)],
        )],
    );

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let entries = vol.list_directory("/").unwrap();
    assert_eq!(entries[0].size, 1234);
    let stat = vol.stat("/f").unwrap();
    assert_eq!(stat.size, 1234);
    assert!(stat.compression.is_some());
}

fn catalog_index_record(parent_id: u32, child_node: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    push_u16(&mut buf, 6); // keyLength: parentID(4) + nameLen(2)
    push_u32(&mut buf, parent_id);
    push_u16(&mut buf, 0);
    push_u32(&mut buf, child_node);
    buf
}

fn install_two_level_catalog(
    image: &mut Vec<u8>,
    index_records: &[Vec<u8>],
    leaves: &[&[Vec<u8>]],
) {
    use crate::btree;
    const VH_CATALOG_FILE: usize = VH_EXTENTS_FILE + 80;
    let total_nodes = 2 + leaves.len() as u32;
    let start_block = (image.len() / BLOCK_SIZE) as u32;
    image.resize(image.len() + total_nodes as usize * BLOCK_SIZE, 0);
    let base = start_block as usize * BLOCK_SIZE;

    // Header node (node 0)
    let total_leaf_records: u32 = leaves.iter().map(|l| l.len() as u32).sum();
    write_btree_header_node(
        image,
        base,
        1,
        total_leaf_records,
        516,
        crate::btree::KEY_COMPARE_BINARY as u8,
    );
    let hdr = &mut image[base..base + BLOCK_SIZE];
    hdr[14..16].copy_from_slice(&2u16.to_be_bytes()); // tree_depth = 2
    hdr[16..20].copy_from_slice(&1u32.to_be_bytes()); // root_node = 1
    hdr[24..28].copy_from_slice(&2u32.to_be_bytes()); // first_leaf_node = 2
    hdr[28..32].copy_from_slice(&(1 + leaves.len() as u32).to_be_bytes()); // last_leaf_node
    hdr[36..40].copy_from_slice(&total_nodes.to_be_bytes()); // total_nodes

    // Root index node (node 1)
    write_leaf_node(image, base + BLOCK_SIZE, index_records);
    let root = &mut image[base + BLOCK_SIZE..base + 2 * BLOCK_SIZE];
    root[8] = btree::NODE_KIND_INDEX;
    root[9] = 2;

    // Leaf nodes (nodes 2..)
    for (idx, leaf) in leaves.iter().enumerate() {
        let node_num = 2 + idx;
        write_leaf_node(image, base + node_num * BLOCK_SIZE, leaf);
        if idx + 1 < leaves.len() {
            let link = (node_num + 1) as u32;
            image[base + node_num * BLOCK_SIZE..base + node_num * BLOCK_SIZE + 4]
                .copy_from_slice(&link.to_be_bytes());
        }
    }

    let mut fork = Vec::new();
    push_fork_data(
        &mut fork,
        total_nodes as u64 * BLOCK_SIZE as u64,
        total_nodes,
        start_block,
        total_nodes,
    );
    image[VH_CATALOG_FILE..VH_CATALOG_FILE + fork.len()].copy_from_slice(&fork);
}

#[test]
fn catalog_misdirected_index_is_rejected_instead_of_linear_scan() {
    use crate::{HfsPlusError, btree, catalog, volume::VolumeHeader};
    let mut image = HfsPlusImageBuilder::new().build();
    let leaf1 = root_records(1);
    let leaf2 = vec![build_catalog_entry(
        16,
        "mid",
        &build_folder_record(20, 0, 0o040755),
    )];
    let leaf3 = vec![build_catalog_entry(
        20,
        "target",
        &build_folder_record(21, 0, 0o040755),
    )];
    // Misdirected index: parent 20 points back to leaf 2 instead of leaf 4.
    let index = vec![
        catalog_index_record(CNID_ROOT_PARENT, 2),
        catalog_index_record(20, 2),
    ];
    install_two_level_catalog(&mut image, &index, &[&leaf1, &leaf2, &leaf3]);

    let mut reader = Cursor::new(image);
    reader.set_position(1024);
    let header = VolumeHeader::parse(&mut reader).unwrap();
    let catalog_header =
        btree::read_btree_header(&mut reader, &header.catalog_file, header.block_size).unwrap();
    let err =
        catalog::list_directory_records(&mut reader, &header, &catalog_header, 20).unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn catalog_out_of_order_index_keys_are_rejected() {
    use crate::{HfsPlusError, btree, catalog, volume::VolumeHeader};
    let mut image = HfsPlusImageBuilder::new().build();
    let leaf1 = root_records(0);
    // Descending parent CNIDs in the root index node.
    let index = vec![
        catalog_index_record(20, 2),
        catalog_index_record(CNID_ROOT_FOLDER, 2),
    ];
    install_two_level_catalog(&mut image, &index, &[&leaf1]);

    let mut reader = Cursor::new(image);
    reader.set_position(1024);
    let header = VolumeHeader::parse(&mut reader).unwrap();
    let catalog_header =
        btree::read_btree_header(&mut reader, &header.catalog_file, header.block_size).unwrap();
    let err =
        catalog::list_directory_records(&mut reader, &header, &catalog_header, 20).unwrap_err();
    assert!(matches!(err, HfsPlusError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn read_by_id_matches_read_by_path() {
    let mut vol = HfsVolume::open(Cursor::new(slash_colon_image())).unwrap();
    for entry in vol.walk().unwrap() {
        let mut by_id = Vec::new();
        vol.read_file_to_by_id(entry.entry.cnid, &mut by_id)
            .unwrap();
        assert_eq!(
            by_id,
            vol.read_file(&entry.path_str().unwrap()).unwrap(),
            "{}",
            entry.path_str().unwrap()
        );
    }
    assert!(matches!(
        vol.read_file_to_by_id(crate::catalog::CNID_ROOT_FOLDER, Vec::new()),
        Err(crate::HfsPlusError::NotADirectory(_))
    ));
    assert!(matches!(
        vol.read_file_to_by_id(9999, Vec::new()),
        Err(crate::HfsPlusError::FileNotFound(_))
    ));
}

#[test]
fn volume_name_longer_than_255_units_is_an_error() {
    let mut builder = HfsPlusImageBuilder::new();
    builder.volume_name(&"v".repeat(256));
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();
    assert!(matches!(
        vol.volume_name(),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));
}

#[test]
fn volume_name_without_a_root_thread_is_an_error() {
    // Only the root folder's record; its thread record is missing.
    let records = vec![build_catalog_entry(
        CNID_ROOT_PARENT,
        "TestVolume",
        &build_folder_record(CNID_ROOT_FOLDER, 0, 0o040755),
    )];
    let mut vol = HfsVolume::open(Cursor::new(with_catalog_records(&records))).unwrap();
    assert!(matches!(
        vol.volume_name(),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));
}

#[test]
fn test_file_finder_info_and_dates_round_trip() {
    let user_info = catalog::FileInfo {
        file_type: *b"APPL",
        file_creator: *b"MPLY",
        finder_flags: 0x0400,
        location: (-12, 340),
        reserved: -7,
    };
    let finder_info = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file_with_finder_info("App", b"bin", 0o755, user_info, finder_info)
        .set_last_file_dates(1_234_567_890, 1_234_567_999);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();

    let records = catalog::list_directory_records(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        CNID_ROOT_FOLDER,
    )
    .unwrap();
    assert_eq!(records.len(), 1);
    let catalog::CatalogRecord::File(file) = &records[0].record else {
        panic!("expected file record");
    };
    assert_eq!(file.user_info, user_info);
    assert_eq!(file.finder_info, finder_info);
    assert_eq!(file.create_date, 1_234_567_890);
    assert_eq!(file.content_mod_date, 1_234_567_999);
}

#[test]
fn test_folder_finder_info_round_trip() {
    let folder_info = catalog::FolderInfo {
        window_bounds: (-10, -20, 400, 640),
        finder_flags: 0x4000,
        location: (50, 60000),
        reserved: -3,
    };
    let finder_info = [0xAA; 16];
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_folder("Docs", 0o755)
        .set_last_folder_finder_info(folder_info, finder_info)
        .add_file("alpha.txt", b"a", 0o644);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();

    let entries = vol.list_directory("/").unwrap();
    let names: Vec<String> = entries.iter().map(|e| e.name_str().unwrap()).collect();
    assert_eq!(names, vec!["Docs", "alpha.txt"]);

    let records = catalog::list_directory_records(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        CNID_ROOT_FOLDER,
    )
    .unwrap();
    let catalog::CatalogRecord::Folder(folder) = &records[0].record else {
        panic!("expected folder record");
    };
    assert_eq!(folder.user_info, folder_info);
    assert_eq!(folder.finder_info, finder_info);
    assert_eq!(vol.volume_header().folder_count, 2);
}

#[test]
fn test_volume_without_extents_file() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .without_extents_file()
        .add_file("inline.txt", b"hello", 0o644)
        .add_file_with_declared_size("short.bin", b"part", 0o644, 16 * 1024);
    let image = builder.build();
    let mut vol = HfsVolume::open(Cursor::new(image.clone())).unwrap();

    assert_eq!(vol.volume_header().extents_file.total_blocks, 0);
    assert_eq!(vol.volume_header().extents_file.logical_size, 0);
    assert_eq!(vol.read_file("/inline.txt").unwrap(), b"hello");

    let mut out = Vec::new();
    let written = vol.read_file_to("/short.bin", &mut out).unwrap();
    assert_eq!(written, 4096);
    assert_eq!(&out[..4], b"part");

    // Direct extents::read_fork_data with None reads inline extents only.
    let mut reader = Cursor::new(image);
    let header = crate::volume::VolumeHeader::parse(&mut reader).unwrap();
    let catalog_hdr =
        crate::btree::read_btree_header(&mut reader, &header.catalog_file, header.block_size)
            .unwrap();
    let Some(catalog::CatalogRecord::File(file)) = catalog::lookup_catalog(
        &mut reader,
        &header,
        &catalog_hdr,
        CNID_ROOT_FOLDER,
        "short.bin",
    )
    .unwrap() else {
        panic!("expected short.bin");
    };
    let mut buf = Vec::new();
    let n = crate::extents::read_fork_data(
        &mut reader,
        &header,
        None,
        &file.data_fork,
        file.file_id,
        crate::extents::FORK_TYPE_DATA,
        &mut buf,
    )
    .unwrap();
    assert_eq!(n, 4096);
    assert_eq!(buf.len(), 4096);
}

#[test]
fn test_read_resource_fork_and_by_id() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file_with_resource_fork("app", b"data", b"rsrc-bytes", 0o644)
        .add_file("plain", b"only-data", 0o644)
        .add_folder("dir", 0o755);
    let mut vol = HfsVolume::open(Cursor::new(builder.build())).unwrap();

    let entries = vol.list_directory("/").unwrap();
    let cnid = |name: &str| {
        entries
            .iter()
            .find(|e| e.name_str().unwrap() == name)
            .unwrap()
            .cnid
    };

    assert_eq!(vol.read_resource_fork("/app").unwrap(), b"rsrc-bytes");
    assert_eq!(
        vol.read_resource_fork_by_id(cnid("app")).unwrap(),
        b"rsrc-bytes"
    );
    assert!(vol.read_resource_fork("/plain").unwrap().is_empty());
    assert!(
        vol.read_resource_fork_by_id(cnid("plain"))
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        vol.read_resource_fork_by_id(cnid("dir")),
        Err(crate::HfsPlusError::NotADirectory(_))
    ));

    vol.set_max_in_memory(Some(4));
    assert!(matches!(
        vol.read_resource_fork("/app"),
        Err(crate::HfsPlusError::OutputTooLarge { size: 10, limit: 4 })
    ));
}

#[test]
fn test_damaged_extents_tree_is_loaded_lazily() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file("inline.txt", b"hello", 0o644)
        .add_file_with_declared_size("overflow.bin", b"part", 0o644, 16 * 1024);
    let mut image = builder.build();
    // Corrupt block 1 (the Extents Overflow B-tree header node).
    block_mut(&mut image, 1).fill(0);

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let entries = vol.list_directory("/").unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(vol.read_file("/inline.txt").unwrap(), b"hello");

    let mut out = Vec::new();
    assert_eq!(vol.read_file_to("/inline.txt", &mut out).unwrap(), 5);
    assert_eq!(out, b"hello");

    assert!(matches!(
        vol.read_file("/overflow.bin"),
        Err(crate::HfsPlusError::InvalidBTree(_))
    ));
    assert!(matches!(
        vol.read_file_to("/overflow.bin", &mut Vec::new()),
        Err(crate::HfsPlusError::InvalidBTree(_))
    ));
}

#[test]
fn test_inconsistent_extents_fork_is_rejected() {
    // VolumeHeader sits at offset 1024; extents_file is at +192
    // (logical_size at +0..+8, total_blocks at +12..+16).
    const EXTENTS_FORK: usize = 1024 + 192;

    let build = || {
        let mut builder = HfsPlusImageBuilder::new();
        builder
            .add_file("inline.txt", b"hello", 0o644)
            .add_file_with_declared_size("overflow.bin", b"part", 0o644, 16 * 1024);
        builder.build()
    };

    // Cases A, B, E: total_blocks == 0 is treated as absent by HfsVolume
    // (matching xnu/fsck_hfs/Linux), so inline reads work and overflow stops
    // short with CorruptedData rather than InvalidBTree; direct
    // read_btree_header still rejects total_blocks == 0.
    for (logical_size, clear_extents) in [
        (0u64, true),
        (4096u64, true),
        (0u64, false),
        (4096u64, false),
    ] {
        let mut image = build();
        image[EXTENTS_FORK..EXTENTS_FORK + 8].copy_from_slice(&logical_size.to_be_bytes());
        image[EXTENTS_FORK + 12..EXTENTS_FORK + 16].copy_from_slice(&0u32.to_be_bytes());
        if clear_extents {
            image[EXTENTS_FORK + 16..EXTENTS_FORK + 80].fill(0);
        }

        let mut vol = HfsVolume::open(Cursor::new(image.clone())).unwrap();
        assert_eq!(vol.read_file("/inline.txt").unwrap(), b"hello");
        assert!(matches!(
            vol.read_file("/overflow.bin"),
            Err(crate::HfsPlusError::CorruptedData(_))
        ));

        let mut reader = Cursor::new(image);
        let header = crate::volume::VolumeHeader::parse(&mut reader).unwrap();
        assert!(matches!(
            crate::btree::read_btree_header(&mut reader, &header.extents_file, header.block_size),
            Err(crate::HfsPlusError::InvalidBTree(_))
        ));
    }

    // Cases C, D, G: total_blocks > 0 with logical_size == 0, < 512, or
    // exceeding total_blocks * block_size (1 * 4096 = 4096).
    for logical_size in [0u64, 256u64, 8192u64] {
        let mut image = build();
        image[EXTENTS_FORK..EXTENTS_FORK + 8].copy_from_slice(&logical_size.to_be_bytes());
        let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
        assert_eq!(vol.read_file("/inline.txt").unwrap(), b"hello");
        assert!(matches!(
            vol.read_file("/overflow.bin"),
            Err(crate::HfsPlusError::InvalidBTree(_))
        ));
    }

    // Case F: total_blocks > 0 with zeroed extents.
    let mut image = build();
    image[EXTENTS_FORK + 16..EXTENTS_FORK + 80].fill(0);
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    assert_eq!(vol.read_file("/inline.txt").unwrap(), b"hello");
    assert!(matches!(
        vol.read_file("/overflow.bin"),
        Err(crate::HfsPlusError::InvalidBTree(_))
    ));
}

#[test]
fn test_empty_and_inconsistent_attributes_fork() {
    // VolumeHeader sits at offset 1024; attributes_file is at +352
    // (logical_size at +0..+8, total_blocks at +12..+16).
    const ATTRS_FORK: usize = 1024 + 352;

    let build = || {
        let mut builder = HfsPlusImageBuilder::new();
        builder.add_file("f.txt", b"data", 0o644);
        builder.build()
    };

    // Cases A (both zero), B (total_blocks == 0, logical_size == 4096),
    // and E (total_blocks == 0, dangling extent): treated as absent so open,
    // walk, and get_xattr all succeed.
    for (logical_size, clear_extents) in [
        (0u64, true),
        (4096u64, true),
        (0u64, false),
        (4096u64, false),
    ] {
        let mut image = build();
        image[ATTRS_FORK..ATTRS_FORK + 8].copy_from_slice(&logical_size.to_be_bytes());
        image[ATTRS_FORK + 12..ATTRS_FORK + 16].copy_from_slice(&0u32.to_be_bytes());
        if clear_extents {
            image[ATTRS_FORK + 16..ATTRS_FORK + 80].fill(0);
        }
        let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
        assert_eq!(vol.walk().unwrap().len(), 1);
        assert_eq!(vol.get_xattr("/f.txt", "user.test").unwrap(), None);
    }

    // Cases C, D, G: total_blocks > 0 with logical_size == 0, 256, or exceeding
    // total_blocks * block_size (2 * 4096 = 8192) -> InvalidBTree.
    // An unflagged file never touches the attributes B-tree during walk().
    for logical_size in [0u64, 256u64, 131_072u64] {
        let mut image = build();
        image[ATTRS_FORK..ATTRS_FORK + 8].copy_from_slice(&logical_size.to_be_bytes());
        let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
        assert!(matches!(
            vol.get_xattr("/f.txt", "user.test"),
            Err(crate::HfsPlusError::InvalidBTree(_))
        ));
        assert_eq!(vol.walk().unwrap().len(), 1);
    }

    // Case F: total_blocks > 0 with zeroed extents -> InvalidBTree.
    let mut image = build();
    image[ATTRS_FORK + 16..ATTRS_FORK + 80].fill(0);
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    assert!(matches!(
        vol.get_xattr("/f.txt", "user.test"),
        Err(crate::HfsPlusError::InvalidBTree(_))
    ));
    assert_eq!(vol.walk().unwrap().len(), 1);

    // When a file carries UF_COMPRESSED, walk() opens the attributes B-tree
    // and fails with InvalidBTree on Cases C, D, and F.
    #[cfg(feature = "decmpfs")]
    {
        let build_flagged = || {
            let mut builder = HfsPlusImageBuilder::new();
            builder
                .add_file("f.txt", b"data", 0o644)
                .set_last_file_owner_flags(catalog::UF_COMPRESSED);
            builder.build()
        };
        for logical_size in [0u64, 256u64] {
            let mut image = build_flagged();
            image[ATTRS_FORK..ATTRS_FORK + 8].copy_from_slice(&logical_size.to_be_bytes());
            let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
            assert!(matches!(
                vol.walk(),
                Err(crate::HfsPlusError::InvalidBTree(_))
            ));
        }
        let mut image = build_flagged();
        image[ATTRS_FORK + 16..ATTRS_FORK + 80].fill(0);
        let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
        assert!(matches!(
            vol.walk(),
            Err(crate::HfsPlusError::InvalidBTree(_))
        ));
    }
}

#[cfg(feature = "decmpfs")]
#[test]
fn decmpfs_xattr_without_uf_compressed_reads_data_fork() {
    use std::io::Read;
    let data = b"DATAFORK-CONTENT\n";
    let mut payload = vec![0xff];
    payload.extend_from_slice(b"FROM-XATTR!\n");
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "plain.txt",
            data,
            0o644,
            &[("com.apple.decmpfs", &decmpfs_attr(3, 12, &payload))],
            b"",
        )
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let stat = vol.stat("/plain.txt").unwrap();
    assert_eq!(stat.size, data.len() as u64);
    assert!(stat.compression.is_none());
    assert_eq!(vol.list_directory("/").unwrap()[0].size, data.len() as u64);
    assert_eq!(vol.walk().unwrap()[0].entry.size, data.len() as u64);
    assert_eq!(vol.read_file("/plain.txt").unwrap(), data);
    let mut streamed = Vec::new();
    assert_eq!(
        vol.read_file_to("/plain.txt", &mut streamed).unwrap(),
        data.len() as u64
    );
    assert_eq!(streamed, data);
    let mut opened = Vec::new();
    vol.open_file("/plain.txt")
        .unwrap()
        .read_to_end(&mut opened)
        .unwrap();
    assert_eq!(opened, data);
    assert_eq!(
        vol.list_xattrs("/plain.txt").unwrap(),
        vec![XattrEntry {
            name: "com.apple.decmpfs".to_string(),
            kind: XattrKind::User,
        }]
    );
}

#[cfg(feature = "decmpfs")]
#[test]
fn uf_compressed_without_decmpfs_xattr_reads_data_fork() {
    let image = HfsPlusImageBuilder::new()
        .add_file("plain.txt", b"plain", 0o644)
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let stat = vol.stat("/plain.txt").unwrap();
    assert!(stat.compression.is_none());
    assert_eq!(stat.size, 5);
    assert_eq!(vol.read_file("/plain.txt").unwrap(), b"plain");
}

#[cfg(feature = "decmpfs")]
#[test]
fn corrupt_decmpfs_header_does_not_abort_sibling_listing() {
    use crate::HfsPlusError;
    let mut bad_attr = b"XXXX".to_vec();
    bad_attr.resize(16, 0);
    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "bad.txt",
            b"",
            0o644,
            &[("com.apple.decmpfs", &bad_attr)],
            b"",
        )
        .set_last_file_owner_flags(catalog::UF_COMPRESSED)
        .add_file("good.txt", b"hello", 0o644)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let listed = vol.list_directory("/").unwrap();
    assert_eq!(listed.len(), 2);
    let bad = listed
        .iter()
        .find(|e| e.name_str().unwrap() == "bad.txt")
        .unwrap();
    let good = listed
        .iter()
        .find(|e| e.name_str().unwrap() == "good.txt")
        .unwrap();
    assert_eq!(bad.size, 0);
    assert_eq!(good.size, 5);
    assert_eq!(vol.walk().unwrap().len(), 2);
    assert_eq!(vol.read_file("/good.txt").unwrap(), b"hello");

    assert!(matches!(
        vol.stat("/bad.txt"),
        Err(HfsPlusError::Compression(_))
    ));
    assert!(matches!(
        vol.read_file("/bad.txt"),
        Err(HfsPlusError::Compression(_))
    ));
    assert!(matches!(
        vol.read_file_to("/bad.txt", std::io::sink()),
        Err(HfsPlusError::Compression(_))
    ));
    assert!(matches!(
        vol.open_file("/bad.txt"),
        Err(HfsPlusError::Compression(_))
    ));
}

#[test]
fn hfsx_with_case_folding_is_case_insensitive() {
    // Catalog header sits in block 2; keyCompareType is at byte 51
    // (14-byte node descriptor + 37 bytes of header record).
    const CATALOG_KCT_OFFSET: usize = 2 * BLOCK_SIZE + 51;

    let build = || {
        HfsPlusImageBuilder::new()
            .add_file("alpha.txt", b"hello", 0o644)
            .add_file("beta.txt", b"world", 0o644)
            .build()
    };

    // HX/5 with kHFSCaseFolding (0xCF) is case-insensitive.
    let mut image = build();
    assert_eq!(
        image[CATALOG_KCT_OFFSET],
        crate::btree::KEY_COMPARE_BINARY as u8
    );
    image[CATALOG_KCT_OFFSET] = crate::btree::KEY_COMPARE_CASE_FOLDING as u8;
    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    assert!(!catalog::is_case_sensitive(
        &vol.header,
        &vol.catalog_btree_header
    ));
    assert_eq!(vol.read_file("/ALPHA.TXT").unwrap(), b"hello");

    // Clash detection follows key_compare_type too: "a/b" and "A:b" both map
    // to "a:b" once folded.
    let mut clash = HfsPlusImageBuilder::new()
        .add_file("A:b", b"upper", 0o644)
        .add_file("a/b", b"lower", 0o644)
        .build();
    clash[CATALOG_KCT_OFFSET] = crate::btree::KEY_COMPARE_CASE_FOLDING as u8;
    let mut vol = HfsVolume::open(Cursor::new(clash)).unwrap();
    assert!(matches!(
        vol.list_directory("/"),
        Err(crate::HfsPlusError::CorruptedData(_))
    ));

    // H+/4 with kHFSBinaryCompare (0xBC) stays case-insensitive, matching xnu.
    let mut hplus = build();
    hplus[1024..1028].copy_from_slice(&[b'H', b'+', 0, 4]);
    let mut vol = HfsVolume::open(Cursor::new(hplus)).unwrap();
    assert!(!catalog::is_case_sensitive(
        &vol.header,
        &vol.catalog_btree_header
    ));
    assert_eq!(vol.read_file("/ALPHA.TXT").unwrap(), b"hello");
}

#[test]
fn ignorable_only_filename_is_found_on_hfs_plus() {
    const CATALOG_KCT_OFFSET: usize = 2 * BLOCK_SIZE + 51;

    // Build a catalog leaf in HFS+ case-insensitive order: root folder,
    // root thread (2, ""), ignorable-only file (2, "\u{200C}"), then
    // "hello.txt", plus file threads.
    let mut image = HfsPlusImageBuilder::new()
        .add_file("zwj", b"zwj", 0o644)
        .add_file("hello.txt", b"hello", 0o644)
        .build();
    let zwj_start = 6u32;
    let hello_start = 7u32;
    let mut records = root_records(2);
    records.push(build_catalog_entry(
        CNID_ROOT_FOLDER,
        "\u{200C}",
        &build_file_record_with_meta(
            16,
            3,
            zwj_start,
            1,
            0o100644,
            0,
            0,
            0,
            &catalog::FileInfo::default(),
            &[0u8; 16],
            0,
            0,
            0,
            0,
        ),
    ));
    records.push(build_catalog_entry(
        CNID_ROOT_FOLDER,
        "hello.txt",
        &build_file_record_with_meta(
            17,
            5,
            hello_start,
            1,
            0o100644,
            0,
            0,
            0,
            &catalog::FileInfo::default(),
            &[0u8; 16],
            0,
            0,
            0,
            0,
        ),
    ));
    records.push(build_catalog_entry(
        16,
        "",
        &build_thread_record(RECORD_TYPE_FILE_THREAD, CNID_ROOT_FOLDER, "\u{200C}"),
    ));
    records.push(build_catalog_entry(
        17,
        "",
        &build_thread_record(RECORD_TYPE_FILE_THREAD, CNID_ROOT_FOLDER, "hello.txt"),
    ));
    block_mut(&mut image, CATALOG_LEAF_BLOCK).fill(0);
    write_leaf_node(&mut image, CATALOG_LEAF_BLOCK * BLOCK_SIZE, &records);
    image[1024..1028].copy_from_slice(&[b'H', b'+', 0, 4]);
    image[CATALOG_KCT_OFFSET] = crate::btree::KEY_COMPARE_CASE_FOLDING as u8;

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();
    let listed = vol.list_directory("/").unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(vol.walk().unwrap().len(), 2);
    assert!(vol.exists("/\u{200C}").unwrap());
    assert!(vol.exists("/\u{FEFF}").unwrap());
    assert_eq!(vol.read_file("/\u{200C}").unwrap(), b"zwj");
    assert_eq!(vol.read_file("/\u{FEFF}").unwrap(), b"zwj");
    assert_eq!(vol.stat("/\u{200C}").unwrap().cnid, 16);
}

#[test]
fn catalog_root_node_zero_is_rejected_on_open() {
    let mut image = make_test_image();
    // Catalog header node sits in block 2; root_node is at bytes 16..20.
    image[2 * BLOCK_SIZE + 16..2 * BLOCK_SIZE + 20].copy_from_slice(&0u32.to_be_bytes());
    assert!(matches!(
        HfsVolume::open(Cursor::new(image)),
        Err(crate::HfsPlusError::InvalidBTree(_))
    ));
}

#[test]
fn get_xattr_resource_fork_reads_catalog_fork_and_ignores_ghost_attr() {
    use crate::RESOURCE_FORK_XATTR_NAME;

    #[cfg(feature = "decmpfs")]
    assert_eq!(RESOURCE_FORK_XATTR_NAME, cmpfs::RESOURCE_FORK_XATTR_NAME);

    let image = HfsPlusImageBuilder::new()
        .add_file_with_xattrs(
            "both",
            b"x",
            0o644,
            &[(RESOURCE_FORK_XATTR_NAME, b"GHOST-RSRC")],
            b"REALRSRC",
        )
        .add_file_with_xattrs(
            "ghost_only",
            b"x",
            0o644,
            &[(RESOURCE_FORK_XATTR_NAME, b"GHOST-ONLY")],
            b"",
        )
        .add_folder("dir", 0o755)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image.clone())).unwrap();
    let entries = vol.list_directory("/").unwrap();
    let cnid = |name: &str| {
        entries
            .iter()
            .find(|e| e.name_str().unwrap() == name)
            .unwrap()
            .cnid
    };

    assert_eq!(
        vol.get_xattr("/both", RESOURCE_FORK_XATTR_NAME).unwrap(),
        Some(b"REALRSRC".to_vec())
    );
    assert_eq!(
        vol.get_xattr_by_id(cnid("both"), RESOURCE_FORK_XATTR_NAME)
            .unwrap(),
        Some(b"REALRSRC".to_vec())
    );
    assert_eq!(vol.read_resource_fork("/both").unwrap(), b"REALRSRC");

    assert_eq!(
        vol.get_xattr("/ghost_only", RESOURCE_FORK_XATTR_NAME)
            .unwrap(),
        None
    );
    assert_eq!(
        vol.get_xattr_by_id(cnid("ghost_only"), RESOURCE_FORK_XATTR_NAME)
            .unwrap(),
        None
    );
    assert_eq!(
        vol.get_xattr("/dir", RESOURCE_FORK_XATTR_NAME).unwrap(),
        None
    );
    assert_eq!(
        vol.get_xattr_by_id(CNID_ROOT_FOLDER, RESOURCE_FORK_XATTR_NAME)
            .unwrap(),
        None
    );

    // Low-level attributes::lookup still exposes the raw ghost B-tree record.
    let attrs_hdr = crate::btree::read_btree_header(
        &mut vol.reader,
        &vol.header.attributes_file,
        vol.header.block_size,
    )
    .unwrap();
    assert!(matches!(
        crate::attributes::lookup(
            &mut vol.reader,
            &attrs_hdr,
            cnid("both"),
            RESOURCE_FORK_XATTR_NAME
        )
        .unwrap(),
        Some(crate::attributes::AttrValue::Inline(ref data)) if data == b"GHOST-RSRC"
    ));

    // Even when attributes_file is absent (total_blocks == 0), routing works.
    let mut no_attrs = image;
    const ATTRS_FORK: usize = 1024 + 352;
    no_attrs[ATTRS_FORK..ATTRS_FORK + 80].fill(0);
    let mut vol = HfsVolume::open(Cursor::new(no_attrs)).unwrap();
    assert_eq!(
        vol.get_xattr("/both", RESOURCE_FORK_XATTR_NAME).unwrap(),
        Some(b"REALRSRC".to_vec())
    );
}

#[test]
fn catalog_record_flags_round_trip_and_helpers() {
    use catalog::{
        CatalogRecord, FLAG_FILE_LOCKED, FLAG_HAS_ATTRIBUTES, FLAG_HAS_CHILD_LINK,
        FLAG_HAS_DATE_ADDED, FLAG_HAS_FOLDER_COUNT, FLAG_HAS_LINK_CHAIN, FLAG_HAS_SECURITY,
        FLAG_THREAD_EXISTS,
    };

    let all_flags = FLAG_FILE_LOCKED
        | FLAG_THREAD_EXISTS
        | FLAG_HAS_ATTRIBUTES
        | FLAG_HAS_SECURITY
        | FLAG_HAS_FOLDER_COUNT
        | FLAG_HAS_LINK_CHAIN
        | FLAG_HAS_CHILD_LINK
        | FLAG_HAS_DATE_ADDED;
    let meta_flags = FLAG_HAS_ATTRIBUTES | FLAG_HAS_SECURITY | FLAG_HAS_DATE_ADDED;
    let locked_dir_flags = FLAG_FILE_LOCKED | meta_flags;

    let image = HfsPlusImageBuilder::new()
        .add_file("locked.txt", b"locked", 0o644)
        .set_last_file_flags(FLAG_FILE_LOCKED)
        .add_file("meta.txt", b"meta", 0o644)
        .set_last_file_flags(meta_flags)
        .add_file_with_xattrs(
            "unflagged.txt",
            b"body",
            0o644,
            &[("user.tag", b"val")],
            b"",
        )
        .add_folder("locked_dir", 0o755)
        .set_last_folder_flags(locked_dir_flags)
        .add_folder("all_flags_dir", 0o755)
        .set_last_folder_flags(all_flags)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(image)).unwrap();

    // Verify stat and stat_by_id round-trip and helper behavior.
    let locked_stat = vol.stat("/locked.txt").unwrap();
    assert_eq!(locked_stat.flags, FLAG_FILE_LOCKED);
    assert_eq!(
        vol.stat_by_id(locked_stat.cnid).unwrap().flags,
        FLAG_FILE_LOCKED
    );
    assert!(locked_stat.is_locked());
    assert!(!locked_stat.has_attributes());
    assert!(!locked_stat.has_security());
    assert!(!locked_stat.has_date_added());

    let meta_stat = vol.stat("/meta.txt").unwrap();
    assert_eq!(meta_stat.flags, meta_flags);
    assert_eq!(vol.stat_by_id(meta_stat.cnid).unwrap().flags, meta_flags);
    assert!(!meta_stat.is_locked());
    assert!(meta_stat.has_attributes());
    assert!(meta_stat.has_security());
    assert!(meta_stat.has_date_added());

    // FLAG_HAS_ATTRIBUTES clear must not suppress on-disk xattrs.
    let unflagged_stat = vol.stat("/unflagged.txt").unwrap();
    assert_eq!(unflagged_stat.flags, 0);
    assert!(!unflagged_stat.has_attributes());
    assert_eq!(
        vol.get_xattr("/unflagged.txt", "user.tag").unwrap(),
        Some(b"val".to_vec())
    );
    #[cfg(feature = "decmpfs")]
    assert_eq!(
        vol.list_xattrs("/unflagged.txt").unwrap(),
        vec![XattrEntry {
            name: "user.tag".to_string(),
            kind: XattrKind::User,
        }]
    );

    // Folders preserve raw flags (including FLAG_FILE_LOCKED), while
    // FileStat::is_locked() returns false to match macOS's folder exemption.
    let locked_dir_stat = vol.stat("/locked_dir").unwrap();
    assert_eq!(locked_dir_stat.flags, locked_dir_flags);
    assert_eq!(
        vol.stat_by_id(locked_dir_stat.cnid).unwrap().flags,
        locked_dir_flags
    );
    assert!(!locked_dir_stat.is_locked());
    assert!(locked_dir_stat.has_attributes());
    assert!(locked_dir_stat.has_security());
    assert!(locked_dir_stat.has_date_added());

    let all_dir_stat = vol.stat("/all_flags_dir").unwrap();
    assert_eq!(all_dir_stat.flags, all_flags);
    assert_eq!(vol.stat_by_id(all_dir_stat.cnid).unwrap().flags, all_flags);
    assert!(!all_dir_stat.is_locked());

    // Verify catalog::resolve_path round-trip and record helpers.
    let (locked_rec, _) = catalog::resolve_path(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        "/locked.txt",
    )
    .unwrap();
    let CatalogRecord::File(locked_file) = locked_rec else {
        panic!("expected file record");
    };
    assert_eq!(locked_file.flags, FLAG_FILE_LOCKED);
    assert_eq!(locked_file.permissions.owner_flags, 0);
    assert!(locked_file.is_locked());
    assert!(!locked_file.has_attributes());
    assert!(!locked_file.has_security());
    assert!(!locked_file.has_date_added());

    let (meta_rec, _) = catalog::resolve_path(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        "/meta.txt",
    )
    .unwrap();
    let CatalogRecord::File(meta_file) = meta_rec else {
        panic!("expected file record");
    };
    assert_eq!(meta_file.flags, meta_flags);
    assert!(!meta_file.is_locked());
    assert!(meta_file.has_attributes());
    assert!(meta_file.has_security());
    assert!(meta_file.has_date_added());

    let (unflagged_rec, _) = catalog::resolve_path(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        "/unflagged.txt",
    )
    .unwrap();
    let CatalogRecord::File(unflagged_file) = unflagged_rec else {
        panic!("expected file record");
    };
    assert_eq!(unflagged_file.flags, 0);
    assert!(!unflagged_file.has_attributes());

    let (dir_rec, _) = catalog::resolve_path(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        "/locked_dir",
    )
    .unwrap();
    let CatalogRecord::Folder(locked_folder) = dir_rec else {
        panic!("expected folder record");
    };
    assert_eq!(locked_folder.flags, locked_dir_flags);
    assert!(locked_folder.has_attributes());
    assert!(locked_folder.has_security());
    assert!(locked_folder.has_date_added());

    // Verify catalog::list_directory_records round-trip.
    let records = catalog::list_directory_records(
        &mut vol.reader,
        &vol.header,
        &vol.catalog_btree_header,
        CNID_ROOT_FOLDER,
    )
    .unwrap();
    let flags_for = |target: &str| {
        records
            .iter()
            .find(|r| r.name_str().unwrap() == target)
            .map(|r| match &r.record {
                CatalogRecord::File(f) => f.flags,
                CatalogRecord::Folder(d) => d.flags,
                _ => panic!("unexpected thread record"),
            })
            .unwrap()
    };
    assert_eq!(flags_for("locked.txt"), FLAG_FILE_LOCKED);
    assert_eq!(flags_for("meta.txt"), meta_flags);
    assert_eq!(flags_for("unflagged.txt"), 0);
    assert_eq!(flags_for("locked_dir"), locked_dir_flags);
    assert_eq!(flags_for("all_flags_dir"), all_flags);
}

#[test]
fn volume_attributes_and_journal_state_through_open() {
    use crate::{JournalState, VolumeAttributes};

    let dirty_img = HfsPlusImageBuilder::new()
        .volume_attributes(VolumeAttributes(
            VolumeAttributes::UNUSED_NODE_FIX | VolumeAttributes::JOURNALED,
        ))
        .journal_info_block(2)
        .add_file("hello.txt", b"pre-replay", 0o644)
        .build();

    let mut vol = HfsVolume::open(Cursor::new(dirty_img)).unwrap();
    assert_eq!(vol.journal_state(), JournalState::DirtyReplayPending);
    assert!(vol.volume_header().attributes.is_journaled());
    assert!(!vol.volume_header().attributes.is_cleanly_unmounted());
    assert_eq!(vol.volume_header().journal_info_block, 2);
    assert_eq!(vol.read_file("/hello.txt").unwrap(), b"pre-replay");

    let clean_img = HfsPlusImageBuilder::new()
        .volume_attributes(VolumeAttributes(
            VolumeAttributes::UNUSED_NODE_FIX
                | VolumeAttributes::JOURNALED
                | VolumeAttributes::UNMOUNTED,
        ))
        .journal_info_block(2)
        .build();
    let clean_vol = HfsVolume::open(Cursor::new(clean_img)).unwrap();
    assert_eq!(clean_vol.journal_state(), JournalState::Clean);
    assert!(clean_vol.volume_header().attributes.is_cleanly_unmounted());
}

#[test]
fn multi_node_catalog_and_attributes_index_descent() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .catalog_records_per_leaf(2)
        .attributes_records_per_leaf(2);
    for i in 0..8 {
        let name = format!("file_{i:02}.txt");
        let content = format!("payload-{i:02}");
        let k_a = format!("user.a_{i:02}");
        let v_a = format!("val-a-{i:02}");
        let k_b = format!("user.b_{i:02}");
        let v_b = format!("val-b-{i:02}");
        let xattrs = [
            (k_a.as_str(), v_a.as_bytes()),
            (k_b.as_str(), v_b.as_bytes()),
        ];
        builder.add_file_with_xattrs(&name, content.as_bytes(), 0o644, &xattrs, &[]);
    }
    let img = builder.build();
    let mut vol = HfsVolume::open(Cursor::new(&img)).unwrap();

    assert!(vol.catalog_btree_header.tree_depth >= 2);
    assert_eq!(vol.walk().unwrap().len(), 8);
    assert_eq!(vol.list_directory("/").unwrap().len(), 8);

    for i in 0..8 {
        let path = format!("/file_{i:02}.txt");
        let st = vol.stat(&path).unwrap();
        assert_eq!(vol.stat_by_id(st.cnid).unwrap().cnid, st.cnid);
        assert_eq!(
            vol.read_file(&path).unwrap(),
            format!("payload-{i:02}").as_bytes()
        );
        #[cfg(feature = "decmpfs")]
        {
            let xattrs = vol.list_xattrs(&path).unwrap();
            assert_eq!(xattrs.len(), 2, "{path}");
        }
        assert_eq!(
            vol.get_xattr(&path, &format!("user.a_{i:02}"))
                .unwrap()
                .as_deref(),
            Some(format!("val-a-{i:02}").as_bytes())
        );
        assert_eq!(
            vol.get_xattr(&path, &format!("user.b_{i:02}"))
                .unwrap()
                .as_deref(),
            Some(format!("val-b-{i:02}").as_bytes())
        );
    }

    // Verify attributes header also has index depth >= 2.
    let attrs_hdr = crate::btree::read_btree_header(
        &mut Cursor::new(&img),
        &vol.volume_header().attributes_file,
        vol.volume_header().block_size,
    )
    .unwrap();
    assert!(attrs_hdr.tree_depth >= 2);
}

#[test]
fn b1_catalog_overflow_extents_resolve_lazily() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .catalog_records_per_leaf(1)
        .fragment_catalog_extents(1);
    for i in 0..6 {
        let name = format!("cat_{i:02}.txt");
        let data = format!("data-{i:02}");
        builder.add_file(&name, data.as_bytes(), 0o644);
    }
    let img = builder.build();

    let mut vol = HfsVolume::open(Cursor::new(&img)).unwrap();
    // Open stays lazy and never resolves catalog overflow eagerly.
    assert!(vol.catalog_btree_header.needs_overflow());
    assert!(vol.extents_btree_header.is_none());

    let walked = vol.walk().unwrap();
    assert_eq!(walked.len(), 6);
    assert!(vol.catalog_btree_header.overflow_resolved);

    for i in 0..6 {
        let path = format!("/cat_{i:02}.txt");
        let st = vol.stat(&path).unwrap();
        assert_eq!(
            vol.read_file(&path).unwrap(),
            format!("data-{i:02}").as_bytes()
        );
        assert_eq!(vol.stat_by_id(st.cnid).unwrap().size, st.size);
    }

    // Without an extents overflow file, opening still succeeds, and hitting an
    // overflow node fails cleanly with InvalidBTree instead of looping.
    let mut no_ext_builder = HfsPlusImageBuilder::new();
    no_ext_builder
        .without_extents_file()
        .catalog_records_per_leaf(1)
        .fragment_catalog_extents(1);
    for i in 0..6 {
        no_ext_builder.add_file(&format!("cat_{i:02}.txt"), b"x", 0o644);
    }
    let no_ext_img = no_ext_builder.build();
    let mut no_ext_vol = HfsVolume::open(Cursor::new(no_ext_img)).unwrap();
    let err = no_ext_vol.walk().unwrap_err();
    assert!(
        matches!(err, crate::HfsPlusError::InvalidBTree(_)),
        "{err:?}"
    );
    assert!(no_ext_vol.catalog_btree_header.overflow_resolved);

    // Corrupting the extents overflow header does not break open() itself.
    let mut bad_ext = img.clone();
    let vh = vol.volume_header();
    let ext_off = vh.extents_file.extents[0].start_block as usize * vh.block_size as usize;
    bad_ext[ext_off + 8] = 0x77; // invalid node descriptor kind
    let mut bad_vol = HfsVolume::open(Cursor::new(bad_ext)).unwrap();
    let err = bad_vol.walk().unwrap_err();
    assert!(
        matches!(err, crate::HfsPlusError::InvalidBTree(_)),
        "{err:?}"
    );
}

#[test]
fn b1_attributes_overflow_extents_resolve_lazily() {
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .attributes_records_per_leaf(1)
        .fragment_attributes_extents(1);
    let xattrs: Vec<(String, Vec<u8>)> = (0..10)
        .map(|i| {
            (
                format!("user.attr_{i:02}"),
                format!("value-{i:02}").into_bytes(),
            )
        })
        .collect();
    let xattr_refs: Vec<(&str, &[u8])> = xattrs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_slice()))
        .collect();
    builder.add_file_with_xattrs("target.txt", b"ok", 0o644, &xattr_refs, &[]);
    let img = builder.build();

    let mut vol = HfsVolume::open(Cursor::new(img)).unwrap();
    // Open never touches the attributes or extents trees.
    assert!(vol.attributes_btree_header.is_none());
    assert!(vol.extents_btree_header.is_none());

    #[cfg(feature = "decmpfs")]
    {
        let listed = vol.list_xattrs("/target.txt").unwrap();
        assert_eq!(listed.len(), 10);
    }
    for (name, val) in &xattrs {
        assert_eq!(
            vol.get_xattr("/target.txt", name).unwrap().as_deref(),
            Some(val.as_slice()),
            "{name}"
        );
    }
}

#[test]
fn b2_straddling_btree_nodes_across_inline_and_overflow_extents() {
    // 512-byte blocks with 4096-byte nodes (8 blocks/node), fragmented into
    // 3-block extents separated by 0xEE-poisoned gap blocks. Every node past
    // the first straddles extent boundaries — including across extent 7 -> 8
    // (inline to overflow!).
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .block_size(512)
        .catalog_records_per_leaf(2)
        .attributes_records_per_leaf(2)
        .fragment_catalog_extents(3)
        .fragment_attributes_extents(3);
    for i in 0..8 {
        let k = format!("user.straddle_{i:02}");
        let v = format!("sv-{i:02}");
        let xattrs = [(k.as_str(), v.as_bytes())];
        builder.add_file_with_xattrs(
            &format!("s_{i:02}.bin"),
            format!("content-{i:02}").as_bytes(),
            0o644,
            &xattrs,
            &[],
        );
    }
    let img = builder.build();
    let mut vol = HfsVolume::open(Cursor::new(img)).unwrap();
    assert_eq!(vol.volume_header().block_size, 512);
    // Sanity check that the catalog fork genuinely overflows 8 inline extents.
    assert!(
        vol.volume_header().catalog_file.total_blocks
            > vol
                .volume_header()
                .catalog_file
                .extents
                .iter()
                .map(|e| e.block_count)
                .sum::<u32>()
    );

    let walked = vol.walk().unwrap();
    assert_eq!(walked.len(), 8);
    for i in 0..8 {
        let path = format!("/s_{i:02}.bin");
        assert_eq!(
            vol.read_file(&path).unwrap(),
            format!("content-{i:02}").as_bytes()
        );
        assert_eq!(
            vol.get_xattr(&path, &format!("user.straddle_{i:02}"))
                .unwrap()
                .as_deref(),
            Some(format!("sv-{i:02}").as_bytes())
        );
    }
}

#[test]
fn fork_reader_reads_and_seeks_across_overflow_extents() {
    use std::io::{Read, Seek, SeekFrom};

    let payload: Vec<u8> = (0..(14 * 4096 + 333))
        .map(|i| ((i * 31 + 7) & 0xFF) as u8)
        .collect();
    let mut builder = HfsPlusImageBuilder::new();
    builder
        .add_file("inline.bin", b"small", 0o644)
        .add_file("frag.bin", &payload, 0o644)
        .fragment_last_file_extents(1);
    let img = builder.build();

    let mut vol = HfsVolume::open(Cursor::new(&img)).unwrap();

    // Full sequential read via HfsVolume::open_file.
    let mut streamed = Vec::new();
    vol.open_file("/frag.bin")
        .unwrap()
        .read_to_end(&mut streamed)
        .unwrap();
    assert_eq!(streamed, payload);

    // Random SeekFrom::{Start, Current, End} across inline & overflow boundaries.
    let mut r = vol.open_file("/frag.bin").unwrap();
    let mut buf = [0u8; 500];
    let pos_overflow = 9 * 4096 - 200;
    assert_eq!(
        r.seek(SeekFrom::Start(pos_overflow as u64)).unwrap(),
        pos_overflow as u64
    );
    r.read_exact(&mut buf).unwrap();
    assert_eq!(&buf[..], &payload[pos_overflow..pos_overflow + 500]);

    assert_eq!(
        r.seek(SeekFrom::Current(-1000)).unwrap(),
        (pos_overflow + 500 - 1000) as u64
    );
    let cur = pos_overflow + 500 - 1000;
    r.read_exact(&mut buf[..64]).unwrap();
    assert_eq!(&buf[..64], &payload[cur..cur + 64]);

    let tail_pos = payload.len() - 100;
    assert_eq!(r.seek(SeekFrom::End(-100)).unwrap(), tail_pos as u64);
    let mut tail = Vec::new();
    r.read_to_end(&mut tail).unwrap();
    assert_eq!(tail, &payload[tail_pos..]);

    // Direct ForkReader::with_overflow_extents also matches.
    let mut raw = Cursor::new(&img);
    let vh = crate::VolumeHeader::parse(&mut raw).unwrap();
    let ext_hdr =
        crate::btree::read_btree_header(&mut raw, &vh.extents_file, vh.block_size).unwrap();
    let cat_hdr = crate::btree::read_btree_header_with_extents(
        &mut raw,
        &vh.catalog_file,
        vh.block_size,
        Some(&ext_hdr),
        crate::catalog::CNID_CATALOG_FILE,
    )
    .unwrap();
    let (rec, _) = catalog::resolve_path(&mut raw, &vh, &cat_hdr, "/frag.bin").unwrap();
    let crate::catalog::CatalogRecord::File(file_rec) = rec else {
        panic!("expected file record");
    };
    let mut direct = Vec::new();
    crate::extents::ForkReader::with_overflow_extents(
        &mut raw,
        &file_rec.data_fork,
        vh.block_size,
        Some(&ext_hdr),
        file_rec.file_id,
        crate::extents::FORK_TYPE_DATA,
    )
    .unwrap()
    .read_to_end(&mut direct)
    .unwrap();
    assert_eq!(direct, payload);

    // Inline-only open_file stays lazy even if extents_file is corrupt.
    let mut bad_ext = img.clone();
    let ext_off = vh.extents_file.extents[0].start_block as usize * vh.block_size as usize;
    bad_ext[ext_off + 8] = 0x77;
    let mut lazy_vol = HfsVolume::open(Cursor::new(bad_ext)).unwrap();
    let mut small = Vec::new();
    lazy_vol
        .open_file("/inline.bin")
        .unwrap()
        .read_to_end(&mut small)
        .unwrap();
    assert_eq!(small, b"small");
    assert!(lazy_vol.extents_btree_header.is_none());
}
