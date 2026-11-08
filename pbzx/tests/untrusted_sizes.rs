//! Size fields read from untrusted input must not size an allocation.
//!
//! Each test drives one place a chunk or CPIO length is read through the public
//! API, with a length far past the bytes actually present. The read must fail
//! with `UnexpectedEof` and never ask the allocator for a buffer of that size.
//! The tracking allocator below is what tells the two apart: on Linux a
//! multi-GiB `vec![0u8; n]` is granted lazily, so the error alone would be the
//! same with or without the bound.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{Cursor, ErrorKind};

use pbzx::{CpioReader, PbzxError, PbzxReader};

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

/// A declared length well past the input, but small enough that an unbounded
/// `vec![0u8; n]` is still granted (lazily) rather than aborting the test.
const HUGE: u64 = 3 << 30; // 3 GiB

/// Largest allocation a bounded read may make: the helper's up-front reserve
/// with room to spare, and far below `HUGE`.
const MAX_EXPECTED_ALLOC: usize = 32 << 20; // 32 MiB

/// Run `f`, returning its result and the largest allocation it requested.
fn largest_alloc_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.with(|c| c.set(0));
    let out = f();
    (out, LARGEST.with(Cell::get))
}

fn assert_bounded_eof<T: std::fmt::Debug>(result: pbzx::Result<T>, largest: usize) {
    let err = result.expect_err("a length past the input must fail");
    assert!(
        matches!(&err, PbzxError::Io(e) if e.kind() == ErrorKind::UnexpectedEof),
        "expected UnexpectedEof, got {err:?}"
    );
    assert!(
        largest <= MAX_EXPECTED_ALLOC,
        "requested a {largest}-byte buffer for a {HUGE}-byte declared length"
    );
}

/// A pbzx stream with one chunk declaring `HUGE` compressed bytes and holding
/// only a few.
fn pbzx_with_oversized_chunk() -> Vec<u8> {
    let mut data = b"pbzx".to_vec();
    data.extend_from_slice(&0x0100_0000u64.to_be_bytes()); // chunk size
    data.extend_from_slice(&1u64.to_be_bytes()); // uncompressed_size
    data.extend_from_slice(&HUGE.to_be_bytes()); // compressed_size
    data.extend_from_slice(&[0xfd; 8]);
    data
}

#[test]
fn chunk_data_length_is_bounded_in_decompress_to() {
    let mut reader = PbzxReader::new(Cursor::new(pbzx_with_oversized_chunk())).unwrap();
    let mut out = Vec::new();
    let (result, largest) = largest_alloc_during(|| reader.decompress_to(&mut out));
    assert_bounded_eof(result, largest);
}

#[cfg(feature = "parallel")]
#[test]
fn chunk_data_length_is_bounded_in_decompress_parallel() {
    let mut reader = PbzxReader::new(Cursor::new(pbzx_with_oversized_chunk())).unwrap();
    let (result, largest) = largest_alloc_during(|| reader.decompress_parallel());
    assert_bounded_eof(result, largest);
}

/// A newc header (`070701`, 13 eight-digit hex fields) for a regular file.
fn newc_header(namesize: u64, filesize: u64) -> Vec<u8> {
    let fields = [1, 0o100_644, 0, 0, 1, 0, filesize, 0, 0, 0, 0, namesize, 0];
    let mut out = b"070701".to_vec();
    for f in fields {
        out.extend_from_slice(format!("{f:08X}").as_bytes());
    }
    out
}

/// An odc header (`070707`, octal fields) for a regular file.
fn odc_header(namesize: u64, filesize: u64) -> Vec<u8> {
    let mut out = b"070707".to_vec();
    // dev, ino, mode, uid, gid, nlink, rdev: six octal digits each.
    for f in [0u64, 1, 0o100_644, 0, 0, 1, 0] {
        out.extend_from_slice(format!("{f:06o}").as_bytes());
    }
    out.extend_from_slice(format!("{:011o}", 0).as_bytes()); // mtime
    out.extend_from_slice(format!("{namesize:06o}").as_bytes());
    out.extend_from_slice(format!("{filesize:011o}").as_bytes());
    out
}

#[test]
fn newc_name_length_is_bounded() {
    let mut data = newc_header(HUGE, 0);
    data.extend_from_slice(b"a\0");
    let mut cpio = CpioReader::new(Cursor::new(data));
    let (result, largest) = largest_alloc_during(|| cpio.list());
    assert_bounded_eof(result, largest);
}

#[test]
fn newc_file_length_is_bounded() {
    // 110-byte header plus a 2-byte name is already 4-byte aligned.
    let mut data = newc_header(2, HUGE);
    data.extend_from_slice(b"a\0");
    data.extend_from_slice(b"only a few bytes");
    let mut cpio = CpioReader::new(Cursor::new(data));
    let (result, largest) = largest_alloc_during(|| cpio.extract_file("a"));
    assert_bounded_eof(result, largest);
}

/// odc's six-digit octal `namesize` tops out at 262,143 bytes, so it cannot
/// declare a huge name; this only checks the short read fails cleanly.
#[test]
fn odc_name_length_past_the_input_fails_cleanly() {
    let mut data = odc_header(0o777_777, 0);
    data.extend_from_slice(b"a\0");
    let mut cpio = CpioReader::new(Cursor::new(data));
    let (result, largest) = largest_alloc_during(|| cpio.list());
    assert_bounded_eof(result, largest);
}

#[test]
fn odc_file_length_is_bounded() {
    let mut data = odc_header(2, HUGE);
    data.extend_from_slice(b"a\0");
    data.extend_from_slice(b"only a few bytes");
    let mut cpio = CpioReader::new(Cursor::new(data));
    let (result, largest) = largest_alloc_during(|| cpio.extract_file("a"));
    assert_bounded_eof(result, largest);
}
