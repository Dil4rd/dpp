//! Untrusted sizes must bound what decoding allocates.
//!
//! Two kinds of input, both through the public `decompress`:
//!
//! - a *bomb*: a header declaring a few bytes over a payload that inflates to
//!   tens of MiB. Decoding has to stop one byte past the declared size, not
//!   inflate everything and compare afterwards.
//! - a *huge declared size* over a tiny payload. Buffers sized from it must
//!   stay capped.
//!
//! The tracking allocator below is what makes these meaningful: on Linux a
//! large buffer is granted lazily, so an unbounded decoder fails with the same
//! error as a bounded one. What differs is how much it asked for.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::Write;

use cmpfs::{BLOCK_SIZE, CmpfsError, MAGIC, decompress};
use flate2::Compression;
use flate2::write::ZlibEncoder;

/// Records the largest single allocation request made on the current thread.
struct Tracking;

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    let _ = LARGEST.try_with(|c| {
        if size > c.get() {
            c.set(size);
        }
    });
}

// SAFETY: every method forwards to `System` unchanged; `note` only updates a
// thread-local counter and never allocates.
unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: forwarded with the caller's layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        // SAFETY: forwarded with the caller's layout.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        // SAFETY: forwarded with the caller's pointer and layouts.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: forwarded with the caller's pointer and layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Tracking = Tracking;

/// What a bomb inflates to if nothing stops it. Small enough to build quickly,
/// large enough that an unbounded decoder is unmistakable, and compressing to
/// under one 64 KiB block so it also fits a resource-fork block.
const BOMB_SIZE: usize = 32 << 20; // 32 MiB

/// Size a bomb declares.
const DECLARED: u64 = 16;

/// A declared size far past the payload, but small enough that an unbounded
/// allocation would still be granted (lazily) rather than abort the test.
const HUGE: u64 = 3 << 30; // 3 GiB

/// Largest allocation a bounded decode may make: the LZFSE ring decoder's own
/// working buffers and the 16 MiB prealloc cap, with room to spare, and far
/// below both `BOMB_SIZE` and `HUGE`.
const MAX_EXPECTED_ALLOC: usize = 24 << 20; // 24 MiB

/// Largest allocation a bomb may cause: well under `BOMB_SIZE`.
const MAX_BOMB_ALLOC: usize = 8 << 20; // 8 MiB

/// Run `f`, returning its result and the largest allocation it requested.
fn largest_alloc_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.with(|c| c.set(0));
    let out = f();
    (out, LARGEST.with(Cell::get))
}

fn header(compression_type: u32, size: u64) -> Vec<u8> {
    let mut v = MAGIC.to_le_bytes().to_vec();
    v.extend_from_slice(&compression_type.to_le_bytes());
    v.extend_from_slice(&size.to_le_bytes());
    v
}

fn zlib_bomb() -> Vec<u8> {
    let mut e = ZlibEncoder::new(Vec::new(), Compression::best());
    e.write_all(&vec![0u8; BOMB_SIZE]).unwrap();
    let out = e.finish().unwrap();
    assert!(out.len() <= BLOCK_SIZE, "bomb must fit one block");
    out
}

fn lzfse(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzfse_rust::encode_bytes(data, &mut out).unwrap();
    out
}

fn lzfse_bomb() -> Vec<u8> {
    let out = lzfse(&vec![0u8; BOMB_SIZE]);
    assert!(out.len() <= BLOCK_SIZE, "bomb must fit one block");
    out
}

/// Type 4 fork: 256-byte header, big-endian resource length, block table.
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

/// Type 8/10/12 fork: little-endian offsets, each block running to the next.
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

/// A bomb must fail as overlong output, without inflating to `BOMB_SIZE`.
fn assert_bomb_stopped(result: cmpfs::Result<Vec<u8>>, largest: usize) {
    let err = result.expect_err("output longer than declared must fail");
    assert!(
        matches!(&err, CmpfsError::CorruptedData(m) if m.contains("more than")),
        "expected an overlong-output error, got {err:?}"
    );
    assert!(
        largest <= MAX_BOMB_ALLOC,
        "decoding asked for {largest} bytes; it must stop near the declared size"
    );
}

