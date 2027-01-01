//! Fixture tests: the only coverage that runs the reader against images macOS
//! actually wrote.
//!
//! Every test here is `#[ignore]`d, so neither `cargo test` nor CI runs it —
//! the fixtures in `tests/` are gitignored and exist only on a maintainer's
//! machine. Run them with `cargo test -p hfsplus -- --ignored` before calling
//! parser work finished. They `.unwrap()` on `File::open`, so they panic
//! rather than skip when the fixtures are absent.

use hfsplus::btree::*;
use hfsplus::catalog::*;
use hfsplus::extents::*;
use hfsplus::volume::*;
use hfsplus::*;
use std::io::{BufReader, Read, Seek, SeekFrom};

fn open_hfsp() -> (BufReader<std::fs::File>, VolumeHeader, BTreeHeaderRecord) {
    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut reader = BufReader::new(file);
    let vol = VolumeHeader::parse(&mut reader).unwrap();
    let catalog_header =
        btree::read_btree_header(&mut reader, &vol.catalog_file, vol.block_size).unwrap();
    (reader, vol, catalog_header)
}

/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
///
/// Covers catalog lookup, extent-to-physical mapping and `ForkReader`
/// against a real volume. Previously looked for `KernelDebugKit.pkg`,
/// which is not on `hfsp.raw` — that is the Google Chrome volume and has
/// no `.pkg` at all.
///
/// `.VolumeIcon.icns` is a better oracle than the pkg was: ICNS stores its
/// own total length big-endian at offset 4, so the fork can be
/// cross-checked against a value carried inside the file data rather than
/// against a magic alone. At 72059 bytes over 2048-byte blocks it spans
/// ~36 blocks, so the mapping is genuinely exercised.
#[test]
#[ignore]
fn test_read_file_header_through_fork_reader() {
    const ICNS_MAGIC: &[u8; 4] = b"icns";

    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut reader = std::io::BufReader::new(file);
    let vol = hfsplus::volume::VolumeHeader::parse(&mut reader).unwrap();
    let catalog_header =
        btree::read_btree_header(&mut reader, &vol.catalog_file, vol.block_size).unwrap();
    let _extents_header =
        btree::read_btree_header(&mut reader, &vol.extents_file, vol.block_size).unwrap();

    let record = hfsplus::catalog::lookup_catalog(
        &mut reader,
        &vol,
        &catalog_header,
        hfsplus::catalog::CNID_ROOT_FOLDER,
        ".VolumeIcon.icns",
    )
    .unwrap();

    let file_rec = match record {
        Some(hfsplus::catalog::CatalogRecord::File(f)) => f,
        other => panic!(
            "Expected File record, got {:?}",
            other.map(|r| format!("{:?}", r))
        ),
    };

    // Raw read at the first extent's physical offset.
    let offset = file_rec.data_fork.extents[0].start_block as u64 * vol.block_size as u64;
    reader.seek(std::io::SeekFrom::Start(offset)).unwrap();
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).unwrap();
    assert_eq!(
        &magic, ICNS_MAGIC,
        "first extent should hold the ICNS magic"
    );

    let mut fork_reader = ForkReader::new(&mut reader, &file_rec.data_fork, vol.block_size);

    let mut header = [0u8; 8];
    fork_reader.read_exact(&mut header).unwrap();
    assert_eq!(&header[..4], ICNS_MAGIC, "ForkReader should read the magic");

    // ICNS carries its own length; it must agree with the catalog.
    let declared = u32::from_be_bytes(header[4..8].try_into().unwrap()) as u64;
    assert_eq!(
        declared, file_rec.data_fork.logical_size,
        "ICNS internal length should match the fork's logical size"
    );

    fork_reader.seek(SeekFrom::Start(0)).unwrap();
    let mut magic2 = [0u8; 4];
    fork_reader.read_exact(&mut magic2).unwrap();
    assert_eq!(&magic2, ICNS_MAGIC, "ForkReader seek+read should work");

    let end = fork_reader.seek(SeekFrom::End(0)).unwrap();
    assert_eq!(
        end, file_rec.data_fork.logical_size,
        "SeekFrom::End should match file size"
    );
}
/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_list_root_directory() {
    let (mut reader, vol, catalog_header) = open_hfsp();

    let entries = list_directory(&mut reader, &vol, &catalog_header, CNID_ROOT_FOLDER).unwrap();
    assert!(!entries.is_empty(), "Root directory should not be empty");
}
/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_resolve_root_path() {
    let (mut reader, vol, catalog_header) = open_hfsp();

    let entries = list_directory(&mut reader, &vol, &catalog_header, CNID_ROOT_FOLDER).unwrap();
    let first = entries.first().expect("Root should have entries");
    let path = format!("/{}", first.name_str().unwrap());
    let (_record, _name) = resolve_path(&mut reader, &vol, &catalog_header, &path).unwrap();
}
/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
///
/// `hfsp.raw` is the Google Chrome volume: plain HFS+ (0x482B, version 4),
/// not HFSX. It was previously asserted to be HFSX, which it has never
/// been.
#[test]
#[ignore]
fn test_parse_hfs_plus_volume_header() {
    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut reader = std::io::BufReader::new(file);
    let header = VolumeHeader::parse(&mut reader).unwrap();

    assert!(!header.is_hfsx, "hfsp.raw is HFS+, not HFSX");
    assert_eq!(header.signature, HFS_PLUS_SIGNATURE);
    assert_eq!(header.version, HFS_PLUS_VERSION);
    assert!(header.block_size > 0);
    assert!(header.total_blocks > 0);
    assert!(header.file_count > 0);
    assert!(header.folder_count > 0);
    assert!(header.catalog_file.logical_size > 0);
}
/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_read_btree_header_from_real_volume() {
    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut reader = std::io::BufReader::new(file);
    let vol = hfsplus::volume::VolumeHeader::parse(&mut reader).unwrap();

    let catalog_header = read_btree_header(&mut reader, &vol.catalog_file, vol.block_size).unwrap();

    assert!(catalog_header.node_size > 0);
    assert!(catalog_header.root_node > 0);
    assert!(catalog_header.leaf_records > 0);
}

