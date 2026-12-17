//! Against zbitmap 0.1.0, a port of libzbitmap's decoder: this crate may
//! refuse what zbitmap accepts, but whatever it accepts zbitmap must accept
//! too, with the same bytes.
//!
//! Input: three bytes of little-endian expected length (capped at 1 MiB),
//! then the stream. The version byte is forced to 9, the only one zbitmap
//! takes.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((len, src)) = data.split_first_chunk::<3>() else {
        return;
    };
    let len =
        (usize::from(len[0]) | usize::from(len[1]) << 8 | usize::from(len[2]) << 16).min(1 << 20);
    let mut src = src.to_vec();
    if let Some(version) = src.get_mut(3) {
        *version = 0x09;
    }

    let mut ours = vec![0u8; len];
    if apple_lzbitmap::decode_into(&src, &mut ours).is_err() {
        return;
    }
    let mut theirs = Vec::new();
    match zbitmap::decompress(&src, &mut theirs, len) {
        Ok(n) => {
            assert_eq!(n, len, "zbitmap decoded a different length");
            assert!(theirs == ours, "zbitmap decoded different bytes");
        }
        Err(e) => panic!("accepted a stream zbitmap refuses: {e}"),
    }
});
