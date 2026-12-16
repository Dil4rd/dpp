//! B-tree read counters for benchmarks and tests.
//!
//! Compiled only in unit tests and under `--cfg apfs_stats`
//! (`RUSTFLAGS="--cfg apfs_stats"`), so default builds carry no
//! instrumentation. Counters are per thread: parallel tests each see their
//! own.
//!
//! Not a supported API: it exists for `examples/apfs_perf.rs`.

use std::cell::Cell;

thread_local! {
    static NODE_READS: Cell<u64> = const { Cell::new(0) };
    static NODE_HASHES: Cell<u64> = const { Cell::new(0) };
}

/// B-tree node blocks read from the underlying reader on this thread.
pub fn node_reads() -> u64 {
    NODE_READS.with(Cell::get)
}

/// B-tree node blocks hashed to verify a seal on this thread.
pub fn node_hashes() -> u64 {
    NODE_HASHES.with(Cell::get)
}

/// Zero this thread's counters.
pub fn reset() {
    NODE_READS.with(|c| c.set(0));
    NODE_HASHES.with(|c| c.set(0));
}

pub(crate) fn count_node_read() {
    NODE_READS.with(|c| c.set(c.get() + 1));
}

pub(crate) fn count_node_hash() {
    NODE_HASHES.with(|c| c.set(c.get() + 1));
}
