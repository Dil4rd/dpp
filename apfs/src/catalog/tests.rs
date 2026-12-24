//! Unit tests for the parent module, split out of `catalog.rs` for size.

use super::*;

#[test]
fn catalog_keys_compare_equal_only_when_oid_and_type_match() {
    // The scan predicates depend on this: a record is in range exactly when
    // the comparison is Equal, so they need no separate oid/type equality
    // check alongside the ordering.
    for oid_a in 0..4u64 {
        for type_a in 0..4u8 {
            for oid_b in 0..4u64 {
                for type_b in 0..4u8 {
                    let equal = compare_catalog_keys(oid_a, type_a, oid_b, type_b)
                        == std::cmp::Ordering::Equal;
                    assert_eq!(
                        equal,
                        oid_a == oid_b && type_a == type_b,
                        "({oid_a},{type_a}) vs ({oid_b},{type_b})"
                    );
                }
            }
        }
    }
}

#[test]
fn parses_xattr_value_header() {
    // flags=0x0006 (embedded), data_len=0x000e, data = "../README.txt\0"
    let value = [
        0x06, 0x00, 0x0e, 0x00, b'.', b'.', b'/', b'R', b'E', b'A', b'D', b'M', b'E', b'.', b't',
        b'x', b't', b'\0',
    ];
    assert_eq!(
        parse_xattr_value(&value).unwrap(),
        XattrValue::Embedded(b"../README.txt\0".to_vec())
    );
    // data_len larger than the record: clamp to the value length
    let short = [0x06, 0x00, 0xff, 0x00, b'a', b'b'];
    assert_eq!(
        parse_xattr_value(&short).unwrap(),
        XattrValue::Embedded(b"ab".to_vec())
    );
    // value shorter than the header: rejected rather than passed through
    assert!(parse_xattr_value(b"abc").is_err());
    // data-stream reference shorter than a j_xattr_dstream_t
    let dstream = [0x01, 0x00, 0x10, 0x00, 0xAA, 0xBB, 0xCC, 0xDD];
    assert!(parse_xattr_value(&dstream).is_err());
}

#[test]
fn parses_xattr_data_stream_reference() {
    // flags=XATTR_DATA_STREAM, then j_xattr_dstream_t: xattr_obj_id then a
    // j_dstream_t whose first field is the size.
    let mut value = vec![0x01, 0x00, 0x30, 0x00];
    value.extend_from_slice(&0x1234_5678_u64.to_le_bytes());
    value.extend_from_slice(&99_u64.to_le_bytes());
    value.extend_from_slice(&[0u8; 32]);

    assert_eq!(
        parse_xattr_value(&value).unwrap(),
        XattrValue::DataStream {
            obj_id: 0x1234_5678,
            size: 99,
        }
    );
}

/// Build an on-disk catalog key: `obj_id_and_type | name_len u16 | name | NUL`.
fn xattr_key(oid: u64, j_type: u8, name: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(8 + 2 + name.len() + 1);
    let obj_id_and_type = (oid & 0x0FFFFFFFFFFFFFFF) | ((j_type as u64) << 60);
    key.extend_from_slice(&obj_id_and_type.to_le_bytes());
    key.extend_from_slice(&((name.len() + 1) as u16).to_le_bytes());
    key.extend_from_slice(name.as_bytes());
    key.push(0);
    key
}

#[test]
fn xattr_key_layout_matches_on_disk_format() {
    let key = xattr_key(25, J_TYPE_XATTR, SYMLINK_XATTR_NAME);
    assert_eq!(key.len(), 31);
    assert_eq!(key[0], 0x19); // oid 25, low byte
    assert_eq!(key[7], 0x40); // J_TYPE_XATTR nibble
    assert_eq!(&key[8..10], &[0x15, 0x00]); // name_len 21, incl. NUL
    assert_eq!(&key[XATTR_KEY_NAME_OFFSET..], b"com.apple.fs.symlink\0");
}

