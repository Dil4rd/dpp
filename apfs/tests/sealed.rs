//! Fixture tests for sealed volumes, against two real app cryptexes: raw APFS
//! containers whose one volume is sealed, with a hashed, headerless catalog and
//! a fext tree.
//!
//! `#[ignore]`d like `fixtures.rs`: the images are gitignored. Run with
//! `cargo test -p apfs -- --ignored`.

use apfs::{ApfsError, ApfsVolume, CompressionError, EntryKind};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::PathBuf;

/// decmpfs LZBITMAP: type 13 inline in the xattr, 14 in the resource fork.
/// cmpfs does not decode it and reports it as unsupported.
fn is_lzbitmap(compression_type: u32) -> bool {
    matches!(compression_type, 13 | 14)
}

struct Tally {
    files: usize,
    dirs: usize,
    read: usize,
    unsupported: usize,
    /// Files of more than one hashed chunk, also read through `open_file`
    /// and `read_file_to`.
    streamed: usize,
}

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

/// Walk the whole volume and read every regular file.
fn read_everything(vol: &mut ApfsVolume<BufReader<File>>) -> Tally {
    let walk = vol.walk().unwrap();
    let mut tally = Tally {
        files: 0,
        dirs: 0,
        read: 0,
        unsupported: 0,
        streamed: 0,
    };
    for entry in &walk {
        match entry.entry.kind {
            EntryKind::Directory => tally.dirs += 1,
            EntryKind::Symlink => {}
            EntryKind::File => {
                tally.files += 1;
                let stat = vol.stat(&entry.path).unwrap();
                let lzbitmap = stat
                    .compression
                    .as_ref()
                    .is_some_and(|h| is_lzbitmap(h.compression_type));
                let result = vol.read_file(&entry.path);
                if lzbitmap {
                    // Reported as unsupported, never read as empty or zeros.
                    match result {
                        Err(ApfsError::Compression(CompressionError::Unsupported(t))) => {
                            assert!(is_lzbitmap(t), "{}: type {t}", entry.path)
                        }
                        other => panic!("{}: LZBITMAP read as {other:?}", entry.path),
                    }
                    tally.unsupported += 1;
                    continue;
                }
                let data = result.unwrap_or_else(|e| panic!("{}: {e}", entry.path));
                assert_eq!(data.len() as u64, stat.size, "{}", entry.path);
                if data.len() > 4096 {
                    assert!(
                        data.iter().any(|&b| b != 0),
                        "{}: {} bytes, all zero",
                        entry.path,
                        data.len()
                    );
                }
                // Multi-chunk files also stream, verified chunk by chunk,
                // to the same bytes.
                if stat.compression.is_none() && data.len() > CHUNK {
                    let mut streamed = Vec::new();
                    vol.open_file(&entry.path)
                        .unwrap()
                        .read_to_end(&mut streamed)
                        .unwrap();
                    assert!(streamed == data, "{}: open_file differs", entry.path);
                    let mut written = Vec::new();
                    vol.read_file_to(&entry.path, &mut written).unwrap();
                    assert!(written == data, "{}: read_file_to differs", entry.path);
                    tally.streamed += 1;
                }
                tally.read += 1;
            }
        }
    }
    eprintln!(
        "{} files ({} read, {} also streamed, {} LZBITMAP), {} directories",
        tally.files, tally.read, tally.streamed, tally.unsupported, tally.dirs
    );
    tally
}

fn assert_plist(vol: &mut ApfsVolume<BufReader<File>>, path: &str) {
    let data = vol.read_file(path).unwrap();
    assert!(
        data.starts_with(b"bplist00") || data.starts_with(b"<?xml"),
        "{path}: {:02x?}",
        &data[..data.len().min(16)]
    );
}

#[test]
#[ignore]
fn ios_cryptex_reads_every_file() {
    let mut vol = open_sealed(IOS);
    assert!(!vol.list_directory("/").unwrap().is_empty());
    let tally = read_everything(&mut vol);
    assert_eq!(
        (
            tally.files,
            tally.read,
            tally.streamed,
            tally.unsupported,
            tally.dirs
        ),
        (884, 320, 1, 564, 163)
    );
    assert_plist(&mut vol, IOS_PLIST);
}

