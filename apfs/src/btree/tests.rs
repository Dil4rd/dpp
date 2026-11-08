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
fn synthetic_root_leaf(key: u64, value: u64) -> Vec<u8> {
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
    let found = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
        .expect("lookup on a valid node");
    assert_eq!(found.as_deref(), Some(&7u64.to_le_bytes()[..]));
}

#[test]
fn lookup_rejects_a_corrupt_node() {
    let mut block = synthetic_root_leaf(42, 7);
    block[100] ^= 0xFF;
    let mut reader = Cursor::new(block);
    let err = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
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
    let err = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &failing, None)
        .expect_err("an undecodable key must fail the lookup, not report a miss");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

#[test]
fn scan_rejects_a_corrupt_node() {
    let mut block = synthetic_root_leaf(42, 7);
    block[100] ^= 0xFF;
    let mut reader = Cursor::new(block);
    let err = btree_scan(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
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
    let err = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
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
    let err = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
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
    let err = btree_lookup(&mut reader, 0, BLOCK_SIZE, 0, 0, &compare_to(42), None)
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
    let err = btree_scan(&mut disk(&[root]), 0, BLOCK_SIZE, 0, 0, &match_all, None)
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