#[test]
fn compares_xattr_keys_by_oid_then_type_then_name() {
    use std::cmp::Ordering;
    // The comparator matches against the NUL-terminated attribute name.
    let mut want = SYMLINK_XATTR_NAME.as_bytes().to_vec();
    want.push(0);

    let cmp = |key: &[u8], oid: u64| compare_xattr_key(key, oid, &want).expect("decodable key");

    // Exact match.
    assert_eq!(
        cmp(&xattr_key(25, J_TYPE_XATTR, SYMLINK_XATTR_NAME), 25),
        Ordering::Equal
    );

    // OID dominates, and is compared numerically -- not as little-endian
    // bytes, which would order 0x100 before 0x02.
    assert_eq!(
        cmp(&xattr_key(0x100, J_TYPE_XATTR, SYMLINK_XATTR_NAME), 0x02),
        Ordering::Greater
    );
    assert_eq!(
        cmp(&xattr_key(0x02, J_TYPE_XATTR, SYMLINK_XATTR_NAME), 0x100),
        Ordering::Less
    );

    // Same OID: the record type breaks the tie, even though it is packed
    // into the high nibble of obj_id_and_type.
    assert_eq!(cmp(&xattr_key(25, J_TYPE_INODE, ""), 25), Ordering::Less);
    assert_eq!(
        cmp(&xattr_key(25, J_TYPE_DIR_REC, ""), 25),
        Ordering::Greater
    );

    // Same OID and type: names order by bytes, ignoring the name_len field
    // that precedes them -- a longer name can still sort first.
    assert_eq!(
        cmp(
            &xattr_key(25, J_TYPE_XATTR, "com.apple.diskimages.recentcksum"),
            25
        ),
        Ordering::Less
    );
    assert_eq!(
        cmp(&xattr_key(25, J_TYPE_XATTR, "com.apple.quarantine"), 25),
        Ordering::Greater
    );

    // An undecodable key is an error, not an ordering: any guess would
    // steer the descent past the damage and report a record that exists
    // as absent.
    assert!(compare_xattr_key(b"short", 25, &want).is_err());
}

#[test]
fn test_drec_val_parse() {
    // Construct DrecVal bytes: file_id(u64) + date_added(i64) + flags(u16)
    let mut data = Vec::new();
    data.extend_from_slice(&42u64.to_le_bytes()); // file_id = 42
    data.extend_from_slice(&1000i64.to_le_bytes()); // date_added = 1000
    data.extend_from_slice(&DT_DIR.to_le_bytes()); // flags = DT_DIR (4)

    let drec = DrecVal::parse(&data).unwrap();
    assert_eq!(drec.file_id, 42);
    assert_eq!(drec.date_added, 1000);
    assert_eq!(drec.file_type(), DT_DIR);
}

#[test]
fn test_file_extent_val_parse() {
    // Construct FileExtentVal bytes: flags_and_length(u64) + phys_block_num(u64) + crypto_id(u64)
    // length() masks with lower 56 bits (0x00FFFFFFFFFFFFFF)
    let flags_and_length: u64 = 0xAB00_0000_0000_1000; // upper byte = flags 0xAB, lower 56 = 0x1000
    let mut data = Vec::new();
    data.extend_from_slice(&flags_and_length.to_le_bytes());
    data.extend_from_slice(&100u64.to_le_bytes()); // phys_block_num = 100
    data.extend_from_slice(&0u64.to_le_bytes()); // crypto_id = 0

    let extent = FileExtentVal::parse(&data).unwrap();
    assert_eq!(extent.length(), 0x1000);
    assert_eq!(extent.phys_block_num, 100);
    assert_eq!(extent.crypto_id, 0);
}

#[test]
fn test_file_extent_key_logical_address() {
    // j_file_extent_key_t is a j_key_t (one u64 of packed OID and type)
    // followed by the little-endian logical address, so the address
    // starts at byte 8.
    let mut key = Vec::new();
    let obj_id_and_type = (u64::from(J_TYPE_FILE_EXTENT) << 60) | 42;
    key.extend_from_slice(&obj_id_and_type.to_le_bytes());
    key.extend_from_slice(&8192u64.to_le_bytes());

    assert_eq!(parse_file_extent_logical_addr(&key).unwrap(), 8192);
}

