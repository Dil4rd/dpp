//! Every LZBITMAP stream in the workspace's two cryptex fixtures.
//!
//! Needs `../tests/cryptex-ios16.5-appos.dmg` and
//! `../tests/cryptex-macos14.6-appos.dmg`, which are gitignored. Run with
//! `cargo test -p apple-lzbitmap --release -- --ignored --nocapture`; the
//! throughput it prints is only meaningful in a release build.
//!
//! The decmpfs framing below — resource-fork offset table, 64 KiB per block,
//! stored-block marker — is test scaffolding, not part of this crate. It is
//! the layout zbitmap's `decmpfs.rs` documents after linux-apfs-rw.
//!
//! Set `APPLE_LZBITMAP_DUMP=<dir>` to write each block there, slack
//! included, as `<index>_<decoded length>.bin`, for seeding the fuzzer or
//! benchmarking another decoder on the same input. The blocks are Apple's
//! bytes; keep them out of the repository.

use std::fs::File;
use std::io::BufReader;
use std::time::Instant;

const IMAGES: [&str; 2] = [
    "../tests/cryptex-ios16.5-appos.dmg",
    "../tests/cryptex-macos14.6-appos.dmg",
];

/// Decoded bytes per resource-fork block.
const BLOCK: u64 = 0x10000;

/// FNV-1a over every decoded stream in walk order. Computed independently
/// with zbitmap 0.1.0, whose output for these files was checked against the
/// code-signature page hashes of the Mach-O binaries among them when the
/// LZBITMAP decoders were assessed (December 2026).
const EXPECTED_DIGEST: u64 = 0x8cc2_243e_cef4_c17a;

