//! No input panics or allocates past the limits, whether read as a bare
//! entry stream or sniffed by `open` (so every `pbz?` codec is reached).
//!
//! Input: one selector byte, then the stream. Even selectors read the rest
//! as an entry stream; odd ones go through `open`.

#![no_main]

use std::io::{Cursor, Read};

use apple_aar::{EntryReader, Limits};
use libfuzzer_sys::fuzz_target;

fn walk<R: Read>(mut entries: EntryReader<R>) {
    let mut buf = [0u8; 4096];
    let mut n = 0;
    while let Some(entry) = entries.next() {
        let Ok(mut entry) = entry else { return };
        let _ = apple_aar::list_line(entry.header());
        let _ = entry.header().kind();
        // Read a bounded prefix of the data, verified, then the trailing
        // blobs, which skips the rest.
        if let Ok(mut data) = entry.verified_data() {
            let _ = data.read(&mut buf);
        }
        let _ = entry.xattrs();
        n += 1;
        if n > 10_000 {
            return;
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&sel, rest)) = data.split_first() else {
        return;
    };
    let mut limits = Limits::default();
    limits.max_blob = 1 << 20;
    limits.max_entry_blobs = 4 << 20;
    if sel & 1 == 0 {
        walk(EntryReader::with_limits(Cursor::new(rest), limits));
    } else if let Ok(entries) = apple_aar::open_with_limits(Cursor::new(rest), limits) {
        walk(entries);
    }
});
