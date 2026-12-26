//! LZBITMAP-compressed files on the two sealed cryptex fixtures, checked
//! against evidence independent of the seal, and tampered with inside their
//! compressed resource forks.
//!
//! `#[ignore]`d like `sealed.rs`: the images are gitignored. Run with
//! `cargo test --release -p apfs -- --ignored`.

mod codesig;

use apfs::{ApfsError, ApfsVolume, EntryKind};
use codesig::Sig;
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

const IOS: &str = "../tests/cryptex-ios16.5-appos.dmg";
const MACOS: &str = "../tests/cryptex-macos14.6-appos.dmg";
const BLOCK: usize = 4096;

fn open_sealed(path: &str) -> ApfsVolume<BufReader<File>> {
    let mut reader = BufReader::new(File::open(path).unwrap());
    let volumes = ApfsVolume::volumes(&mut reader).unwrap();
    let sealed: Vec<_> = volumes
        .iter()
        .filter(|entry| entry.details.as_ref().is_ok_and(|d| d.sealed))
        .collect();
    assert_eq!(sealed.len(), 1, "{volumes:?}");
    ApfsVolume::open_volume(reader, sealed[0].index).unwrap()
}

/// Every regular file stored as LZBITMAP (decmpfs type 13 or 14), with its
/// type and inode link count.
fn lzbitmap_files(vol: &mut ApfsVolume<BufReader<File>>) -> Vec<(String, u32, u32)> {
    let walk = vol.walk().unwrap();
    walk.into_iter()
        .filter(|entry| entry.entry.kind == EntryKind::File)
        .filter_map(|entry| {
            let path = entry.path_str().unwrap();
            let stat = vol.stat(&path).unwrap();
            let kind = stat.compression?.compression_type;
            matches!(kind, 13 | 14).then_some((path, kind, stat.nlink))
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Signed {
    /// Mach-O files, thin and fat, whose every page hash matched.
    files: usize,
    fat: usize,
    pages: u64,
}

/// Read every LZBITMAP file with seal verification on and check each signed
/// Mach-O's page hashes. Code signatures are Apple's, computed over the
/// uncompressed binary long before it was compressed or sealed, so they test
/// the decoder against something neither it nor the seal produced.
fn check_signed_lzbitmap(image: &str) -> Signed {
    let mut vol = open_sealed(image);
    assert!(vol.verify_seal());
    let mut signed = Signed::default();
    for (path, _, _) in lzbitmap_files(&mut vol) {
        let data = vol
            .read_file(&path)
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        match codesig::verify(&data) {
            Sig::None => {}
            Sig::Ok { pages } => {
                signed.files += 1;
                signed.pages += pages;
                if data.starts_with(&[0xca, 0xfe, 0xba]) {
                    signed.fat += 1;
                }
            }
            Sig::Bad(why) => panic!("{path}: {why}"),
        }
    }
    eprintln!("{image}: {signed:?}");
    signed
}

#[test]
#[ignore]
fn ios_lzbitmap_macho_page_hashes_match() {
    let signed = check_signed_lzbitmap(IOS);
    // Every one fat. Exact, so the test cannot pass by finding nothing.
    let expected = Signed {
        files: 15,
        fat: 15,
        pages: 1318,
    };
    assert_eq!(signed, expected);
}

#[test]
#[ignore]
fn macos_lzbitmap_macho_page_hashes_match() {
    let signed = check_signed_lzbitmap(MACOS);
    let expected = Signed {
        files: 27,
        fat: 27,
        pages: 1234,
    };
    assert_eq!(signed, expected);
}

/// A copy of a fixture in the temp directory, deleted on drop.
struct TempCopy(PathBuf);

impl TempCopy {
    fn with_flipped_byte(image: &[u8], offset: usize, tag: &str) -> Self {
        let mut bytes = image.to_vec();
        bytes[offset] ^= 0x01;
        let name = format!("apfs-lzbitmap-tamper-{}-{tag}.raw", std::process::id());
        let copy = TempCopy(std::env::temp_dir().join(name));
        std::fs::write(&copy.0, &bytes).unwrap();
        copy
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn le32(b: &[u8], at: usize) -> usize {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
}

/// The image offset of byte `at` of a data stream, found by content: the
/// stream's block containing it must occur exactly once in the image. Data
/// streams start on block boundaries, so a whole stream block is an image
/// block.
fn image_offset(image: &[u8], stream: &[u8], at: usize) -> Option<usize> {
    let start = at / BLOCK * BLOCK;
    let wanted = stream.get(start..start + BLOCK)?;
    let mut hits = image
        .as_chunks::<BLOCK>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, block)| *block == wanted)
        .map(|(i, _)| i);
    match (hits.next(), hits.next()) {
        (Some(i), None) => Some(i * BLOCK + at % BLOCK),
        _ => None,
    }
}

/// A type-14 file with one link, and two image offsets inside its resource
/// fork: a byte in the middle of block 0's compressed LZBITMAP stream, and a
/// byte in the slack between that stream's end chunk and block 1.
struct Target {
    path: String,
    original: Vec<u8>,
    in_stream: usize,
    in_slack: usize,
}

fn find_target(image: &[u8]) -> Target {
    let mut vol = open_sealed(IOS);
    let files = lzbitmap_files(&mut vol);
    vol.set_verify_seal(false);
    for (path, kind, nlink) in files {
        if kind != 14 || nlink != 1 {
            continue;
        }
        let fork = vol
            .get_xattr(&path, "com.apple.ResourceFork")
            .unwrap()
            .unwrap();
        // The offset table: little-endian u32s, the first being its own size.
        let (start, end) = (le32(&fork, 0), le32(&fork, 4));
        let block = &fork[start..end];
        if block[0] & 0x0f == 0x0f {
            continue; // stored, not LZBITMAP
        }
        let stream = apple_lzbitmap::decode::stream_len(block).unwrap();
        if stream + 2 > block.len() {
            continue; // too little slack to aim at
        }
        let in_stream = image_offset(image, &fork, start + stream / 2);
        let in_slack = image_offset(image, &fork, start + stream + (block.len() - stream) / 2);
        if let (Some(in_stream), Some(in_slack)) = (in_stream, in_slack) {
            vol.set_verify_seal(true);
            let original = vol.read_file(&path).unwrap();
            return Target {
                path,
                original,
                in_stream,
                in_slack,
            };
        }
    }
    panic!("no type-14 file with locatable stream and slack bytes");
}

/// Flip one byte inside a compressed resource fork, in a copy of the iOS
/// cryptex:
///
/// - with verification on, that file fails and every other file reads;
/// - with it off, the file decodes to different bytes or fails to decode,
///   and never returns the original;
///
/// then flip a byte of slack after an end chunk instead, which is arbitrary
/// (`cmpfs/docs/FORMATS.md`), and the file still reads, verified.
#[test]
#[ignore]
fn ios_tampered_lzbitmap_resource_fork() {
    let image = std::fs::read(IOS).unwrap();
    let target = find_target(&image);
    eprintln!(
        "{}: stream byte at {:#x}, slack byte at {:#x}",
        target.path, target.in_stream, target.in_slack
    );

    let copy = TempCopy::with_flipped_byte(&image, target.in_stream, "stream");
    let mut vol = open_sealed(copy.path());
    let paths: Vec<String> = vol
        .walk()
        .unwrap()
        .into_iter()
        .filter(|e| e.entry.kind == EntryKind::File)
        .map(|e| e.path_str().unwrap())
        .collect();
    let mut failed = Vec::new();
    for path in &paths {
        match vol.read_file(path) {
            Ok(data) => assert_ne!(path, &target.path, "read {} bytes", data.len()),
            Err(e) => {
                assert!(
                    matches!(&e, ApfsError::Compression(_))
                        || matches!(&e, ApfsError::CorruptedData(m) if m.contains("data hash")),
                    "{path}: {e:?}"
                );
                failed.push(path.clone());
            }
        }
    }
    assert_eq!(failed, std::slice::from_ref(&target.path));
    eprintln!("{} files read, 1 failed", paths.len() - 1);

    vol.set_verify_seal(false);
    match vol.read_file(&target.path) {
        Ok(data) => {
            assert!(data != target.original, "the original bytes came back");
            eprintln!("unverified: {} different bytes", data.len());
        }
        Err(ApfsError::Compression(e)) => eprintln!("unverified: {e}"),
        Err(e) => panic!("{}: {e:?}", target.path),
    }
    drop(vol);
    drop(copy);

    let copy = TempCopy::with_flipped_byte(&image, target.in_slack, "slack");
    let mut vol = open_sealed(copy.path());
    assert!(vol.read_file(&target.path).unwrap() == target.original);
}