#[test]
fn test_file_extent_key_too_short_is_rejected() {
    // A key with the j_key_t but no address must not silently read as 0,
    // which would stack every extent at the start of the file.
    let key = [0u8; 8];
    assert!(matches!(
        parse_file_extent_logical_addr(&key),
        Err(ApfsError::CorruptedData(_))
    ));
}

mod byte_names {
    use super::*;
    use crate::testtree::{self, Record};

    /// A root holding `names`, each a file whose OID is `100 + index`.
    fn resolve(names: &[&[u8]], path: &str) -> Result<u64> {
        let mut records: Vec<Record> = vec![testtree::inode(ROOT_DIR_RECORD, 1, INODE_DIR_TYPE)];
        for (i, name) in names.iter().enumerate() {
            let oid = 100 + i as u64;
            records.push(testtree::drec_bytes(ROOT_DIR_RECORD, name, oid, DT_REG));
            records.push(testtree::inode(oid, ROOT_DIR_RECORD, INODE_FILE_TYPE));
        }
        testtree::sort_catalog(&mut records);
        let cat = testtree::catalog(&records, 30);
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        resolve_oid_in(&mut reader, tree, path)
    }

    #[test]
    fn names_that_decode_alike_are_not_confused() {
        // Both decode to "x\u{FFFD}", which is also the name of a third,
        // valid, file. Each is reachable only by its own bytes.
        let names: [&[u8]; 3] = [b"x\xff", b"x\xfe", "x\u{FFFD}".as_bytes()];
        assert_eq!(resolve(&names, "/x\u{FFFD}").unwrap(), 102);
        // Neither invalid name matches a path made from the lossy form of
        // the other; with only invalid names present there is no match.
        let invalid: [&[u8]; 2] = [b"x\xff", b"x\xfe"];
        assert!(matches!(
            resolve(&invalid, "/x\u{FFFD}"),
            Err(ApfsError::FileNotFound(_))
        ));
    }

    #[test]
    fn a_valid_name_with_a_backslash_is_matched_exactly() {
        let names: [&[u8]; 1] = [b"a\\b"];
        assert_eq!(resolve(&names, "/a\\b").unwrap(), 100);
        assert!(resolve(&names, "/a/b").is_err());
    }
}

#[test]
fn display_names_are_distinct_for_distinct_bytes() {
    let cases: [(&[u8], &str); 7] = [
        ("caf\u{e9}".as_bytes(), "caf\u{e9}"),
        (b"x\xff", r"x\xff"),
        (b"x\xfe", r"x\xfe"),
        // The text of an escape is not an escape.
        (br"x\xff", r"x\\xff"),
        (br"a\b", r"a\\b"),
        (b"a/b", r"a\x2fb"),
        // A truncated sequence escapes byte by byte.
        (b"\xe2\x82z", r"\xe2\x82z"),
    ];
    for (bytes, shown) in cases {
        assert_eq!(display_name(bytes), shown, "{bytes:?}");
    }
}

mod large_tree {
    use super::*;
    use crate::stats;
    use crate::testtree::{self, Catalog, Record};

    const DIRS: u64 = 1000;
    const FILES_PER_DIR: u64 = 20;

    /// Root plus `DIRS` directories of `FILES_PER_DIR` files each, created in
    /// order, so the last directory's records sort near the end of the
    /// catalog: 42,001 records.
    fn large_catalog() -> (Catalog, u64, u64) {
        let mut records: Vec<Record> = vec![testtree::inode(ROOT_DIR_RECORD, 1, INODE_DIR_TYPE)];
        let mut next = 16;
        let (mut first, mut last) = (0, 0);
        for d in 0..DIRS {
            let dir = next;
            next += 1;
            if d == 0 {
                first = dir;
            }
            last = dir;
            records.push(testtree::drec(
                ROOT_DIR_RECORD,
                &format!("d{d:04}"),
                dir,
                DT_DIR,
            ));
            records.push(testtree::inode(dir, ROOT_DIR_RECORD, INODE_DIR_TYPE));
            for f in 0..FILES_PER_DIR {
                let file = next;
                next += 1;
                records.push(testtree::drec(dir, &format!("f{f:02}"), file, DT_REG));
                records.push(testtree::inode(file, dir, INODE_FILE_TYPE));
            }
        }
        testtree::sort_catalog(&mut records);
        (testtree::catalog(&records, 30), first, last)
    }