#[test]
#[ignore]
fn macos_cryptex_reads_every_file() {
    let mut vol = open_sealed(MACOS);
    assert!(!vol.list_directory("/").unwrap().is_empty());
    let tally = read_everything(&mut vol);
    assert_eq!(
        (
            tally.files,
            tally.read,
            tally.streamed,
            tally.unsupported,
            tally.dirs
        ),
        (2326, 1028, 16, 1298, 546)
    );
    assert_plist(&mut vol, MACOS_PLIST);
}

/// Flip one byte of a block in an in-memory copy of the iOS cryptex and list
/// the root directory. Blocks from that image: 21 is the catalog root, whose
/// SHA-256 is the integrity metadata's root hash; 81 is one of its children,
/// hashed in the root's index value. Neither has a Fletcher checksum.
fn list_root_with_flipped_byte(block: usize) -> apfs::Result<Vec<apfs::DirEntry>> {
    let mut image = std::fs::read(IOS).unwrap();
    image[block * 4096 + 2048] ^= 0x01;
    let mut reader = std::io::Cursor::new(image);
    let index = ApfsVolume::volumes(&mut reader).unwrap()[0].index;
    ApfsVolume::open_volume(reader, index)?.list_directory("/")
}

#[test]
#[ignore]
fn tampered_sealed_catalog_nodes_are_rejected() {
    for block in [21, 81] {
        match list_root_with_flipped_byte(block) {
            Err(ApfsError::CorruptedData(msg)) => assert!(msg.contains("hash"), "{msg}"),
            other => panic!("block {block}: {other:?}"),
        }
    }
}

/// The same flipped catalog nodes list with seal verification off.
#[test]
#[ignore]
fn tampered_sealed_catalog_nodes_list_with_verification_off() {
    for block in [21, 81] {
        let mut image = std::fs::read(IOS).unwrap();
        image[block * 4096 + 2048] ^= 0x01;
        let mut reader = std::io::Cursor::new(image);
        let index = ApfsVolume::volumes(&mut reader).unwrap()[0].index;
        let mut vol = ApfsVolume::open_volume(reader, index).unwrap();
        vol.set_verify_seal(false);
        assert!(
            !vol.list_directory("/").unwrap().is_empty(),
            "block {block}"
        );
    }
}

/// A resource fork's data hashes cover the decompressed file, not its stored
/// bytes, so `get_xattr` refuses it on a sealed volume rather than return it
/// unverified. The `com.apple.decmpfs` attribute sits in the hashed catalog
/// record and reads as before.
#[test]
#[ignore]
fn sealed_data_stream_xattrs_are_refused() {
    let mut vol = open_sealed(IOS);
    let walk = vol.walk().unwrap();
    let path = walk
        .iter()
        .filter(|entry| entry.entry.kind == EntryKind::File)
        .find(|entry| {
            vol.stat(&entry.path)
                .unwrap()
                .compression
                .is_some_and(|h| h.compression_type == 14)
        })
        .map(|entry| entry.path.clone())
        .unwrap();
    match vol.get_xattr(&path, "com.apple.ResourceFork") {
        Err(ApfsError::Unsupported(msg)) => assert!(msg.contains("sealed"), "{msg}"),
        other => panic!("{path}: {other:?}"),
    }
    assert!(vol.get_xattr(&path, "com.apple.decmpfs").unwrap().is_some());

    vol.set_verify_seal(false);
    let fork = vol
        .get_xattr(&path, "com.apple.ResourceFork")
        .unwrap()
        .unwrap();
    assert!(!fork.is_empty());
}