#[test]
fn inline_zlib_bomb_stops_at_the_declared_size() {
    let mut attr = header(3, DECLARED);
    attr.extend_from_slice(&zlib_bomb());
    let (result, largest) = largest_alloc_during(|| decompress(&attr, None));
    assert_bomb_stopped(result, largest);
}

#[test]
fn inline_lzfse_bomb_stops_at_the_declared_size() {
    let mut attr = header(11, DECLARED);
    attr.extend_from_slice(&lzfse_bomb());
    let (result, largest) = largest_alloc_during(|| decompress(&attr, None));
    assert_bomb_stopped(result, largest);
}

#[test]
fn resource_fork_zlib_bomb_stops_at_the_declared_size() {
    let fork = zlib_fork(&[zlib_bomb()]);
    let attr = header(4, DECLARED);
    let (result, largest) = largest_alloc_during(|| decompress(&attr, Some(&fork)));
    assert_bomb_stopped(result, largest);
}

#[test]
fn resource_fork_lzfse_bomb_stops_at_the_declared_size() {
    let fork = offset_fork(&[lzfse_bomb()]);
    let attr = header(12, DECLARED);
    let (result, largest) = largest_alloc_during(|| decompress(&attr, Some(&fork)));
    assert_bomb_stopped(result, largest);
}

/// A real payload under a huge declared size decodes what it has and fails the
/// length check, without a buffer sized from the declaration.
#[test]
fn inline_lzfse_with_huge_declared_size_is_bounded() {
    let mut attr = header(11, HUGE);
    attr.extend_from_slice(&lzfse(b"ten bytes!"));
    let (result, largest) = largest_alloc_during(|| decompress(&attr, None));
    let err = result.expect_err("a short payload must fail the length check");
    assert!(
        matches!(&err, CmpfsError::CorruptedData(m) if m.contains("header declared")),
        "{err:?}"
    );
    assert!(largest <= MAX_EXPECTED_ALLOC, "asked for {largest} bytes");
}

/// Types 8 and 12 read their offset table before anything is decoded; a huge
/// size with a fork too short for it fails there, with no buffer sized from it.
#[test]
fn offset_table_forks_with_huge_declared_size_are_bounded() {
    let fork = 8u32.to_le_bytes().to_vec(); // one offset, no second to end the block
    for compression_type in [8, 12] {
        let attr = header(compression_type, HUGE);
        let (result, largest) = largest_alloc_during(|| decompress(&attr, Some(&fork)));
        let err = result.expect_err("a fork too short for its table must fail");
        assert!(
            matches!(err, CmpfsError::Truncated { need: 8, have: 4 }),
            "type {compression_type}: {err:?}"
        );
        assert!(
            largest <= MAX_EXPECTED_ALLOC,
            "type {compression_type} asked for {largest} bytes"
        );
    }
}

/// Type 4 checks the block count against the size, then reads the table; a
/// count that matches a huge size over a tiny table fails on the table.
#[test]
fn zlib_fork_with_huge_declared_size_is_bounded() {
    let count = HUGE.div_ceil(BLOCK_SIZE as u64) as u32;
    let mut fork = 256u32.to_be_bytes().to_vec();
    fork.resize(256, 0);
    fork.extend_from_slice(&8u32.to_be_bytes());
    fork.extend_from_slice(&count.to_le_bytes());
    let attr = header(4, HUGE);
    let (result, largest) = largest_alloc_during(|| decompress(&attr, Some(&fork)));
    let err = result.expect_err("a table shorter than its count must fail");
    assert!(matches!(err, CmpfsError::Truncated { .. }), "{err:?}");
    assert!(largest <= MAX_EXPECTED_ALLOC, "asked for {largest} bytes");
}