    fn list_counting(cat: &Catalog, dir: u64) -> (Vec<DirEntry>, u64) {
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        stats::reset();
        let entries = list_directory_in(&mut reader, tree, dir).unwrap();
        (entries, stats::node_reads())
    }

    /// Listing a directory costs a descent per record it reads, whatever the
    /// directory's position in the catalog: the scan used to read every node
    /// to the left of the range, so the newest directory cost the whole tree.
    #[test]
    fn listing_a_late_directory_reads_logarithmically_many_nodes() {
        let (cat, first, last) = large_catalog();
        let (first_entries, first_reads) = list_counting(&cat, first);
        let (last_entries, last_reads) = list_counting(&cat, last);
        assert_eq!(first_entries.len(), FILES_PER_DIR as usize);
        assert_eq!(last_entries.len(), FILES_PER_DIR as usize);
        assert!(last_entries.iter().all(|e| e.size > last));
        eprintln!(
            "{} catalog nodes; first directory {first_reads} reads, last {last_reads}",
            cat.nodes
        );
        // One scan plus FILES_PER_DIR inode lookups, each a root-to-leaf
        // descent of a 3-level catalog with a 2-level object map behind every
        // child pointer: on the order of 150 reads, against thousands for a
        // scan that walks the catalog from its start.
        assert!(
            last_reads <= 2 * first_reads,
            "late directory: {last_reads} reads, first: {first_reads}"
        );
        assert!(
            (last_reads as usize) < cat.nodes / 4,
            "late directory: {last_reads} reads of a {}-node catalog",
            cat.nodes
        );
    }

    /// The root's records sort first; every directory must still be found.
    #[test]
    fn a_large_root_lists_every_directory() {
        let (cat, _, _) = large_catalog();
        let (entries, _) = list_counting(&cat, ROOT_DIR_RECORD);
        assert_eq!(entries.len(), DIRS as usize);
    }
}

/// An inode and its xattrs are read in one descent, including when they sit
/// in different leaves: APFS leaves have no sibling pointers, so reading "a
/// bit further in this leaf" would silently miss the xattr.
mod inode_and_xattr {
    use super::*;
    use crate::stats;
    use crate::testtree::{self, Catalog, Record};

    /// Records per leaf. Odd, so inode records (every other record) land at
    /// every position within a leaf, the last one included.
    const PER_NODE: usize = 31;
    const LINKS: u64 = 400;

    fn target(oid: u64) -> Vec<u8> {
        format!("/target/{oid}\0").into_bytes()
    }

    /// The root and `LINKS` symlinks under it, each an inode followed by its
    /// `com.apple.fs.symlink` record. Returns the catalog and the records in
    /// on-disk order.
    fn symlinks() -> (Catalog, Vec<Record>) {
        let mut records = vec![testtree::inode(ROOT_DIR_RECORD, 1, INODE_DIR_TYPE)];
        for i in 0..LINKS {
            let oid = 16 + i;
            records.push(testtree::drec(
                ROOT_DIR_RECORD,
                &format!("l{i:04}"),
                oid,
                DT_LNK,
            ));
            records.push(testtree::inode(oid, ROOT_DIR_RECORD, INODE_SYMLINK_TYPE));
            records.push(testtree::xattr(oid, SYMLINK_XATTR_NAME, &target(oid)));
        }
        testtree::sort_catalog(&mut records);
        (testtree::catalog(&records, PER_NODE), records)
    }

    /// An OID whose inode is the last record of its leaf, so its xattr is the
    /// first record of the next one. `testtree` fills leaves `PER_NODE`
    /// records at a time, in order.
    fn straddling(records: &[Record]) -> u64 {
        (0..records.len() - 1)
            .find(|&i| {
                i % PER_NODE == PER_NODE - 1
                    && decode_catalog_key(&records[i].0).unwrap().1 == J_TYPE_INODE
                    && decode_catalog_key(&records[i + 1].0).unwrap().1 == J_TYPE_XATTR
            })
            .map(|i| decode_catalog_key(&records[i].0).unwrap().0)
            .expect("some inode ends a leaf")
    }

