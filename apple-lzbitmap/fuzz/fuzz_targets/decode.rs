//! No input panics, and the three entry points agree.
//!
//! Input: three bytes of little-endian expected length (capped at 1 MiB),
//! then the stream.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((len, src)) = data.split_first_chunk::<3>() else {
        return;
    };
    let len =
        (usize::from(len[0]) | usize::from(len[1]) << 8 | usize::from(len[2]) << 16).min(1 << 20);

    let mut out = vec![0u8; len];
    let into = apple_lzbitmap::decode_into(src, &mut out);
    let to_vec = apple_lzbitmap::decode_to_vec(src, len);
    let stream_len = apple_lzbitmap::decode::stream_len(src);

    match into {
        Ok(n) => {
            assert_eq!(n, len);
            assert_eq!(to_vec.as_deref(), Ok(&out[..]));
            assert_eq!(stream_len, Ok(src.len()));
        }
        Err(apple_lzbitmap::Error::OutputTooShort { actual, .. }) => {
            // Shorter than the buffer, but within the limit for `to_vec`.
            assert_eq!(to_vec.map(|v| v.len()), Ok(actual));
        }
        Err(_) => {
            if let Ok(v) = &to_vec {
                assert!(v.len() <= len);
            }
        }
    }
    // A stream followed by slack decodes once trimmed, whatever the slack.
    if let Ok(n) = stream_len {
        assert!(n <= src.len());
        let _ = apple_lzbitmap::decode_into(&src[..n], &mut out);
    }
});
