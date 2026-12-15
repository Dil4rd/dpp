//! Fixture tests for sealed volumes, against two real app cryptexes: raw APFS
//! containers whose one volume is sealed, with a hashed, headerless catalog and
//! a fext tree.
//!
//! `#[ignore]`d like `fixtures.rs`: the images are gitignored. Run with
//! `cargo test -p apfs -- --ignored`.

use apfs::{ApfsError, ApfsVolume, CompressionError, EntryKind};
use std::fs::File;
use std::io::BufReader;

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
                tally.read += 1;
            }
        }
    }
    eprintln!(
        "{} files ({} read, {} LZBITMAP), {} directories",
        tally.files, tally.read, tally.unsupported, tally.dirs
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
        (tally.files, tally.read, tally.unsupported, tally.dirs),
        (884, 320, 564, 163)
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
        (tally.files, tally.read, tally.unsupported, tally.dirs),
        (2326, 1028, 1298, 546)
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

const IOS: &str = "../tests/cryptex-ios16.5-appos.dmg";
const MACOS: &str = "../tests/cryptex-macos14.6-appos.dmg";

/// Info.plists that are stored uncompressed or zlib, not LZBITMAP.
const IOS_PLIST: &str = "/System/Library/PreferenceBundles/MobileSafariSettings.bundle/Info.plist";
const MACOS_PLIST: &str = "/System/Library/CoreServices/Web App.app/Contents/Resources/Base.lproj/Main.storyboardc/Info.plist";