    #[test]
    fn an_xattr_in_the_next_leaf_is_found() {
        let (cat, records) = symlinks();
        let oid = straddling(&records);
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        let (inode, xattr) =
            lookup_inode_and_xattr_in(&mut reader, tree, oid, |_| Some(SYMLINK_XATTR_NAME))
                .unwrap();
        assert_eq!(inode.kind(), INODE_SYMLINK_TYPE);
        assert_eq!(xattr, Some(XattrValue::Embedded(target(oid))));
        // The xattr lookup on its own agrees.
        let alone = lookup_xattr_value_in(&mut reader, tree, oid, SYMLINK_XATTR_NAME).unwrap();
        assert_eq!(alone, xattr);
    }

    #[test]
    fn every_listed_symlink_comes_with_its_target() {
        let (cat, _) = symlinks();
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        let listed = list_directory_with_xattr_in(&mut reader, tree, ROOT_DIR_RECORD, |kind| {
            (kind == EntryKind::Symlink).then_some(SYMLINK_XATTR_NAME)
        })
        .unwrap();
        assert_eq!(listed.len(), LINKS as usize);
        for (entry, xattr) in listed {
            assert_eq!(entry.kind, EntryKind::Symlink);
            assert_eq!(
                xattr,
                Some(XattrValue::Embedded(target(entry.oid))),
                "{}",
                entry.name
            );
        }
    }

    #[test]
    fn a_missing_xattr_or_inode_is_reported_as_such() {
        let (cat, _) = symlinks();
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        let (_, xattr) =
            lookup_inode_and_xattr_in(&mut reader, tree, 16, |_| Some("com.apple.decmpfs"))
                .unwrap();
        assert_eq!(xattr, None);
        let err = lookup_inode_and_xattr_in(&mut reader, tree, 16 + LINKS, |_| None).unwrap_err();
        assert!(matches!(err, ApfsError::FileNotFound(_)), "{err:?}");
    }

    /// One descent reads fewer nodes than the inode and xattr lookups
    /// separately.
    #[test]
    fn one_descent_reads_fewer_nodes_than_two_lookups() {
        let (cat, records) = symlinks();
        let oid = 16 + LINKS / 2;
        assert_ne!(oid, straddling(&records));
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        stats::reset();
        lookup_inode_and_xattr_in(&mut reader, tree, oid, |_| Some(SYMLINK_XATTR_NAME)).unwrap();
        let combined = stats::node_reads();
        stats::reset();
        lookup_inode_in(&mut reader, tree, oid).unwrap();
        lookup_xattr_value_in(&mut reader, tree, oid, SYMLINK_XATTR_NAME).unwrap();
        let separate = stats::node_reads();
        assert!(
            combined < separate,
            "combined {combined}, separate {separate}"
        );
    }

    /// An inode that opens a leaf has that leaf's separator for its key. The
    /// descent goes straight to it, as the inode lookup alone does, rather
    /// than through the leaf before, where nothing can match.
    #[test]
    fn an_inode_opening_a_leaf_costs_no_extra_leaf() {
        let (cat, records) = symlinks();
        let oid = (PER_NODE..records.len())
            .step_by(PER_NODE)
            .map(|i| decode_catalog_key(&records[i].0).unwrap())
            .find(|&(_, ty)| ty == J_TYPE_INODE)
            .map(|(oid, _)| oid)
            .expect("some leaf opens with an inode");
        let mut cache = NodeCache::disabled();
        let tree =
            &mut CatalogTree::unsealed(cat.root, cat.omap_root, testtree::BLOCK_SIZE, &mut cache);
        let mut reader = cat.disk.reader();
        stats::reset();
        lookup_inode_in(&mut reader, tree, oid).unwrap();
        let alone = stats::node_reads();
        stats::reset();
        let (_, xattr) =
            lookup_inode_and_xattr_in(&mut reader, tree, oid, |_| Some(SYMLINK_XATTR_NAME))
                .unwrap();
        assert_eq!(xattr, Some(XattrValue::Embedded(target(oid))));
        assert_eq!(stats::node_reads(), alone);
    }
}