struct Stream {
    bytes: Vec<u8>,
    decoded_len: usize,
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Every LZBITMAP stream in `image`, one entry per decmpfs block, in walk
/// order. Hard links are visited once.
fn streams(image: &str, files: &mut [usize; 2]) -> Vec<Stream> {
    let mut out = Vec::new();
    let mut reader = BufReader::new(File::open(image).unwrap());
    for v in apfs::ApfsVolume::volumes(&mut reader).unwrap() {
        let mut vol =
            apfs::ApfsVolume::open_volume(BufReader::new(File::open(image).unwrap()), v.index)
                .unwrap();
        // Since 26edbb1, resource forks on sealed volumes need this.
        vol.set_verify_seal(false);
        let mut seen = std::collections::HashSet::new();
        for e in vol.walk().unwrap() {
            if !matches!(e.entry.kind, apfs::EntryKind::File) || !seen.insert(e.entry.oid) {
                continue;
            }
            let path = e.path_str().unwrap();
            let Some(x) = vol.get_xattr(&path, "com.apple.decmpfs").unwrap() else {
                continue;
            };
            if x.get(..4) != Some(b"fpmc") {
                continue;
            }
            let kind = le32(&x, 4).unwrap();
            let size = u64::from_le_bytes(x[8..16].try_into().unwrap());
            let blocks: Vec<(Vec<u8>, usize)> = match kind {
                13 => {
                    files[0] += 1;
                    vec![(x[16..].to_vec(), usize::try_from(size).unwrap())]
                }
                14 => {
                    files[1] += 1;
                    let fork = vol
                        .get_xattr(&path, "com.apple.ResourceFork")
                        .unwrap()
                        .unwrap_or_else(|| panic!("{path}: type 14 without a fork"));
                    let n = usize::try_from(size.div_ceil(BLOCK)).unwrap();
                    let offsets: Vec<usize> = (0..=n)
                        .map(|k| le32(&fork, k * 4).unwrap() as usize)
                        .collect();
                    assert_eq!(offsets[0], (n + 1) * 4, "{path}: table size");
                    assert_eq!(offsets[n], fork.len(), "{path}: fork length");
                    (0..n)
                        .map(|k| {
                            let left = size - k as u64 * BLOCK;
                            let expected = usize::try_from(left.min(BLOCK)).unwrap();
                            (fork[offsets[k]..offsets[k + 1]].to_vec(), expected)
                        })
                        .collect()
                }
                _ => continue,
            };
            for (bytes, decoded_len) in blocks {
                // A block whose first byte is 'Z' is a stream; one whose low
                // nibble is 0xF is stored. The fixtures hold no stored blocks,
                // so meeting one fails the test rather than going unchecked.
                assert_eq!(bytes.first(), Some(&b'Z'), "{path}: block marker");
                out.push(Stream { bytes, decoded_len });
            }
        }
    }
    out
}

fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

#[test]
#[ignore = "needs the cryptex fixtures in ../tests"]
fn every_stream_in_the_cryptex_fixtures_decodes_to_its_size() {
    let mut files = [0usize; 2];
    let mut all = Vec::new();
    for image in IMAGES {
        all.extend(streams(image, &mut files));
    }
    let dump = std::env::var_os("APPLE_LZBITMAP_DUMP");
    if let Some(dir) = &dump {
        std::fs::create_dir_all(dir).unwrap();
    }

    let mut digest = 0xcbf2_9ce4_8422_2325;
    let (mut compressed, mut decoded, mut with_slack) = (0usize, 0usize, 0usize);
    let mut failures = Vec::new();
    for (i, s) in all.iter().enumerate() {
        // decmpfs blocks may run on past the stream's end chunk.
        let len = apple_lzbitmap::decode::stream_len(&s.bytes).unwrap();
        let stream = &s.bytes[..len];
        if len != s.bytes.len() {
            with_slack += 1;
            assert_eq!(
                apple_lzbitmap::decode_into(&s.bytes, &mut vec![0u8; s.decoded_len]),
                Err(apple_lzbitmap::Error::TrailingData { offset: len })
            );
        }
        let mut out = vec![0u8; s.decoded_len];
        match apple_lzbitmap::decode_into(stream, &mut out) {
            Ok(n) => {
                assert_eq!(n, s.decoded_len);
                let via_vec = apple_lzbitmap::decode_to_vec(stream, s.decoded_len);
                assert_eq!(via_vec.as_deref(), Ok(&out[..]), "stream {i}");
            }
            Err(e) => failures.push(format!("stream {i}: {e}")),
        }
        digest = fnv1a(digest, &out);
        compressed += s.bytes.len();
        decoded += s.decoded_len;
        if let Some(dir) = &dump {
            let path = std::path::Path::new(dir).join(format!("{i:04}_{}.bin", s.decoded_len));
            std::fs::write(path, &s.bytes).unwrap();
        }
    }
    println!(
        "type 13 files {}, type 14 files {}, streams {}, {compressed} -> {decoded} bytes, \
         with slack after the end chunk {with_slack}, failures {}, digest {digest:#018x}",
        files[0],
        files[1],
        all.len(),
        failures.len()
    );
    assert!(failures.is_empty(), "{failures:#?}");
    assert_eq!(
        digest, EXPECTED_DIGEST,
        "decoded output differs from zbitmap's"
    );

    // Throughput, best of five passes over every stream, trimming slack as
    // a decmpfs reader must.
    let mut buffers: Vec<Vec<u8>> = all.iter().map(|s| vec![0u8; s.decoded_len]).collect();
    let best = (0..5)
        .map(|_| {
            let t = Instant::now();
            for (s, out) in all.iter().zip(&mut buffers) {
                let len = apple_lzbitmap::decode::stream_len(&s.bytes).unwrap();
                apple_lzbitmap::decode_into(&s.bytes[..len], out).unwrap();
            }
            t.elapsed()
        })
        .min()
        .unwrap();
    println!(
        "best of 5: {:.3}s = {:.0} MB/s decoded",
        best.as_secs_f64(),
        decoded as f64 / best.as_secs_f64() / 1e6
    );
}
