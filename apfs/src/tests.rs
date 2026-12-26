//! Unit tests for the parent module, split out of `lib.rs` for size.

use super::*;
use crate::catalog::{FileExtentRecord, FileExtentVal};
use std::collections::HashMap;
use std::io::Cursor;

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

/// A data-stream xattr whose only extent sits far past its start. The gap
/// before it is a hole and reads as zeros, so without a size check the whole
/// gap is materialised in memory: 64 MiB here, a terabyte for a crafted
/// volume. The declared size cannot exceed what the extents hold.
#[test]
fn sparse_xattr_stream_is_rejected_before_reading() {
    let offset = 64 << 20;
    let extents = [extent(offset, 4096, 0)];
    let mut disk = Cursor::new(vec![0u8; 4096]);

    let err = read_xattr_stream(&mut disk, 4096, &extents, offset + 4096, None)
        .expect_err("a stream larger than its extents must be rejected");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

#[test]
fn xattr_stream_over_the_limit_is_rejected() {
    let extents = [extent(0, 8192, 0)];
    let mut disk = Cursor::new(vec![0u8; 8192]);

    let err = read_xattr_stream(&mut disk, 4096, &extents, 8192, Some(4096))
        .expect_err("a stream over the in-memory limit must be rejected");
    assert!(
        matches!(
            err,
            ApfsError::OutputTooLarge {
                size: 8192,
                limit: 4096
            }
        ),
        "{err:?}"
    );
}

#[test]
fn xattr_stream_within_its_extents_and_limit_is_read() {
    let mut bytes = vec![0u8; 8192];
    bytes[4096..].fill(b'R');
    let extents = [extent(0, 4096, 1)];
    let mut disk = Cursor::new(bytes);

    let data = read_xattr_stream(&mut disk, 4096, &extents, 100, Some(DEFAULT_MAX_IN_MEMORY))
        .expect("a stream that fits its extents is read");
    assert_eq!(data, vec![b'R'; 100]);
}

fn dir(name: &str, oid: u64) -> DirEntry {
    DirEntry {
        name: name.as_bytes().to_vec(),
        oid,
        kind: EntryKind::Directory,
        size: 0,
        create_time: 0,
        modify_time: 0,
    }
}

fn file(name: &str, oid: u64) -> DirEntry {
    DirEntry {
        kind: EntryKind::File,
        ..dir(name, oid)
    }
}

/// A walk over a fixed directory map, as `walk` sees the catalog.
fn walk_map(map: HashMap<u64, Vec<DirEntry>>) -> Result<Vec<WalkEntry>> {
    walk_tree(2, |oid| Ok(map.get(&oid).cloned().unwrap_or_default()))
}

#[test]
fn walk_lists_a_tree_depth_first() {
    let map = HashMap::from([
        (2, vec![dir("a", 10), file("b", 11)]),
        (10, vec![file("c", 12)]),
    ]);
    let paths: Vec<String> = walk_map(map)
        .unwrap()
        .into_iter()
        .map(|e| e.path_str().unwrap())
        .collect();
    assert_eq!(paths, ["/a", "/a/c", "/b"]);
}

#[test]
fn walk_carries_the_stored_bytes_of_every_path() {
    let mut bad = file("", 12);
    bad.name = b"x\xff".to_vec();
    let map = HashMap::from([(2, vec![dir("a", 10)]), (10, vec![bad])]);
    let walked = walk_map(map).unwrap();
    assert_eq!(walked[1].components, vec![b"a".to_vec(), b"x\xff".to_vec()]);
    assert!(matches!(
        walked[1].entry.name_str(),
        Err(ApfsError::CorruptedData(_))
    ));
    assert!(matches!(
        walked[1].path_str(),
        Err(ApfsError::CorruptedData(_))
    ));
}

#[test]
fn path_str_rejects_slash_in_component() {
    let map = HashMap::from([(2, vec![file("a/b", 10)])]);
    let walked = walk_map(map).unwrap();
    assert_eq!(walked[0].components, vec![b"a/b".to_vec()]);
    assert_eq!(walked[0].entry.name_str().unwrap(), "a/b");
    assert!(matches!(
        walked[0].path_str(),
        Err(ApfsError::CorruptedData(_))
    ));
}

/// A directory record naming the root as its child used to recurse until the
/// stack overflowed, which aborts the process.
#[test]
fn walk_rejects_a_directory_cycle() {
    let map = HashMap::from([(2, vec![dir("a", 10)]), (10, vec![dir("loop", 2)])]);
    let err = walk_map(map).expect_err("a cycle must be rejected");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

/// Two records naming one directory would list its subtree once per path; a
/// chain of such pairs multiplies it.
#[test]
fn walk_rejects_a_shared_directory() {
    let map = HashMap::from([(2, vec![dir("a", 10), dir("b", 10)])]);
    let err = walk_map(map).expect_err("a directory reached twice must be rejected");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

/// An acyclic but endless chain of directories is bounded by depth, not by
/// the stack.
#[test]
fn walk_rejects_nesting_past_the_depth_limit() {
    let err = walk_tree(2, |oid| Ok(vec![dir("d", oid + 1)]))
        .expect_err("unbounded nesting must be rejected");
    assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
}

/// The writer `read_file` reads through passes bytes up to the limit and
/// refuses the write that would cross it, recording how far it would go.
#[test]
fn limited_writer_refuses_the_write_that_crosses_the_limit() {
    let mut sink = Vec::new();
    let mut out = LimitedWriter {
        inner: &mut sink,
        limit: 8,
        written: 0,
        refused: None,
    };
    out.write_all(&[1; 8]).unwrap();
    assert!(out.write_all(&[2]).is_err());
    assert_eq!((out.written, out.refused), (8, Some(9)));
    assert_eq!(sink, [1; 8]);
}