/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
///
/// `list_directory`, `walk` and `stat` must tell one story: sizes match and
/// a symlink is a symlink in both, not a symlink in the listing and a
/// regular file in `stat`.
#[test]
#[ignore]
fn test_walk_entries_agree_with_stat() {
    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut vol = HfsVolume::open(std::io::BufReader::new(file)).unwrap();

    let entries = vol.walk().unwrap();
    let mut symlinks = 0usize;
    for entry in &entries {
        let path = entry.path_str().unwrap();
        let stat = vol.stat(&path).unwrap();
        assert_eq!(entry.entry.cnid, stat.cnid, "cnid of {path}");
        assert_eq!(entry.entry.size, stat.size, "size of {path}");
        assert_eq!(entry.entry.kind, stat.kind, "kind of {path}");
        if entry.entry.kind == EntryKind::Symlink {
            symlinks += 1;
        }
    }
    // The stat-kind fix is only exercised if the fixture has symlinks.
    assert!(symlinks > 0, "fixture should contain symlinks");
}

/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
///
/// The volume name comes from the root folder's thread record, and must be
/// the name of the root folder's own record under the root parent (CNID 1).
#[test]
#[ignore]
fn test_volume_name_matches_root_folder_record() {
    let (mut reader, vol, catalog_header) = open_hfsp();
    let name = volume_name(&mut reader, &vol, &catalog_header).unwrap();
    let under_root_parent =
        list_directory_records(&mut reader, &vol, &catalog_header, CNID_ROOT_PARENT).unwrap();
    assert_eq!(under_root_parent.len(), 1);
    assert_eq!(under_root_parent[0].name_str().unwrap(), name);
    assert_eq!(name, "Google Chrome");

    let file = std::fs::File::open("../tests/hfsp.raw").unwrap();
    let mut hfs = HfsVolume::open(std::io::BufReader::new(file)).unwrap();
    assert_eq!(hfs.volume_name().unwrap(), name);
}

/// Requires ../tests/hfsp.raw fixture. Run with `cargo test -- --ignored`.
///
/// Verifies Finder metadata parsing against a real macOS-written HFS+ volume:
/// symlinks carry `kSymLinkFileType` (`'slnk'`) and `kSymLinkCreator`
/// (`'rhap'`) in `CatalogFile::user_info` (`core/hfs_format.h`).
#[test]
#[ignore]
fn test_real_volume_finder_info() {
    let (mut reader, vol, catalog_header) = open_hfsp();

    let mut stack = vec![CNID_ROOT_FOLDER];
    let mut symlinks = 0usize;
    while let Some(parent) = stack.pop() {
        let records = list_directory_records(&mut reader, &vol, &catalog_header, parent).unwrap();
        for dir_rec in records {
            match dir_rec.record {
                CatalogRecord::Folder(ref folder) => stack.push(folder.folder_id),
                CatalogRecord::File(ref file)
                    if file.permissions.file_mode & 0o170000 == 0o120000 =>
                {
                    assert_eq!(
                        file.user_info.file_type,
                        SYMLINK_FILE_TYPE,
                        "symlink CNID {} ({:?}) should carry 'slnk' file_type",
                        file.file_id,
                        dir_rec.name_str()
                    );
                    assert_eq!(
                        file.user_info.file_creator,
                        SYMLINK_CREATOR,
                        "symlink CNID {} ({:?}) should carry 'rhap' file_creator",
                        file.file_id,
                        dir_rec.name_str()
                    );
                    symlinks += 1;
                }
                _ => {}
            }
        }
    }
    assert!(symlinks > 0, "hfsp.raw should contain symlinks");

    let Some(CatalogRecord::File(icon)) = lookup_catalog(
        &mut reader,
        &vol,
        &catalog_header,
        CNID_ROOT_FOLDER,
        ".VolumeIcon.icns",
    )
    .unwrap() else {
        panic!(".VolumeIcon.icns should exist on hfsp.raw");
    };
    assert_eq!(icon.data_fork.logical_size, 72_059);
    // Just verify the parsed metadata is readable without asserting speculative flags.
    let _ = (icon.user_info, icon.finder_info);
}