/// A copy of a fixture in the temp directory, deleted on drop.
struct TempCopy(PathBuf);

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Flip one byte in the second hashed chunk of `target`, in a copy of
/// `image`, then check that:
///
/// - `read_file` and `read_file_to` fail with a data hash mismatch, and
///   `read_file_to` writes only the verified first chunk;
/// - `open_file` serves the first chunk and fails on the second;
/// - `other` still reads, byte for byte as before.
///
/// The block to damage is found by content rather than hard-coded: the first
/// block of the chunk that occurs exactly once in the image.
fn tampered_file_fails(image: &str, target: &str, other: &str) {
    let mut vol = open_sealed(image);
    let original = vol.read_file(target).unwrap();
    let other_bytes = vol.read_file(other).unwrap();
    assert!(
        original.len() > 2 * CHUNK,
        "{target}: {} bytes",
        original.len()
    );
    drop(vol);

    let mut bytes = std::fs::read(image).unwrap();
    let (offset, block) = (CHUNK..2 * CHUNK)
        .step_by(BLOCK)
        .find_map(|at| {
            let wanted = &original[at..at + BLOCK];
            let mut hits = bytes
                .as_chunks::<BLOCK>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, block)| *block == wanted)
                .map(|(i, _)| i);
            match (hits.next(), hits.next()) {
                (Some(i), None) => Some((at, i)),
                _ => None,
            }
        })
        .expect("a block of the second chunk that occurs once in the image");
    bytes[block * BLOCK + 100] ^= 0x01;

    let name = format!(
        "apfs-sealed-tamper-{}-{}.raw",
        std::process::id(),
        image.rsplit('/').next().unwrap()
    );
    let copy = TempCopy(std::env::temp_dir().join(name));
    std::fs::write(&copy.0, &bytes).unwrap();
    drop(bytes);

    let mut vol = open_sealed(copy.0.to_str().unwrap());
    match vol.read_file(target) {
        Err(ApfsError::CorruptedData(msg)) => assert!(msg.contains("data hash"), "{msg}"),
        other => panic!("{target}: {other:?}"),
    }
    let mut written = Vec::new();
    match vol.read_file_to(target, &mut written) {
        Err(ApfsError::CorruptedData(msg)) => assert!(msg.contains("data hash"), "{msg}"),
        other => panic!("{target}: {other:?}"),
    }
    assert!(
        written == original[..CHUNK],
        "{} bytes written",
        written.len()
    );

    let mut fork = vol.open_file(target).unwrap();
    let mut first = vec![0u8; CHUNK];
    fork.read_exact(&mut first).unwrap();
    assert!(first == original[..CHUNK]);
    let err = fork.read(&mut [0u8; 16]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "{err}");

    assert!(vol.read_file(other).unwrap() == other_bytes);

    // With verification off the tampered file reads, flipped byte and all.
    vol.set_verify_seal(false);
    let mut tampered = original;
    tampered[offset + 100] ^= 0x01;
    assert!(vol.read_file(target).unwrap() == tampered);
    let mut streamed = Vec::new();
    vol.open_file(target)
        .unwrap()
        .read_to_end(&mut streamed)
        .unwrap();
    assert!(streamed == tampered);
}

#[test]
#[ignore]
fn ios_tampered_file_data_is_rejected() {
    tampered_file_fails(IOS, IOS_MULTI_CHUNK, IOS_PLIST);
}

#[test]
#[ignore]
fn macos_tampered_file_data_is_rejected() {
    tampered_file_fails(MACOS, MACOS_MULTI_CHUNK, MACOS_PLIST);
}

/// Bytes per hashed chunk on both cryptexes: 4 blocks.
const CHUNK: usize = 16384;
const BLOCK: usize = 4096;

const IOS: &str = "../tests/cryptex-ios16.5-appos.dmg";
const MACOS: &str = "../tests/cryptex-macos14.6-appos.dmg";

/// Info.plists that are stored uncompressed or zlib, not LZBITMAP.
const IOS_PLIST: &str = "/System/Library/PreferenceBundles/MobileSafariSettings.bundle/Info.plist";
/// Uncompressed files of several hashed chunks.
const IOS_MULTI_CHUNK: &str =
    "/System/Library/PreferenceBundles/MobileSafariSettings.bundle/Assets.car";
const MACOS_MULTI_CHUNK: &str = "/System/Applications/Safari.app/Contents/Resources/AppIcon.icns";
const MACOS_PLIST: &str = "/System/Library/CoreServices/Web App.app/Contents/Resources/Base.lproj/Main.storyboardc/Info.plist";
