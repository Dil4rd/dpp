//! Unit tests for the parent module, split out of `btree.rs` for size.

use super::*;
use crate::fletcher;
use std::io::Cursor;

const BLOCK_SIZE: u32 = 4096;

/// Build a single-entry root leaf node in a checksummed 4 KiB block.
///
/// Layout: object header (32) | node header (24) | TOC (8) | key area |
/// ... | value | BTreeInfo (40, root only). One variable-size entry:
/// key = 8-byte LE u64, value = 8-byte LE u64.
pub(super) fn synthetic_root_leaf(key: u64, value: u64) -> Vec<u8> {
    let mut block = vec![0u8; BLOCK_SIZE as usize];

    // Object header: checksum filled last; oid 1, xid 1, type BTREE, subtype 0.
    block[8..16].copy_from_slice(&1u64.to_le_bytes());
    block[16..24].copy_from_slice(&1u64.to_le_bytes());
    block[24..28].copy_from_slice(&object::OBJECT_TYPE_BTREE.to_le_bytes());

    // Node header at 32: root+leaf, level 0, one key, TOC space 8 bytes.
    let nh = ObjectHeader::SIZE;
    block[nh..nh + 2].copy_from_slice(&(BTNODE_ROOT | BTNODE_LEAF).to_le_bytes());
    block[nh + 4..nh + 8].copy_from_slice(&1u32.to_le_bytes());
    block[nh + 10..nh + 12].copy_from_slice(&8u16.to_le_bytes());

    // TOC at 56: key_off 0, key_len 8, val_off 8, val_len 8.
    let toc = nh + BTreeNodeHeader::SIZE;
    block[toc..toc + 2].copy_from_slice(&0u16.to_le_bytes());
    block[toc + 2..toc + 4].copy_from_slice(&8u16.to_le_bytes());
    block[toc + 4..toc + 6].copy_from_slice(&8u16.to_le_bytes());
    block[toc + 6..toc + 8].copy_from_slice(&8u16.to_le_bytes());

    // Key area at 64.
    let key_area = toc + 8;
    block[key_area..key_area + 8].copy_from_slice(&key.to_le_bytes());

    // Value grows down from val_area_end = block end minus BTreeInfo.
    let val_area_end = BLOCK_SIZE as usize - BTreeInfo::SIZE;
    block[val_area_end - 8..val_area_end].copy_from_slice(&value.to_le_bytes());

    // BTreeInfo: node_size, one key, one node; sizes 0 = variable.
    block[val_area_end + 4..val_area_end + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
    block[val_area_end + 24..val_area_end + 32].copy_from_slice(&1u64.to_le_bytes());
    block[val_area_end + 32..val_area_end + 40].copy_from_slice(&1u64.to_le_bytes());

    let checksum = fletcher::fletcher64(&block[8..]);
    block[..8].copy_from_slice(&checksum.to_le_bytes());
    block
}

fn compare_to(search: u64) -> impl Fn(&[u8]) -> Result<std::cmp::Ordering> {
    move |key: &[u8]| {
        let k = u64::from_le_bytes(key.try_into().expect("8-byte key"));
        Ok(k.cmp(&search))
    }
}

#[test]
fn lookup_reads_a_checksummed_node() {
    let block = synthetic_root_leaf(42, 7);
    let mut reader = Cursor::new(block);
    let found = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect("lookup on a valid node");
    assert_eq!(found.as_deref(), Some(&7u64.to_le_bytes()[..]));
}

#[test]
fn lookup_rejects_a_corrupt_node() {
    let mut block = synthetic_root_leaf(42, 7);
    block[100] ^= 0xFF;
    let mut reader = Cursor::new(block);
    let err = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect_err("corrupt node must not be traversed");
    assert!(matches!(err, ApfsError::InvalidChecksum), "{err:?}");
}

#[test]
fn comparator_errors_propagate_instead_of_reading_as_a_miss() {
    let block = synthetic_root_leaf(42, 7);
    let mut reader = Cursor::new(block);
    let failing = |_key: &[u8]| -> Result<std::cmp::Ordering> {
        Err(ApfsError::CorruptedData("undecodable key".into()))
    };
    let err = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &failing,
        None,
    )
    .expect_err("an undecodable key must fail the lookup, not report a miss");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

#[test]
fn scan_rejects_a_corrupt_node() {
    let mut block = synthetic_root_leaf(42, 7);
    block[100] ^= 0xFF;
    let mut reader = Cursor::new(block);
    let err = btree_scan(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect_err("corrupt node must not be scanned");
    assert!(matches!(err, ApfsError::InvalidChecksum), "{err:?}");
}

/// Recompute and store the Fletcher-64 checksum after mutating a block, so the
/// mutated block passes `object::read_object`'s checksum gate and reaches
/// `BTreeNode::parse` the way a real on-disk block would.
fn reseal(block: &mut [u8]) {
    let checksum = fletcher::fletcher64(&block[8..]);
    block[..8].copy_from_slice(&checksum.to_le_bytes());
}

// The three tests below feed `BTreeNode::parse` (through the real `btree_lookup`
// path, checksum and all) blocks whose on-disk u16 offset fields are out of
// range — the shape a stale/foreign pointer or a corrupt node takes once it
// passes the checksum. Each used to panic, which is why the `startup-disk`
// crate wraps this reader in `std::panic::catch_unwind`. They must now fail
// with `ApfsError::InvalidBTree` so the parser degrades to a reported error
// instead of a crash.

/// Crash A (was `btree.rs` "range start index N out of range"): a
/// `btn_table_space_off` large enough to push `toc_start` past the block end.
/// Panicked in both debug and release.
#[test]
fn parse_rejects_out_of_range_table_space_off() {
    let mut block = synthetic_root_leaf(42, 7);
    // btn_table_space_off is at node_header + 8 (u16 LE).
    let off = ObjectHeader::SIZE + 8;
    block[off..off + 2].copy_from_slice(&0xF000u16.to_le_bytes());
    reseal(&mut block);
    let mut reader = Cursor::new(block);
    let err = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect_err("a table space offset past the block must be rejected, not panic");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

/// Crash C (was `btree.rs` "attempt to subtract with overflow"): a TOC `val_off`
/// larger than the value area, underflowing `val_area_end - val_off`. Panicked
/// in debug; in release it wrapped and was caught one check later.
#[test]
fn parse_rejects_out_of_range_value_off() {
    let mut block = synthetic_root_leaf(42, 7);
    // The single TOC entry's val_off is at (node_header + 24) + 4 (u16 LE).
    let toc = ObjectHeader::SIZE + BTreeNodeHeader::SIZE;
    block[toc + 4..toc + 6].copy_from_slice(&0xFFFFu16.to_le_bytes());
    reseal(&mut block);
    let mut reader = Cursor::new(block);
    let err = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect_err("a value offset past the value area must be rejected, not panic");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

/// Latent over-allocation: `btn_nkeys` is a u32 read straight from disk and used
/// to size the TOC `Vec`. A huge count would try to allocate tens of gigabytes
/// and `abort` — which `catch_unwind` cannot even intercept. The count must not
/// drive the allocation; the parse must fail cleanly instead.
#[test]
fn parse_rejects_implausible_key_count() {
    let mut block = synthetic_root_leaf(42, 7);
    // btn_nkeys is at node_header + 4 (u32 LE).
    let off = ObjectHeader::SIZE + 4;
    block[off..off + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    reseal(&mut block);
    let mut reader = Cursor::new(block);
    // Must return promptly with an error rather than aborting on a giant alloc.
    let err = btree_lookup(
        &mut reader,
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(42),
        None,
    )
    .expect_err("an implausible key count must be rejected, not over-allocate");
    assert!(
        matches!(err, ApfsError::InvalidBTree(_) | ApfsError::Io(_)),
        "{err:?}"
    );
}

/// Build a checksummed node block holding `entries` as 8-byte keys and 8-byte
/// values, in the order given. A root node (flags include `BTNODE_ROOT`) gets
/// a BTreeInfo footer. In an internal node each value is a child's block
/// number, since these tests use physical trees.
fn synthetic_node(flags: u16, level: u16, entries: &[(u64, u64)]) -> Vec<u8> {
    let mut block = vec![0u8; BLOCK_SIZE as usize];
    block[8..16].copy_from_slice(&1u64.to_le_bytes());
    block[16..24].copy_from_slice(&1u64.to_le_bytes());
    block[24..28].copy_from_slice(&object::OBJECT_TYPE_BTREE.to_le_bytes());

    let n = entries.len();
    let nh = ObjectHeader::SIZE;
    block[nh..nh + 2].copy_from_slice(&flags.to_le_bytes());
    block[nh + 2..nh + 4].copy_from_slice(&level.to_le_bytes());
    block[nh + 4..nh + 8].copy_from_slice(&(n as u32).to_le_bytes());
    block[nh + 10..nh + 12].copy_from_slice(&((8 * n) as u16).to_le_bytes());

    let root = flags & BTNODE_ROOT != 0;
    let val_area_end = if root {
        BLOCK_SIZE as usize - BTreeInfo::SIZE
    } else {
        BLOCK_SIZE as usize
    };
    let toc = nh + BTreeNodeHeader::SIZE;
    let key_area = toc + 8 * n;
    for (i, (key, value)) in entries.iter().enumerate() {
        let t = toc + 8 * i;
        let val_off = 8 * (i + 1);
        block[t..t + 2].copy_from_slice(&((8 * i) as u16).to_le_bytes());
        block[t + 2..t + 4].copy_from_slice(&8u16.to_le_bytes());
        block[t + 4..t + 6].copy_from_slice(&(val_off as u16).to_le_bytes());
        block[t + 6..t + 8].copy_from_slice(&8u16.to_le_bytes());
        block[key_area + 8 * i..key_area + 8 * i + 8].copy_from_slice(&key.to_le_bytes());
        block[val_area_end - val_off..val_area_end - val_off + 8]
            .copy_from_slice(&value.to_le_bytes());
    }
    if root {
        block[val_area_end + 4..val_area_end + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
    }
    reseal(&mut block);
    block
}

fn disk(blocks: &[Vec<u8>]) -> Cursor<Vec<u8>> {
    Cursor::new(blocks.concat())
}

fn match_all(_key: &[u8]) -> Result<std::cmp::Ordering> {
    Ok(std::cmp::Ordering::Equal)
}

#[test]
fn lookup_descends_a_two_level_tree() {
    let root = synthetic_node(BTNODE_ROOT, 1, &[(1, 1)]);
    let leaf = synthetic_node(BTNODE_LEAF, 0, &[(5, 9)]);
    let found = btree_lookup(
        &mut disk(&[root, leaf]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(5),
        None,
    )
    .expect("a valid two-level tree is read");
    assert_eq!(found.as_deref(), Some(&9u64.to_le_bytes()[..]));
}

/// An index node whose child pointer is its own block. Lookup and scan both
/// recursed on it until the stack overflowed, an abort `catch_unwind` cannot
/// intercept.
#[test]
fn lookup_rejects_a_node_that_points_at_itself() {
    let root = synthetic_node(BTNODE_ROOT, 1, &[(1, 0)]);
    let err = btree_lookup(
        &mut disk(&[root]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(5),
        None,
    )
    .expect_err("a self-referencing node must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn scan_rejects_a_node_that_points_at_itself() {
    let root = synthetic_node(BTNODE_ROOT, 1, &[(1, 0)]);
    let err = btree_scan(
        &mut disk(&[root]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &match_all,
        None,
    )
    .expect_err("a self-referencing node must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

/// Two index entries pointing at one leaf made a scan collect that leaf twice;
/// nested, the duplication multiplies.
#[test]
fn scan_rejects_a_subtree_reached_twice() {
    let root = synthetic_node(BTNODE_ROOT, 1, &[(1, 1), (2, 1)]);
    let leaf = synthetic_node(BTNODE_LEAF, 0, &[(1, 7)]);
    let err = btree_scan(
        &mut disk(&[root, leaf]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &match_all,
        None,
    )
    .expect_err("a node reached twice must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn lookup_rejects_a_leaf_flag_that_disagrees_with_the_level() {
    let root = synthetic_node(BTNODE_ROOT | BTNODE_LEAF, 3, &[(5, 9)]);
    let err = btree_lookup(
        &mut disk(&[root]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(5),
        None,
    )
    .expect_err("a leaf above level 0 must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

#[test]
fn lookup_rejects_a_tree_deeper_than_the_limit() {
    let root = synthetic_node(BTNODE_ROOT, MAX_BTREE_DEPTH, &[(1, 1)]);
    let err = btree_lookup(
        &mut disk(&[root]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(5),
        None,
    )
    .expect_err("a level past the depth limit must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

/// Keys stored out of order tripped a debug assertion, a panic on untrusted
/// input. The check only runs in debug builds.
#[cfg(debug_assertions)]
#[test]
fn lookup_rejects_keys_out_of_order() {
    let root = synthetic_node(BTNODE_ROOT | BTNODE_LEAF, 0, &[(5, 1), (1, 2)]);
    let err = btree_lookup(
        &mut disk(&[root]),
        &mut NodeCache::disabled(),
        0,
        BLOCK_SIZE,
        0,
        0,
        &compare_to(3),
        None,
    )
    .expect_err("out-of-order keys must be rejected");
    assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
}

// Sealed (hashed, headerless) trees. Every constant below is written out from
// the Apple File System Reference (2020-06-22) rather than taken from the
// crate, so a wrong crate constant fails these tests instead of being copied
// into them: BTNODE_ROOT 0x1, BTNODE_LEAF 0x2, BTNODE_FIXED_KV_SIZE 0x4,
// BTNODE_HASHED 0x8, BTNODE_NOHEADER 0x10, BTREE_HASHED 0x80, BTREE_NOHEADER
// 0x100, APFS_HASH_SHA256 0x1, OBJ_PHYSICAL 0x40000000, OBJECT_TYPE_BTREE 0x2,
// OBJECT_TYPE_OMAP 0xB. The 40-byte index value (oid + SHA-256) and the
// child OID relative to the tree's own OID are what both real cryptexes store
// and what linux-apfs-rw `apfs_child_from_query` reads.

mod sealed {
    use super::*;
    use crate::integrity::{HashType, Seal};
    use sha2::{Digest, Sha256};

    const SPEC_ROOT: u16 = 0x1;
    const SPEC_LEAF: u16 = 0x2;
    const SPEC_FIXED_KV: u16 = 0x4;
    const SPEC_HASHED: u16 = 0x8;
    const SPEC_NOHEADER: u16 = 0x10;
    const SPEC_BTREE_HASHED: u32 = 0x80;
    const SPEC_BTREE_NOHEADER: u32 = 0x100;
    const SPEC_HASH_SHA256: u32 = 0x1;

    /// The catalog's virtual OID; child OIDs in index values are relative to it.
    const BASE_OID: u64 = 1000;
    /// Disk layout: block 0 the omap, 1 the catalog root, 2 and 3 leaves.
    const ROOT_BLOCK: u64 = 1;

    /// A physical, checksummed object map root leaf mapping each
    /// `(oid, paddr)`: fixed-size 16-byte keys `(oid, xid)` and values
    /// `(flags u32, size u32, paddr u64)`, 4-byte `kvoff_t` TOC entries.
    fn omap(mappings: &[(u64, u64)]) -> Vec<u8> {
        let mut block = vec![0u8; BLOCK_SIZE as usize];
        block[24..28].copy_from_slice(&(0x4000_0000u32 | 0x2).to_le_bytes());
        block[28..32].copy_from_slice(&0xBu32.to_le_bytes());
        let n = mappings.len();
        block[32..34].copy_from_slice(&(SPEC_ROOT | SPEC_LEAF | SPEC_FIXED_KV).to_le_bytes());
        block[36..40].copy_from_slice(&(n as u32).to_le_bytes());
        block[42..44].copy_from_slice(&((4 * n) as u16).to_le_bytes());
        let key_area = 56 + 4 * n;
        let val_end = BLOCK_SIZE as usize - 40;
        for (i, &(oid, paddr)) in mappings.iter().enumerate() {
            let t = 56 + 4 * i;
            block[t..t + 2].copy_from_slice(&((16 * i) as u16).to_le_bytes());
            block[t + 2..t + 4].copy_from_slice(&((16 * (i + 1)) as u16).to_le_bytes());
            let k = key_area + 16 * i;
            block[k..k + 8].copy_from_slice(&oid.to_le_bytes());
            block[k + 8..k + 16].copy_from_slice(&1u64.to_le_bytes());
            let v = val_end - 16 * (i + 1);
            block[v + 4..v + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
            block[v + 8..v + 16].copy_from_slice(&paddr.to_le_bytes());
        }
        // btree_info_fixed_t: bt_flags, node size, key size 16, value size 16.
        block[val_end + 4..val_end + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
        block[val_end + 8..val_end + 12].copy_from_slice(&16u32.to_le_bytes());
        block[val_end + 12..val_end + 16].copy_from_slice(&16u32.to_le_bytes());
        reseal(&mut block);
        block
    }

    /// A headerless node: 32 zero bytes where the object header would be,
    /// then the node header, variable-size `kvloc_t` TOC entries, 8-byte keys
    /// and the given values. A root gets a BTreeInfo footer with `bt_flags`.
    fn headerless(flags: u16, level: u16, entries: &[(u64, Vec<u8>)], bt_flags: u32) -> Vec<u8> {
        let mut block = vec![0u8; BLOCK_SIZE as usize];
        let n = entries.len();
        block[32..34].copy_from_slice(&flags.to_le_bytes());
        block[34..36].copy_from_slice(&level.to_le_bytes());
        block[36..40].copy_from_slice(&(n as u32).to_le_bytes());
        block[42..44].copy_from_slice(&((8 * n) as u16).to_le_bytes());
        let root = flags & SPEC_ROOT != 0;
        let val_end = BLOCK_SIZE as usize - if root { 40 } else { 0 };
        let key_area = 56 + 8 * n;
        let mut val_off = 0;
        for (i, (key, value)) in entries.iter().enumerate() {
            val_off += value.len();
            let t = 56 + 8 * i;
            block[t..t + 2].copy_from_slice(&((8 * i) as u16).to_le_bytes());
            block[t + 2..t + 4].copy_from_slice(&8u16.to_le_bytes());
            block[t + 4..t + 6].copy_from_slice(&(val_off as u16).to_le_bytes());
            block[t + 6..t + 8].copy_from_slice(&(value.len() as u16).to_le_bytes());
            block[key_area + 8 * i..key_area + 8 * i + 8].copy_from_slice(&key.to_le_bytes());
            block[val_end - val_off..val_end - val_off + value.len()].copy_from_slice(value);
        }
        if root {
            block[val_end..val_end + 4].copy_from_slice(&bt_flags.to_le_bytes());
            block[val_end + 4..val_end + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
        }
        block
    }

    fn leaf(key: u64, value: u64) -> Vec<u8> {
        let flags = SPEC_LEAF | SPEC_HASHED | SPEC_NOHEADER;
        headerless(flags, 0, &[(key, value.to_le_bytes().to_vec())], 0)
    }

    /// `btn_index_node_val_t` as real volumes store it: the relative child
    /// OID, then the child's SHA-256, padded with `pad` zero bytes.
    fn index_value(relative_oid: u64, child: &[u8], pad: usize) -> Vec<u8> {
        let mut value = relative_oid.to_le_bytes().to_vec();
        value.extend_from_slice(&Sha256::digest(child));
        value.extend(std::iter::repeat_n(0, pad));
        value
    }

    fn root(entries: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let flags = SPEC_ROOT | SPEC_HASHED | SPEC_NOHEADER;
        headerless(flags, 1, entries, SPEC_BTREE_HASHED | SPEC_BTREE_NOHEADER)
    }

    fn seal_for(root: &[u8]) -> Seal {
        Seal {
            hash: HashType::from_raw(SPEC_HASH_SHA256).unwrap(),
            base_oid: BASE_OID,
            root_hash: Sha256::digest(root).to_vec(),
            broken: false,
            verify: true,
        }
    }

    /// The catalog root, one leaf under it, and an omap for both.
    fn one_leaf_tree() -> (Vec<u8>, Vec<u8>) {
        let leaf = leaf(5, 9);
        let root = root(&[(0, index_value(1, &leaf, 0))]);
        (root, leaf)
    }

    fn lookup(blocks: &[Vec<u8>], seal: &Seal, key: u64) -> Result<Option<Vec<u8>>> {
        btree_lookup_sealed(
            &mut disk(blocks),
            &mut NodeCache::disabled(),
            ROOT_BLOCK,
            BLOCK_SIZE,
            &compare_to(key),
            0,
            seal,
        )
    }

    fn map() -> Vec<u8> {
        omap(&[(BASE_OID + 1, 2), (BASE_OID + 2, 3)])
    }

    #[test]
    fn a_verified_child_is_read() {
        let (root, leaf) = one_leaf_tree();
        let seal = seal_for(&root);
        let found = lookup(&[map(), root, leaf], &seal, 5).unwrap();
        assert_eq!(found.as_deref(), Some(&9u64.to_le_bytes()[..]));
    }

    #[test]
    fn a_child_whose_hash_mismatches_is_rejected() {
        let (root, mut leaf) = one_leaf_tree();
        let seal = seal_for(&root);
        // Change only an unused byte: the node still parses, so only the hash
        // can catch it.
        leaf[2048] ^= 1;
        let err = lookup(&[map(), root, leaf], &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }

    #[test]
    fn a_root_that_mismatches_the_root_hash_is_rejected() {
        let (root, leaf) = one_leaf_tree();
        let mut seal = seal_for(&root);
        seal.root_hash[0] ^= 1;
        let err = lookup(&[map(), root, leaf], &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }

    /// The same blocks read as an unsealed tree fail: a headerless node has no
    /// valid Fletcher checksum, which is the failure every real sealed volume
    /// produced before hashes were verified.
    #[test]
    fn a_headerless_node_fails_the_checksum_path() {
        let (root, leaf) = one_leaf_tree();
        let err = btree_lookup(
            &mut disk(&[map(), root, leaf]),
            &mut NodeCache::disabled(),
            ROOT_BLOCK,
            BLOCK_SIZE,
            0,
            0,
            &compare_to(5),
            Some(0),
        )
        .unwrap_err();
        assert!(matches!(err, ApfsError::InvalidChecksum), "{err:?}");
    }

    /// A scan visits every child, each verified. The second index value uses
    /// the reference's literal 72-byte layout (64-byte hash field, padded).
    #[test]
    fn a_scan_verifies_every_child() {
        let (a, b) = (leaf(5, 9), leaf(7, 11));
        let root = root(&[(0, index_value(1, &a, 0)), (6, index_value(2, &b, 64 - 32))]);
        let seal = seal_for(&root);
        let blocks = [map(), root, a, b.clone()];
        let found = btree_scan_sealed(
            &mut disk(&blocks),
            &mut NodeCache::disabled(),
            ROOT_BLOCK,
            BLOCK_SIZE,
            &match_all,
            0,
            &seal,
        )
        .unwrap();
        assert_eq!(found.len(), 2);

        let mut tampered = b;
        tampered[2048] ^= 1;
        let blocks = [
            blocks[0].clone(),
            blocks[1].clone(),
            blocks[2].clone(),
            tampered,
        ];
        let err = btree_scan_sealed(
            &mut disk(&blocks),
            &mut NodeCache::disabled(),
            ROOT_BLOCK,
            BLOCK_SIZE,
            &match_all,
            0,
            &seal,
        )
        .unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }

    /// An 8-byte index value carries no hash; in a sealed tree it is malformed.
    #[test]
    fn an_index_value_without_a_hash_is_rejected() {
        let leaf = leaf(5, 9);
        let root = root(&[(0, 1u64.to_le_bytes().to_vec())]);
        let seal = seal_for(&root);
        let err = lookup(&[map(), root, leaf], &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::InvalidBTree(_)), "{err:?}");
    }

    #[test]
    fn an_index_node_without_the_hashed_flag_is_rejected() {
        let leaf = leaf(5, 9);
        let root = headerless(
            SPEC_ROOT | SPEC_NOHEADER,
            1,
            &[(0, index_value(1, &leaf, 0))],
            SPEC_BTREE_HASHED | SPEC_BTREE_NOHEADER,
        );
        let seal = seal_for(&root);
        let err = lookup(&[map(), root, leaf], &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }

    #[test]
    fn a_root_without_the_tree_flags_is_unsupported() {
        let leaf = leaf(5, 9);
        let root = headerless(
            SPEC_ROOT | SPEC_HASHED | SPEC_NOHEADER,
            1,
            &[(0, index_value(1, &leaf, 0))],
            0,
        );
        let seal = seal_for(&root);
        let err = lookup(&[map(), root, leaf], &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::Unsupported(_)), "{err:?}");
    }

    /// The crate's flag constants agree with the reference.
    #[test]
    fn flag_constants_match_the_reference() {
        assert_eq!(BTNODE_HASHED, SPEC_HASHED);
        assert_eq!(BTNODE_NOHEADER, SPEC_NOHEADER);
        assert_eq!(BTREE_HASHED, SPEC_BTREE_HASHED);
        assert_eq!(BTREE_NOHEADER, SPEC_BTREE_NOHEADER);
        assert_eq!(BTREE_PHYSICAL, 0x10);
    }

    /// With seal verification off the same tampered child is read: the hash
    /// chain is skipped, the node's structure is still checked.
    #[test]
    fn a_tampered_child_is_read_with_verification_off() {
        let (root, mut leaf) = one_leaf_tree();
        let mut seal = seal_for(&root);
        seal.verify = false;
        leaf[2048] ^= 1;
        let found = lookup(&[map(), root, leaf], &seal, 5).unwrap();
        assert_eq!(found.as_deref(), Some(&9u64.to_le_bytes()[..]));
    }

    fn lookup_cached(
        blocks: &[Vec<u8>],
        cache: &mut NodeCache,
        seal: &Seal,
        key: u64,
    ) -> Result<Option<Vec<u8>>> {
        btree_lookup_sealed(
            &mut disk(blocks),
            cache,
            ROOT_BLOCK,
            BLOCK_SIZE,
            &compare_to(key),
            0,
            seal,
        )
    }

    /// A second lookup through the cache reads and hashes nothing.
    #[test]
    fn a_cached_node_is_neither_read_nor_hashed_again() {
        let (root, leaf) = one_leaf_tree();
        let seal = seal_for(&root);
        let blocks = [map(), root, leaf];
        let mut cache = NodeCache::new(1 << 20);
        lookup_cached(&blocks, &mut cache, &seal, 5).unwrap();
        crate::stats::reset();
        let found = lookup_cached(&blocks, &mut cache, &seal, 5).unwrap();
        assert_eq!(found.as_deref(), Some(&9u64.to_le_bytes()[..]));
        assert_eq!(crate::stats::node_reads(), 0);
        assert_eq!(crate::stats::node_hashes(), 0);
    }

    /// A hit is checked against the hash the reader expects now, not the one
    /// it matched when cached: a cached node does not satisfy a different
    /// hash.
    #[test]
    fn a_cached_node_is_checked_against_the_expected_hash() {
        let (root, leaf) = one_leaf_tree();
        let seal = seal_for(&root);
        let blocks = [map(), root, leaf];
        let mut cache = NodeCache::new(1 << 20);
        lookup_cached(&blocks, &mut cache, &seal, 5).unwrap();
        let mut other = seal.clone();
        other.root_hash[0] ^= 1;
        let err = lookup_cached(&blocks, &mut cache, &other, 5).unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
        other.broken = true;
        other.root_hash = seal.root_hash.clone();
        let err = lookup_cached(&blocks, &mut cache, &other, 5).unwrap_err();
        assert!(matches!(err, ApfsError::Unsupported(_)), "{err:?}");
    }

    /// Nodes read with verification off are not cached, so turning it back
    /// on finds the tampered child instead of trusting it.
    #[test]
    fn nodes_read_unverified_are_never_served_as_verified() {
        let (root, mut leaf) = one_leaf_tree();
        leaf[2048] ^= 1;
        let blocks = [map(), root.clone(), leaf];
        let mut seal = seal_for(&root);
        let mut cache = NodeCache::new(1 << 20);
        seal.verify = false;
        lookup_cached(&blocks, &mut cache, &seal, 5).unwrap();
        lookup_cached(&blocks, &mut cache, &seal, 5).unwrap();
        seal.verify = true;
        let err = lookup_cached(&blocks, &mut cache, &seal, 5).unwrap_err();
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }

    /// A node that failed its hash is not cached: the next read fails too.
    #[test]
    fn a_node_that_failed_verification_is_not_cached() {
        let (root, mut leaf) = one_leaf_tree();
        leaf[2048] ^= 1;
        let blocks = [map(), root.clone(), leaf];
        let seal = seal_for(&root);
        let mut cache = NodeCache::new(1 << 20);
        for _ in 0..2 {
            let err = lookup_cached(&blocks, &mut cache, &seal, 5).unwrap_err();
            assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
        }
        // Root and omap leaf verified; the tampered leaf never got in.
        assert_eq!(cache.len(), 2);
    }
}
