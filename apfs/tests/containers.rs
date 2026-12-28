//! Synthetic multi-volume containers, driven through the public API only.
//!
//! Each image is built block by block: a container superblock, the container
//! object map, and per volume a superblock, a volume object map and an empty
//! catalog root. That is everything [`ApfsVolume::volumes`] and
//! [`ApfsVolume::open_volume`] read.
//!
//! The sealed-volume tests further down build one volume by hand, with a
//! catalog holding real records and a physical fext tree. Its catalog is
//! headerless and hashed and its integrity metadata holds the root hash, as
//! on the real cryptexes `tests/sealed.rs` reads.

use apfs::fletcher::fletcher64;
use apfs::superblock::{
    APFS_FS_UNENCRYPTED, APFS_INCOMPAT_SEALED_VOLUME, APFS_VOL_ROLE_DATA, APFS_VOL_ROLE_SYSTEM,
    APSB_MAGIC, NX_MAGIC,
};
use apfs::{ApfsError, ApfsVolume, EntryKind, MAX_DECMPFS_XATTR_BYTES, XattrKind};
use std::io::{Cursor, Read, Seek, SeekFrom};

const BS: usize = 4096;
// Storage bits as on disk: virtual is 0, physical 0x4000_0000.
const OBJ_VIRTUAL: u32 = 0;
const OBJ_PHYSICAL: u32 = 0x4000_0000;
const TYPE_NX_SUPERBLOCK: u32 = 0x01;
const TYPE_BTREE: u32 = 0x02;
const TYPE_BTREE_NODE: u32 = 0x03;
const TYPE_FEXT_TREE: u32 = 0x1F;
const BTNODE_FIXED_KV_SIZE: u16 = 0x0004;
const TYPE_OMAP: u32 = 0x0B;
const TYPE_FS: u32 = 0x0D;
const BTNODE_ROOT_LEAF: u16 = 0x0003;
/// Virtual OID of every volume's catalog; each volume has its own OMAP.
const CATALOG_OID: u64 = 0x404;

fn put(block: &mut [u8], at: usize, bytes: &[u8]) {
    block[at..at + bytes.len()].copy_from_slice(bytes);
}

fn seal(block: &mut [u8]) {
    let checksum = fletcher64(&block[8..]);
    put(block, 0, &checksum.to_le_bytes());
}

fn object(oid: u64, type_and_flags: u32) -> Vec<u8> {
    let mut block = vec![0u8; BS];
    put(&mut block, 8, &oid.to_le_bytes());
    put(&mut block, 16, &1u64.to_le_bytes());
    put(&mut block, 24, &type_and_flags.to_le_bytes());
    block
}

/// A root leaf of variable-size entries, in the order given.
fn root_leaf(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut block = object(1, TYPE_BTREE);
    let n = entries.len();
    let nh = 32;
    put(&mut block, nh, &BTNODE_ROOT_LEAF.to_le_bytes());
    put(&mut block, nh + 4, &(n as u32).to_le_bytes());
    put(&mut block, nh + 10, &((8 * n) as u16).to_le_bytes());

    let toc = nh + 24;
    let mut key_at = toc + 8 * n;
    let key_area = key_at;
    let val_end = BS - 40;
    let mut val_off = 0;
    for (i, (key, val)) in entries.iter().enumerate() {
        val_off += val.len();
        let t = toc + 8 * i;
        put(&mut block, t, &((key_at - key_area) as u16).to_le_bytes());
        put(&mut block, t + 2, &(key.len() as u16).to_le_bytes());
        put(&mut block, t + 4, &(val_off as u16).to_le_bytes());
        put(&mut block, t + 6, &(val.len() as u16).to_le_bytes());
        put(&mut block, key_at, key);
        put(&mut block, val_end - val_off, val);
        key_at += key.len();
    }
    // BTreeInfo: node size, key count, node count.
    put(&mut block, val_end + 4, &(BS as u32).to_le_bytes());
    put(&mut block, val_end + 24, &(n as u64).to_le_bytes());
    put(&mut block, val_end + 32, &1u64.to_le_bytes());
    seal(&mut block);
    block
}

/// An object map at `oid` whose tree root sits at `tree_block`.
fn omap(tree_block: u64) -> Vec<u8> {
    let mut block = object(0, TYPE_OMAP);
    put(&mut block, 48, &tree_block.to_le_bytes());
    seal(&mut block);
    block
}

/// An OMAP tree mapping each `(oid, paddr)` at xid 1.
fn omap_tree(mappings: &[(u64, u64)]) -> Vec<u8> {
    let entries: Vec<_> = mappings
        .iter()
        .map(|&(oid, paddr)| {
            let key = [oid.to_le_bytes(), 1u64.to_le_bytes()].concat();
            let val = [0u32.to_le_bytes(), (BS as u32).to_le_bytes()]
                .concat()
                .into_iter()
                .chain(paddr.to_le_bytes())
                .collect();
            (key, val)
        })
        .collect();
    root_leaf(&entries)
}

struct Vol {
    name: &'static str,
    role: u16,
    fs_flags: u64,
    incompat: u64,
    uuid: [u8; 16],
    group: [u8; 16],
    /// Physical root of the fext tree; written only when non-zero.
    fext_root: u64,
}

fn apsb(oid: u64, vol: &Vol, omap_block: u64) -> Vec<u8> {
    let mut block = object(oid, OBJ_VIRTUAL | TYPE_FS);
    put(&mut block, 0x20, &APSB_MAGIC.to_le_bytes());
    put(&mut block, 0x80, &omap_block.to_le_bytes());
    put(&mut block, 0x38, &vol.incompat.to_le_bytes());
    put(&mut block, 0x74, &(OBJ_VIRTUAL | TYPE_BTREE).to_le_bytes()); // root_tree_type
    put(&mut block, 0x88, &CATALOG_OID.to_le_bytes());
    put(&mut block, 0xF0, &vol.uuid);
    put(&mut block, 0x108, &vol.fs_flags.to_le_bytes());
    put(&mut block, 0x2C0, vol.name.as_bytes());
    put(&mut block, 0x3C4, &vol.role.to_le_bytes());
    put(&mut block, 0x3F0, &vol.group);
    if vol.fext_root != 0 {
        put(&mut block, 0x400, &INTEGRITY_META_OID.to_le_bytes());
        put(&mut block, 0x408, &vol.fext_root.to_le_bytes());
        put(
            &mut block,
            0x410,
            &(OBJ_PHYSICAL | TYPE_BTREE).to_le_bytes(),
        );
    }
    seal(&mut block);
    block
}

/// Volume OID for slot `index`.
fn vol_oid(index: usize) -> u64 {
    0x400 + 2 * index as u64
}

/// A container with `slots` volume slots; `Some` slots hold a volume.
///
/// Blocks: 0 NXSB, 1 container OMAP, 2 its tree, then four per volume:
/// superblock, volume OMAP, its tree, empty catalog root.
fn container(slots: &[Option<Vol>]) -> Vec<Vec<u8>> {
    let mut blocks = vec![Vec::new(), omap(2), Vec::new()];
    let mut mappings = Vec::new();
    for (index, vol) in slots.iter().enumerate() {
        let Some(vol) = vol else { continue };
        let base = blocks.len() as u64;
        mappings.push((vol_oid(index), base));
        blocks.push(apsb(vol_oid(index), vol, base + 1));
        blocks.push(omap(base + 2));
        blocks.push(omap_tree(&[(CATALOG_OID, base + 3)]));
        blocks.push(root_leaf(&[]));
    }
    blocks[2] = omap_tree(&mappings);

    let mut nxsb = object(1, TYPE_NX_SUPERBLOCK);
    put(&mut nxsb, 0x20, &NX_MAGIC.to_le_bytes());
    put(&mut nxsb, 0x24, &(BS as u32).to_le_bytes());
    put(&mut nxsb, 0x28, &(blocks.len() as u64).to_le_bytes());
    put(&mut nxsb, 0xA0, &1u64.to_le_bytes()); // omap_oid
    put(&mut nxsb, 0xB4, &(slots.len() as u32).to_le_bytes());
    for (index, vol) in slots.iter().enumerate() {
        if vol.is_some() {
            put(&mut nxsb, 0xB8 + 8 * index, &vol_oid(index).to_le_bytes());
        }
    }
    seal(&mut nxsb);
    blocks[0] = nxsb;
    blocks
}

fn system() -> Vol {
    Vol {
        name: "Macintosh HD",
        role: APFS_VOL_ROLE_SYSTEM,
        fs_flags: APFS_FS_UNENCRYPTED,
        incompat: 0,
        uuid: [0x11; 16],
        group: [0x99; 16],
        fext_root: 0,
    }
}

fn data() -> Vol {
    Vol {
        name: "Macintosh HD - Data",
        role: APFS_VOL_ROLE_DATA,
        fs_flags: 0,
        incompat: 0,
        uuid: [0x22; 16],
        group: [0x99; 16],
        fext_root: 0,
    }
}

fn disk(blocks: &[Vec<u8>]) -> Cursor<Vec<u8>> {
    Cursor::new(blocks.concat())
}

/// Block index of the superblock of the `n`th present volume.
fn apsb_block(n: usize) -> usize {
    3 + 4 * n
}

#[test]
fn lists_every_volume_with_its_slot() {
    let blocks = container(&[Some(system()), None, Some(data())]);
    let entries = ApfsVolume::volumes(&mut disk(&blocks)).unwrap();

    let listed: Vec<_> = entries
        .iter()
        .map(|e| {
            let d = e.details.as_ref().unwrap();
            let fields = (d.role, d.encrypted, d.sealed, d.uuid, d.volume_group_id);
            (e.index, e.oid, d.name.as_str(), fields)
        })
        .collect();
    assert_eq!(
        listed,
        [
            (
                0,
                vol_oid(0),
                "Macintosh HD",
                (APFS_VOL_ROLE_SYSTEM, false, false, [0x11; 16], [0x99; 16])
            ),
            (
                2,
                vol_oid(2),
                "Macintosh HD - Data",
                (APFS_VOL_ROLE_DATA, true, false, [0x22; 16], [0x99; 16])
            ),
        ]
    );
}

#[test]
fn opens_any_listed_volume() {
    let blocks = container(&[Some(system()), None, Some(data())]);
    let mut reader = disk(&blocks);
    for entry in ApfsVolume::volumes(&mut reader).unwrap() {
        let mut vol = ApfsVolume::open_volume(&mut reader, entry.index).unwrap();
        assert_eq!(vol.volume_info().name, entry.details.unwrap().name);
        assert!(vol.walk().unwrap().is_empty());
        assert!(!vol.exists("/.VolumeIcon.icns").unwrap());
    }
}

#[test]
fn open_mounts_the_first_listed_volume() {
    let blocks = container(&[None, Some(data()), Some(system())]);
    let vol = ApfsVolume::open(disk(&blocks)).unwrap();
    assert_eq!(vol.volume_info().name, "Macintosh HD - Data");
}

/// The verify-seal setting round-trips on an unsealed volume too, where it
/// has nothing to skip.
#[test]
fn verify_seal_setting_holds_on_an_unsealed_volume() {
    let blocks = container(&[Some(data())]);
    let mut vol = ApfsVolume::open(disk(&blocks)).unwrap();
    assert!(vol.verify_seal());
    vol.set_verify_seal(false);
    assert!(!vol.verify_seal());
    assert!(vol.walk().unwrap().is_empty());
}

#[test]
fn an_empty_or_missing_slot_is_no_volume() {
    let blocks = container(&[Some(system()), None]);
    for index in [1, 2, 100, usize::MAX] {
        let err = ApfsVolume::open_volume(disk(&blocks), index).err();
        assert!(matches!(err, Some(ApfsError::NoVolume)), "{index}: {err:?}");
    }
}

#[test]
fn a_container_with_no_volumes_lists_none() {
    let blocks = container(&[None, None]);
    assert!(ApfsVolume::volumes(&mut disk(&blocks)).unwrap().is_empty());
    let err = ApfsVolume::open(disk(&blocks)).err();
    assert!(matches!(err, Some(ApfsError::NoVolume)), "{err:?}");
}

/// A damaged second superblock is detected by its checksum, reported in its
/// own entry, and leaves the first volume listable and openable.
#[test]
fn a_corrupt_volume_superblock_fails_only_that_volume() {
    let mut blocks = container(&[Some(system()), Some(data())]);
    blocks[apsb_block(1)][0x2C0] ^= 0xFF;
    let mut reader = disk(&blocks);

    let entries = ApfsVolume::volumes(&mut reader).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].details.as_ref().unwrap().name, "Macintosh HD");
    assert!(
        matches!(entries[1].details, Err(ApfsError::InvalidChecksum)),
        "{:?}",
        entries[1].details
    );

    let err = ApfsVolume::open_volume(&mut reader, 1).err();
    assert!(matches!(err, Some(ApfsError::InvalidChecksum)), "{err:?}");
    let vol = ApfsVolume::open_volume(&mut reader, 0).unwrap();
    assert_eq!(vol.volume_info().name, "Macintosh HD");
    let vol = ApfsVolume::open(&mut reader).unwrap();
    assert_eq!(vol.volume_info().name, "Macintosh HD");
}

/// A first volume that cannot be read does not hide the second. `open` still
/// fails, as it always has: it means the first volume.
#[test]
fn a_corrupt_first_volume_does_not_hide_the_second() {
    let mut blocks = container(&[Some(system()), Some(data())]);
    blocks[apsb_block(0)][0x2C0] ^= 0xFF;
    let mut reader = disk(&blocks);

    let entries = ApfsVolume::volumes(&mut reader).unwrap();
    assert!(entries[0].details.is_err());
    assert_eq!(
        entries[1].details.as_ref().unwrap().name,
        "Macintosh HD - Data"
    );
    assert!(ApfsVolume::open(&mut reader).is_err());
    assert!(ApfsVolume::open_volume(&mut reader, 1).is_ok());
}

/// A volume OID the container object map does not hold is reported against
/// that volume alone.
#[test]
fn an_unmapped_volume_oid_fails_only_that_volume() {
    let mut blocks = container(&[Some(system()), Some(data())]);
    // Point slot 1 at an OID absent from the container OMAP.
    blocks[0][0xB8 + 8..0xB8 + 16].copy_from_slice(&0x999u64.to_le_bytes());
    seal(&mut blocks[0]);

    let entries = ApfsVolume::volumes(&mut disk(&blocks)).unwrap();
    assert!(entries[0].details.is_ok());
    assert_eq!(entries[1].oid, 0x999);
    assert!(
        matches!(entries[1].details, Err(ApfsError::CorruptedData(_))),
        "{:?}",
        entries[1].details
    );
}

/// A damaged container superblock fails the listing: there is nothing to
/// enumerate without it.
#[test]
fn a_corrupt_container_superblock_fails_the_listing() {
    let mut blocks = container(&[Some(system())]);
    blocks[0][0xA0] ^= 0xFF;
    let err = ApfsVolume::volumes(&mut disk(&blocks)).err();
    assert!(matches!(err, Some(ApfsError::InvalidChecksum)), "{err:?}");
}

/// The volume array is bounded by the spec's 100 slots whatever
/// `max_file_systems` claims, so a huge claim neither allocates nor reads past
/// the superblock's array.
#[test]
fn a_huge_max_file_systems_lists_only_real_slots() {
    let mut blocks = container(&[Some(system())]);
    blocks[0][0xB4..0xB8].copy_from_slice(&u32::MAX.to_le_bytes());
    seal(&mut blocks[0]);
    let entries = ApfsVolume::volumes(&mut disk(&blocks)).unwrap();
    assert_eq!(entries.len(), 1);
}

// ---------------------------------------------------------------------------
// Sealed volumes: file extents in a physical fext tree, not the catalog.
// ---------------------------------------------------------------------------

/// Little-endian concatenation of u64 words.
fn words(values: &[u64]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// A physical fixed-size-KV node of the fext tree: 16-byte keys, 16-byte
/// leaf values or 8-byte child block numbers. The root gets a BTreeInfo.
fn fext_node(root: bool, level: u16, entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    // As a Mac writes them: 0x40000002 for the root, 0x40000003 below it.
    let ty = if root { TYPE_BTREE } else { TYPE_BTREE_NODE };
    let mut block = object(0, OBJ_PHYSICAL | ty);
    put(&mut block, 28, &TYPE_FEXT_TREE.to_le_bytes());
    let n = entries.len();
    let mut flags = BTNODE_FIXED_KV_SIZE;
    if root {
        flags |= 0x0001;
    }
    if level == 0 {
        flags |= 0x0002;
    }
    let nh = 32;
    put(&mut block, nh, &flags.to_le_bytes());
    put(&mut block, nh + 2, &level.to_le_bytes());
    put(&mut block, nh + 4, &(n as u32).to_le_bytes());
    put(&mut block, nh + 10, &((4 * n) as u16).to_le_bytes());
    let toc = nh + 24;
    let key_area = toc + 4 * n;
    let val_end = if root { BS - 40 } else { BS };
    for (i, (key, val)) in entries.iter().enumerate() {
        let val_off = (i + 1) * val.len();
        put(&mut block, toc + 4 * i, &((16 * i) as u16).to_le_bytes());
        put(&mut block, toc + 4 * i + 2, &(val_off as u16).to_le_bytes());
        put(&mut block, key_area + 16 * i, key);
        put(&mut block, val_end - val_off, val);
    }
    if root {
        put(&mut block, val_end, &0u32.to_le_bytes());
        put(&mut block, val_end + 4, &(BS as u32).to_le_bytes());
        put(&mut block, val_end + 8, &16u32.to_le_bytes());
        put(&mut block, val_end + 12, &16u32.to_le_bytes());
    }
    seal(&mut block);
    block
}

/// A fext leaf record: `(private_id, logical_addr) -> (length, phys_block)`.
fn fext(private_id: u64, logical: u64, len: u64, phys: u64) -> (Vec<u8>, Vec<u8>) {
    (words(&[private_id, logical]), words(&[len, phys]))
}

fn cat_key(oid: u64, j_type: u64) -> Vec<u8> {
    (oid | (j_type << 60)).to_le_bytes().to_vec()
}

fn drec_typed(parent: u64, name: &str, file_id: u64, file_type: u16) -> (Vec<u8>, Vec<u8>) {
    let mut key = cat_key(parent, 9);
    key.extend(((name.len() + 1) as u32).to_le_bytes());
    key.extend(name.as_bytes());
    key.push(0);
    let mut val = words(&[file_id, 0]);
    val.extend(file_type.to_le_bytes());
    (key, val)
}

fn drec(parent: u64, name: &str, file_id: u64) -> (Vec<u8>, Vec<u8>) {
    drec_typed(parent, name, file_id, 8) // DT_REG
}

/// A regular-file inode whose data stream is `private_id`, `size` bytes, with
/// `bsd_flags` at offset 68 (`j_inode_val_t::bsd_flags`).
fn inode_with_flags(oid: u64, private_id: u64, size: u64, bsd_flags: u32) -> (Vec<u8>, Vec<u8>) {
    let mut val = vec![0u8; 92];
    put(&mut val, 0, &2u64.to_le_bytes());
    put(&mut val, 8, &private_id.to_le_bytes());
    put(&mut val, 56, &1u32.to_le_bytes()); // nlink
    put(&mut val, 68, &bsd_flags.to_le_bytes());
    put(&mut val, 80, &0o100644u16.to_le_bytes());
    // xf_blob: one INO_EXT_TYPE_DSTREAM field of 40 bytes.
    val.extend(1u16.to_le_bytes());
    val.extend(40u16.to_le_bytes());
    val.extend([8u8, 0]);
    val.extend(40u16.to_le_bytes());
    val.extend(words(&[size, size, 0, 0, 0]));
    (cat_key(oid, 3), val)
}

/// A regular-file inode whose data stream is `private_id`, `size` bytes.
fn inode(oid: u64, private_id: u64, size: u64) -> (Vec<u8>, Vec<u8>) {
    inode_with_flags(oid, private_id, size, 0)
}

/// A directory inode with `bsd_flags` at offset 68.
fn dir_inode_with_flags(oid: u64, bsd_flags: u32) -> (Vec<u8>, Vec<u8>) {
    let mut val = vec![0u8; 92];
    put(&mut val, 0, &2u64.to_le_bytes());
    put(&mut val, 8, &oid.to_le_bytes());
    put(&mut val, 56, &2u32.to_le_bytes()); // nlink
    put(&mut val, 68, &bsd_flags.to_le_bytes());
    put(&mut val, 80, &0o040755u16.to_le_bytes());
    (cat_key(oid, 3), val)
}

/// A data-stream xattr on `oid` whose stream is `obj_id`, `size` bytes.
fn xattr_stream(oid: u64, name: &str, obj_id: u64, size: u64) -> (Vec<u8>, Vec<u8>) {
    let mut key = cat_key(oid, 4);
    key.extend(((name.len() + 1) as u16).to_le_bytes());
    key.extend(name.as_bytes());
    key.push(0);
    let mut val = 1u16.to_le_bytes().to_vec(); // XATTR_DATA_STREAM
    val.extend(48u16.to_le_bytes());
    val.extend(words(&[obj_id, size, size, 0, 0, 0]));
    (key, val)
}

/// An embedded xattr (`XATTR_DATA_EMBEDDED` 0x2) on `oid`.
fn xattr_embedded(oid: u64, name: &str, data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let mut key = cat_key(oid, 4);
    key.extend(((name.len() + 1) as u16).to_le_bytes());
    key.extend(name.as_bytes());
    key.push(0);
    let mut val = 2u16.to_le_bytes().to_vec();
    val.extend((data.len() as u16).to_le_bytes());
    val.extend(data);
    (key, val)
}

/// A file data hash record, laid out from the reference by hand: key
/// `j_file_info_key_t` (type 13, then `info_and_lba` with
/// `APFS_FILE_INFO_DATA_HASH` 1 in the top byte and the chunk's logical byte
/// offset below), value `hashed_len` u16, `hash_size` u8 32, SHA-256.
fn file_info(stream: u64, offset: u64, hashed_len: u16, hashed: &[u8]) -> (Vec<u8>, Vec<u8>) {
    use sha2::Digest;
    let mut key = cat_key(stream, 13);
    key.extend(((1u64 << 56) | offset).to_le_bytes());
    let mut val = hashed_len.to_le_bytes().to_vec();
    val.push(32);
    val.extend(sha2::Sha256::digest(hashed));
    (key, val)
}

/// A catalog file extent record (`j_file_extent_key_t`/`_val_t`).
fn cat_extent(private_id: u64, logical: u64, len: u64, phys: u64) -> (Vec<u8>, Vec<u8>) {
    let mut key = cat_key(private_id, 8);
    key.extend(logical.to_le_bytes());
    (key, words(&[len, phys, 0]))
}

const RSRC: &str = "com.apple.ResourceFork";
const CATALOG: usize = 6;
/// Index into `sealed_container()`; `X` spans three blocks, so this is block 16.
const INTEGRITY_META: usize = 14;
const INTEGRITY_META_BLOCK: u64 = 16;
/// Virtual OID of the sealed volume's integrity metadata.
const INTEGRITY_META_OID: u64 = 0x40A;

/// The catalog records of the sealed volume; see [`sealed_container`].
fn sealed_catalog_records() -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut decmpfs = 0x636D_7066u32.to_le_bytes().to_vec(); // "fpmc"
    decmpfs.extend(10u32.to_le_bytes());
    decmpfs.extend(Z_SIZE.to_le_bytes());
    vec![
        drec(2, "f", 16),
        drec(2, "short", 17),
        drec(2, "z", 19),
        inode(16, 16, F_SIZE),
        xattr_stream(16, RSRC, 18, 4096),
        cat_extent(16, 0, 12288, 13),
        // One 3-block chunk: A, the hole, then B with its slack, whole.
        file_info(16, 0, 3, &[[b'A'; BS], [0; BS], [b'B'; BS]].concat()),
        inode(17, 17, 8192),
        // Two 1-block chunks; the extents hold only the first.
        file_info(17, 0, 1, &[b'A'; BS]),
        file_info(17, 4096, 1, &[b'A'; BS]),
        inode_with_flags(19, 19, 0, apfs::catalog::UF_COMPRESSED),
        xattr_stream(19, RSRC, 20, z_fork().len() as u64),
        xattr_embedded(19, "com.apple.decmpfs", &decmpfs),
        // The decompressed file, zero-padded to two blocks.
        file_info(
            20,
            0,
            2,
            &[expected_z(), vec![0; 2 * BS - Z_SIZE as usize]].concat(),
        ),
    ]
}

/// Size of `/z` once decompressed.
const Z_SIZE: u64 = 5000;

fn expected_z() -> Vec<u8> {
    vec![b'Z'; Z_SIZE as usize]
}

/// `/z`'s resource fork, decmpfs type 10: an offset table for its one block,
/// then the block, a marker byte and the bytes stored as they are.
fn z_fork() -> Vec<u8> {
    let mut fork = 8u32.to_le_bytes().to_vec();
    fork.extend((8 + 1 + Z_SIZE as u32).to_le_bytes());
    fork.push(0xFF);
    fork.extend(expected_z());
    fork
}

/// A sealed catalog root leaf, as the reference describes one and the real
/// cryptexes store it: no object header (BTNODE_NOHEADER 0x10: "the `btn_o`
/// field [...] is always zero"), `btn_flags` ROOT 0x1 | LEAF 0x2 | HASHED 0x8
/// | NOHEADER 0x10, and `bt_flags` BTREE_HASHED 0x80 | BTREE_NOHEADER 0x100.
fn sealed_catalog() -> Vec<u8> {
    let mut block = root_leaf(&sealed_catalog_records());
    block[..32].fill(0);
    put(&mut block, 32, &0x1Bu16.to_le_bytes());
    put(&mut block, BS - 40, &0x180u32.to_le_bytes());
    block
}

/// `integrity_meta_phys_t` for `catalog`: version 2, APFS_HASH_SHA256 (1),
/// root hash at offset 128 (the real cryptexes' values), `flags` as given.
fn integrity_meta(catalog: &[u8], flags: u32) -> Vec<u8> {
    use sha2::Digest;
    let mut block = object(INTEGRITY_META_OID, OBJ_VIRTUAL | 0x1E);
    put(&mut block, 32, &2u32.to_le_bytes());
    put(&mut block, 36, &flags.to_le_bytes());
    put(&mut block, 40, &1u32.to_le_bytes());
    put(&mut block, 44, &128u32.to_le_bytes());
    put(&mut block, 128, &sha2::Sha256::digest(catalog));
    seal(&mut block);
    block
}
const F_SIZE: u64 = 10_000;
const FEXT_ROOT: usize = 7;
const FEXT_LEAF: usize = 8;

/// One sealed volume.
///
/// `/f` (inode 16, stream 16) is 10 000 bytes over three fext extents: 4 KiB
/// of `A`, an explicit 4 KiB hole (physical block 0), then `B`. It also has a
/// 4 KiB resource fork (stream 18) of `R`. `/short` (inode 17, stream 17)
/// claims 8 KiB but its only extent holds 4 KiB. `/z` (inode 19) is
/// compressed into its resource fork (stream 20). Every stream has file data
/// hashes except the resource fork of `/f`.
///
/// The catalog also holds a decoy extent for stream 16 pointing at `X`, which
/// is what an unsealed read would find.
///
/// Blocks: 0 NXSB, 1-2 container OMAP, 3 APSB, 4-5 volume OMAP, 6 catalog,
/// 7 fext root, 8-9 fext leaves, 10-12 data `A`, `B`, `R`, 13-15 `X`,
/// 16 integrity metadata, 17-18 `/z`'s resource fork.
fn sealed_container() -> Vec<Vec<u8>> {
    let vol = Vol {
        incompat: APFS_INCOMPAT_SEALED_VOLUME,
        fext_root: FEXT_ROOT as u64,
        ..system()
    };
    let catalog = sealed_catalog();
    let leaf_a = fext_node(
        false,
        0,
        &[
            fext(16, 0, 4096, 10),
            fext(16, 4096, 4096, 0),
            fext(16, 8192, 4096, 11),
        ],
    );
    let leaf_b = fext_node(
        false,
        0,
        &[
            fext(17, 0, 4096, 10),
            fext(18, 0, 4096, 12),
            fext(20, 0, 2 * BS as u64, Z_FORK_BLOCK),
        ],
    );
    let root = fext_node(
        true,
        1,
        &[
            (words(&[16, 0]), words(&[FEXT_LEAF as u64])),
            (words(&[17, 0]), words(&[FEXT_LEAF as u64 + 1])),
        ],
    );

    let mut nxsb = object(1, TYPE_NX_SUPERBLOCK);
    put(&mut nxsb, 0x20, &NX_MAGIC.to_le_bytes());
    put(&mut nxsb, 0x24, &(BS as u32).to_le_bytes());
    put(&mut nxsb, 0x28, &19u64.to_le_bytes());
    put(&mut nxsb, 0xA0, &1u64.to_le_bytes());
    put(&mut nxsb, 0xB4, &1u32.to_le_bytes());
    put(&mut nxsb, 0xB8, &vol_oid(0).to_le_bytes());
    seal(&mut nxsb);

    vec![
        nxsb,
        omap(2),
        omap_tree(&[(vol_oid(0), 3)]),
        apsb(vol_oid(0), &vol, 4),
        omap(5),
        omap_tree(&[(CATALOG_OID, 6), (INTEGRITY_META_OID, INTEGRITY_META_BLOCK)]),
        catalog.clone(),
        root,
        leaf_a,
        leaf_b,
        vec![b'A'; BS],
        vec![b'B'; BS],
        vec![b'R'; BS],
        vec![b'X'; 3 * BS],
        integrity_meta(&catalog, 0),
        {
            let mut fork = z_fork();
            fork.resize(2 * BS, 0);
            fork
        },
    ]
}

/// Index into `sealed_container()` and block of `/z`'s resource fork.
const Z_FORK: usize = 15;
const Z_FORK_BLOCK: u64 = 17;
/// Index of the `A` block.
const DATA_A: usize = 10;

fn expected_f() -> Vec<u8> {
    let mut f = vec![b'A'; 4096];
    f.extend([0u8; 4096]);
    f.extend(vec![b'B'; F_SIZE as usize - 8192]);
    f
}

fn open_sealed(blocks: &[Vec<u8>]) -> ApfsVolume<Cursor<Vec<u8>>> {
    ApfsVolume::open(disk(blocks)).unwrap()
}

#[test]
fn a_sealed_volume_is_listed_as_sealed() {
    let entries = ApfsVolume::volumes(&mut disk(&sealed_container())).unwrap();
    assert!(entries[0].details.as_ref().unwrap().sealed);
}

#[test]
fn sealed_read_file_uses_the_fext_tree() {
    let mut vol = open_sealed(&sealed_container());
    assert_eq!(vol.read_file("/f").unwrap(), expected_f());
}

#[test]
fn sealed_read_file_to_uses_the_fext_tree() {
    let mut vol = open_sealed(&sealed_container());
    let mut out = Vec::new();
    assert_eq!(vol.read_file_to("/f", &mut out).unwrap(), F_SIZE);
    assert_eq!(out, expected_f());
}

#[test]
fn sealed_open_file_uses_the_fext_tree() {
    let mut vol = open_sealed(&sealed_container());
    let mut fork = vol.open_file("/f").unwrap();
    let mut out = Vec::new();
    fork.read_to_end(&mut out).unwrap();
    assert_eq!(out, expected_f());

    // Inside the explicit hole.
    fork.seek(SeekFrom::Start(5000)).unwrap();
    let mut buf = [0xFFu8; 8];
    fork.read_exact(&mut buf).unwrap();
    assert_eq!(buf, [0; 8]);
}

/// Resource forks, and so decmpfs resource-fork payloads, are data streams
/// whose extents are in the fext tree too. The decompressed file is verified
/// against the resource fork stream's data hashes.
#[test]
fn sealed_resource_fork_payload_uses_the_fext_tree() {
    let mut vol = open_sealed(&sealed_container());
    assert_eq!(vol.read_file("/z").unwrap(), expected_z());
    let mut out = Vec::new();
    assert_eq!(vol.read_file_to("/z", &mut out).unwrap(), Z_SIZE);
    assert_eq!(out, expected_z());
}

/// A data-stream xattr's stored bytes have no hashes of their own, so a
/// sealed volume does not return them.
#[test]
fn sealed_data_stream_xattrs_are_unsupported() {
    let mut vol = open_sealed(&sealed_container());
    let err = vol.get_xattr("/f", RSRC).err();
    assert!(matches!(err, Some(ApfsError::Unsupported(_))), "{err:?}");
    let decmpfs = vol.get_xattr("/z", "com.apple.decmpfs").unwrap().unwrap();
    assert_eq!(&decmpfs[..4], b"fpmc");
}

/// A byte flipped in a data block fails every sealed read of that file, and
/// no other.
#[test]
fn sealed_file_data_is_verified() {
    let mut blocks = sealed_container();
    blocks[DATA_A][123] ^= 1;
    let mut vol = open_sealed(&blocks);
    let is_mismatch = |err: &Option<ApfsError>| matches!(err, Some(ApfsError::CorruptedData(m)) if m.contains("data hash"));

    let err = vol.read_file("/f").err();
    assert!(is_mismatch(&err), "{err:?}");
    let mut out = Vec::new();
    let err = vol.read_file_to("/f", &mut out).err();
    assert!(is_mismatch(&err), "{err:?}");
    assert!(out.is_empty(), "{} unverified bytes written", out.len());
    let mut fork = vol.open_file("/f").unwrap();
    let err = fork.read(&mut [0u8; 1]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    assert_eq!(vol.read_file("/z").unwrap(), expected_z());
}

#[test]
fn sealed_compressed_data_is_verified() {
    let mut blocks = sealed_container();
    blocks[Z_FORK][100] ^= 1;
    let mut vol = open_sealed(&blocks);
    let err = vol.read_file("/z").err();
    assert!(
        matches!(&err, Some(ApfsError::CorruptedData(m)) if m.contains("data hash")),
        "{err:?}"
    );
    assert_eq!(vol.read_file("/f").unwrap(), expected_f());
}

/// Every sealed stream with data must carry data hashes; one without fails
/// rather than read unverified.
#[test]
fn a_sealed_file_without_data_hashes_is_corrupt() {
    let mut blocks = sealed_container();
    let records: Vec<_> = sealed_catalog_records()
        .into_iter()
        .filter(|(key, _)| key[..8] != (16u64 | 13 << 60).to_le_bytes())
        .collect();
    let mut catalog = root_leaf(&records);
    catalog[..32].fill(0);
    put(&mut catalog, 32, &0x1Bu16.to_le_bytes());
    put(&mut catalog, BS - 40, &0x180u32.to_le_bytes());
    blocks[INTEGRITY_META] = integrity_meta(&catalog, 0);
    blocks[CATALOG] = catalog;
    let mut vol = open_sealed(&blocks);
    for err in [
        vol.read_file("/f").err(),
        vol.read_file_to("/f", &mut Vec::new()).err(),
        vol.open_file("/f").err(),
    ] {
        assert!(
            matches!(&err, Some(ApfsError::CorruptedData(m)) if m.contains("no file data hashes")),
            "{err:?}"
        );
    }
}

/// The same image with the sealed flag cleared reads the catalog's extents
/// instead, which is how the fext tree was missed before.
#[test]
fn an_unsealed_volume_reads_catalog_extents() {
    let mut blocks = sealed_container();
    blocks[3][0x38] = 0;
    seal(&mut blocks[3]);
    // An unsealed volume's catalog has headers and checksums.
    blocks[CATALOG] = root_leaf(&sealed_catalog_records());
    let mut vol = open_sealed(&blocks);
    assert_eq!(vol.read_file("/f").unwrap(), vec![b'X'; F_SIZE as usize]);
}

/// Before hashes were verified, every sealed catalog failed here: a
/// headerless node has no Fletcher checksum.
#[test]
fn a_sealed_catalog_is_listed() {
    let mut vol = open_sealed(&sealed_container());
    let names: Vec<_> = vol
        .list_directory("/")
        .unwrap()
        .into_iter()
        .map(|e| e.name_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["f", "short", "z"]);
}

/// The catalog root is checked against the integrity metadata's root hash.
#[test]
fn a_tampered_sealed_catalog_is_rejected() {
    let mut blocks = sealed_container();
    blocks[CATALOG][2048] ^= 1;
    let mut vol = open_sealed(&blocks);
    let err = vol.list_directory("/").err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");
}

/// APFS_SEAL_BROKEN (1 << 0): the hashes no longer authenticate the tree,
/// so verified reads are `Unsupported`. The volume still opens, and reads
/// with verification off.
#[test]
fn a_broken_seal_is_unsupported_while_verifying() {
    let mut blocks = sealed_container();
    blocks[INTEGRITY_META] = integrity_meta(&blocks[CATALOG], 1);
    let mut vol = open_sealed(&blocks);
    let err = vol.list_directory("/").err();
    assert!(matches!(err, Some(ApfsError::Unsupported(_))), "{err:?}");
    vol.set_verify_seal(false);
    assert_eq!(vol.read_file("/f").unwrap(), expected_f());
}

/// With verification off nothing is checked against the seal: a tampered
/// catalog and tampered file data read, the flipped bytes included.
#[test]
fn verification_off_reads_tampered_data() {
    let mut blocks = sealed_container();
    blocks[CATALOG][2048] ^= 1;
    blocks[DATA_A][123] ^= 1;
    blocks[Z_FORK][100] = b'Y';
    let mut vol = open_sealed(&blocks);
    assert!(vol.verify_seal());
    assert!(vol.list_directory("/").is_err());

    vol.set_verify_seal(false);
    assert!(!vol.verify_seal());
    let mut f = expected_f();
    f[123] ^= 1;
    assert_eq!(vol.read_file("/f").unwrap(), f);
    let mut out = Vec::new();
    vol.read_file_to("/f", &mut out).unwrap();
    assert_eq!(out, f);
    let mut streamed = Vec::new();
    vol.open_file("/f")
        .unwrap()
        .read_to_end(&mut streamed)
        .unwrap();
    assert_eq!(streamed, f);
    // `/z`'s fork: table 8 bytes, marker 1, so fork byte 100 is file byte 91.
    let mut z = expected_z();
    z[91] = b'Y';
    assert_eq!(vol.read_file("/z").unwrap(), z);

    vol.set_verify_seal(true);
    assert!(vol.list_directory("/").is_err());
}

/// With verification off a data-stream xattr's stored bytes are returned,
/// and a short file behaves as on an unsealed volume.
#[test]
fn verification_off_reads_like_an_unsealed_volume() {
    let mut vol = open_sealed(&sealed_container());
    vol.set_verify_seal(false);
    assert_eq!(vol.get_xattr("/f", RSRC).unwrap(), Some(vec![b'R'; 4096]));

    let err = vol.read_file("/short").err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");
    let mut out = Vec::new();
    assert_eq!(vol.read_file_to("/short", &mut out).unwrap(), 4096);
    let mut fork = vol.open_file("/short").unwrap();
    let err = fork.read_to_end(&mut Vec::new()).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

/// Checksums of objects with a header still hold with verification off.
#[test]
fn verification_off_keeps_fletcher_checksums() {
    let mut blocks = sealed_container();
    blocks[FEXT_LEAF][100] ^= 0xFF;
    let mut vol = open_sealed(&blocks);
    vol.set_verify_seal(false);
    let err = vol.read_file("/f").err();
    assert!(matches!(err, Some(ApfsError::InvalidChecksum)), "{err:?}");
}

#[test]
fn a_sealed_volume_without_integrity_metadata_is_corrupt() {
    let mut blocks = sealed_container();
    blocks[3][0x400..0x408].fill(0);
    seal(&mut blocks[3]);
    let err = ApfsVolume::open(disk(&blocks)).err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");
}

#[test]
fn a_corrupt_fext_node_fails_its_checksum() {
    let mut blocks = sealed_container();
    blocks[FEXT_LEAF][100] ^= 0xFF;
    let mut vol = open_sealed(&blocks);

    let err = vol.read_file("/f").err();
    assert!(matches!(err, Some(ApfsError::InvalidChecksum)), "{err:?}");
    let err = vol.open_file("/f").err();
    assert!(matches!(err, Some(ApfsError::InvalidChecksum)), "{err:?}");
}

/// A child pointer at a checksummed object of another kind is refused rather
/// than parsed as part of the tree.
#[test]
fn a_fext_node_of_the_wrong_subtype_is_refused() {
    let mut blocks = sealed_container();
    blocks[FEXT_LEAF][28..32].copy_from_slice(&0x0Bu32.to_le_bytes()); // OMAP
    seal(&mut blocks[FEXT_LEAF]);
    let mut vol = open_sealed(&blocks);
    let err = vol.read_file("/f").err();
    assert!(matches!(err, Some(ApfsError::InvalidBTree(_))), "{err:?}");
}

/// On a sealed volume a chunk the extents do not fully back cannot be
/// verified, so every read fails there, `read_file_to` included (unsealed, it
/// returns the short count). The verified chunk before it is still served.
#[test]
fn a_sealed_file_shorter_than_its_extents_fails_every_read() {
    let mut vol = open_sealed(&sealed_container());

    let err = vol.read_file("/short").err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");

    let mut out = Vec::new();
    let err = vol.read_file_to("/short", &mut out).err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");
    assert_eq!(out, vec![b'A'; 4096]);

    let mut fork = vol.open_file("/short").unwrap();
    let mut out = Vec::new();
    let err = fork.read_to_end(&mut out).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(out, vec![b'A'; 4096]);
}

/// Block 0 is the container superblock, never a fext tree root.
#[test]
fn a_sealed_volume_without_a_fext_tree_is_corrupt() {
    let mut blocks = sealed_container();
    blocks[3][0x408..0x410].fill(0);
    seal(&mut blocks[3]);
    let err = ApfsVolume::open(disk(&blocks)).err();
    assert!(matches!(err, Some(ApfsError::CorruptedData(_))), "{err:?}");
}

/// A fext node without the physical storage bit (here: virtual) is refused,
/// so the check really reads the bit a Mac sets.
#[test]
fn a_virtual_fext_node_is_refused() {
    let mut blocks = sealed_container();
    blocks[FEXT_LEAF][24..28].copy_from_slice(&(OBJ_VIRTUAL | TYPE_BTREE_NODE).to_le_bytes());
    seal(&mut blocks[FEXT_LEAF]);
    let mut vol = open_sealed(&blocks);
    let err = vol.read_file("/f").err();
    assert!(matches!(err, Some(ApfsError::InvalidBTree(_))), "{err:?}");
}

/// The catalog is resolved through the volume OMAP, which is wrong for a
/// physical tree, so one is refused rather than misread.
#[test]
fn a_physical_catalog_tree_is_unsupported() {
    let mut blocks = sealed_container();
    blocks[3][0x74..0x78].copy_from_slice(&(OBJ_PHYSICAL | TYPE_BTREE).to_le_bytes());
    seal(&mut blocks[3]);
    let err = ApfsVolume::open(disk(&blocks)).err();
    assert!(matches!(err, Some(ApfsError::Unsupported(_))), "{err:?}");
}

// ---------------------------------------------------------------------------
// UF_COMPRESSED gating, corrupt-header isolation, and decmpfs stream limits.
// ---------------------------------------------------------------------------

/// Build an unsealed single-volume container holding `records` in its catalog
/// root leaf followed by `data_blocks` starting at block 7.
fn unsealed_container(records: &[(Vec<u8>, Vec<u8>)], data_blocks: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut blocks = vec![
        Vec::new(),
        omap(2),
        omap_tree(&[(vol_oid(0), 3)]),
        apsb(vol_oid(0), &system(), 4),
        omap(5),
        omap_tree(&[(CATALOG_OID, 6)]),
        root_leaf(records),
    ];
    blocks.extend(data_blocks);

    let mut nxsb = object(1, TYPE_NX_SUPERBLOCK);
    put(&mut nxsb, 0x20, &NX_MAGIC.to_le_bytes());
    put(&mut nxsb, 0x24, &(BS as u32).to_le_bytes());
    put(&mut nxsb, 0x28, &(blocks.len() as u64).to_le_bytes());
    put(&mut nxsb, 0xA0, &1u64.to_le_bytes());
    put(&mut nxsb, 0xB4, &1u32.to_le_bytes());
    put(&mut nxsb, 0xB8, &vol_oid(0).to_le_bytes());
    seal(&mut nxsb);
    blocks[0] = nxsb;
    blocks
}

fn decmpfs_type10_header(uncompressed_size: u64) -> Vec<u8> {
    let mut hdr = 0x636D_7066u32.to_le_bytes().to_vec(); // "fpmc"
    hdr.extend(10u32.to_le_bytes());
    hdr.extend(uncompressed_size.to_le_bytes());
    hdr
}

fn padded_block(data: &[u8]) -> Vec<u8> {
    let mut block = vec![0u8; BS];
    block[..data.len()].copy_from_slice(data);
    block
}

/// Without `UF_COMPRESSED`, macOS ignores `com.apple.decmpfs` and reads the
/// data fork as usual; both `com.apple.decmpfs` and `com.apple.ResourceFork`
/// are ordinary user attributes.
#[test]
fn unflagged_file_with_decmpfs_reads_data_fork_and_classifies_as_user() {
    let real_data = b"REAL DATA FORK";
    let decmpfs = decmpfs_type10_header(Z_SIZE);
    let fork = z_fork();
    let records = vec![
        drec(2, "plain", 16),
        inode(16, 16, real_data.len() as u64),
        xattr_stream(16, RSRC, 17, fork.len() as u64),
        xattr_embedded(16, "com.apple.decmpfs", &decmpfs),
        cat_extent(16, 0, BS as u64, 7),
        cat_extent(17, 0, (2 * BS) as u64, 8),
    ];
    let mut fork_blocks = fork;
    fork_blocks.resize(2 * BS, 0);
    let blocks = unsealed_container(
        &records,
        vec![
            padded_block(real_data),
            fork_blocks[..BS].to_vec(),
            fork_blocks[BS..].to_vec(),
        ],
    );
    let mut vol = ApfsVolume::open(disk(&blocks)).unwrap();

    let stat = vol.stat("/plain").unwrap();
    assert!(stat.compression.is_none());
    assert_eq!(stat.size, real_data.len() as u64);

    let listed = vol.list_directory("/").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].size, real_data.len() as u64);

    let walked = vol.walk().unwrap();
    assert_eq!(walked.len(), 1);
    assert_eq!(walked[0].entry.size, real_data.len() as u64);

    assert_eq!(vol.read_file("/plain").unwrap(), real_data);
    let mut out = Vec::new();
    assert_eq!(
        vol.read_file_to("/plain", &mut out).unwrap(),
        real_data.len() as u64
    );
    assert_eq!(out, real_data);
    let mut streamed = Vec::new();
    vol.open_file("/plain")
        .unwrap()
        .read_to_end(&mut streamed)
        .unwrap();
    assert_eq!(streamed, real_data);

    let expected_xattrs = vec![
        apfs::XattrEntry {
            name: RSRC.to_string(),
            kind: XattrKind::User,
        },
        apfs::XattrEntry {
            name: "com.apple.decmpfs".to_string(),
            kind: XattrKind::User,
        },
    ];
    assert_eq!(vol.list_xattrs("/plain").unwrap(), expected_xattrs);
    assert_eq!(vol.list_xattrs_by_oid(16).unwrap(), expected_xattrs);
}

/// A corrupt `com.apple.decmpfs` header on a `UF_COMPRESSED` file degrades to
/// `inode.size()` during `list_directory` and `walk` so healthy siblings stay
/// accessible, while `stat`, `read_file*`, and `open_file` stay strict.
#[test]
fn flagged_file_with_corrupt_decmpfs_is_isolated_in_listings() {
    let mut corrupt = b"XXXX".to_vec();
    corrupt.extend([0u8; 12]);
    let records = vec![
        drec(2, "bad", 16),
        drec(2, "good", 17),
        inode_with_flags(16, 16, 5, apfs::catalog::UF_COMPRESSED),
        xattr_embedded(16, "com.apple.decmpfs", &corrupt),
        cat_extent(16, 0, BS as u64, 7),
        inode(17, 17, 4),
        cat_extent(17, 0, BS as u64, 8),
    ];
    let blocks = unsealed_container(
        &records,
        vec![padded_block(b"HELLO"), padded_block(b"GOOD")],
    );
    let mut vol = ApfsVolume::open(disk(&blocks)).unwrap();

    let listed = vol.list_directory("/").unwrap();
    let summary: Vec<_> = listed
        .iter()
        .map(|e| (e.name_str().unwrap(), e.size))
        .collect();
    assert_eq!(summary, [("bad", 5), ("good", 4)]);

    let walked = vol.walk().unwrap();
    let walk_summary: Vec<_> = walked
        .iter()
        .map(|w| (w.entry.name_str().unwrap(), w.entry.size))
        .collect();
    assert_eq!(walk_summary, [("bad", 5), ("good", 4)]);

    assert_eq!(vol.read_file("/good").unwrap(), b"GOOD");

    assert!(matches!(vol.stat("/bad"), Err(ApfsError::Compression(_))));
    assert!(matches!(
        vol.read_file("/bad"),
        Err(ApfsError::Compression(_))
    ));
    assert!(matches!(
        vol.read_file_to("/bad", &mut Vec::new()),
        Err(ApfsError::Compression(_))
    ));
    assert!(matches!(
        vol.open_file("/bad"),
        Err(ApfsError::Compression(_))
    ));
}

/// A `UF_COMPRESSED` file without a `com.apple.decmpfs` xattr reads its data
/// fork normally.
#[test]
fn flagged_file_without_decmpfs_reads_data_fork() {
    let data = b"PLAIN!";
    let records = vec![
        drec(2, "nodcmp", 16),
        inode_with_flags(16, 16, data.len() as u64, apfs::catalog::UF_COMPRESSED),
        cat_extent(16, 0, BS as u64, 7),
    ];
    let blocks = unsealed_container(&records, vec![padded_block(data)]);
    let mut vol = ApfsVolume::open(disk(&blocks)).unwrap();

    let stat = vol.stat("/nodcmp").unwrap();
    assert!(stat.compression.is_none());
    assert_eq!(stat.size, data.len() as u64);
    assert_eq!(vol.read_file("/nodcmp").unwrap(), data);
    let mut out = Vec::new();
    assert_eq!(
        vol.read_file_to("/nodcmp", &mut out).unwrap(),
        data.len() as u64
    );
    assert_eq!(out, data);
    let mut streamed = Vec::new();
    vol.open_file("/nodcmp")
        .unwrap()
        .read_to_end(&mut streamed)
        .unwrap();
    assert_eq!(streamed, data);
}

/// Directories are never transparently compressed, whether or not
/// `UF_COMPRESSED` is set, and their `com.apple.decmpfs` attribute is `User`.
#[test]
fn directory_with_decmpfs_is_not_treated_as_compressed() {
    let decmpfs = decmpfs_type10_header(Z_SIZE);
    let records = vec![
        drec_typed(2, "d_flag", 16, 4), // DT_DIR
        drec_typed(2, "d_plain", 17, 4),
        dir_inode_with_flags(16, apfs::catalog::UF_COMPRESSED),
        xattr_embedded(16, "com.apple.decmpfs", &decmpfs),
        dir_inode_with_flags(17, 0),
        xattr_embedded(17, "com.apple.decmpfs", &decmpfs),
    ];
    let blocks = unsealed_container(&records, vec![]);
    let mut vol = ApfsVolume::open(disk(&blocks)).unwrap();

    for (path, oid) in [("/d_flag", 16), ("/d_plain", 17)] {
        let stat = vol.stat(path).unwrap();
        assert_eq!(stat.kind, EntryKind::Directory);
        assert!(stat.compression.is_none());
        let expected = vec![apfs::XattrEntry {
            name: "com.apple.decmpfs".to_string(),
            kind: XattrKind::User,
        }];
        assert_eq!(vol.list_xattrs(path).unwrap(), expected);
        assert_eq!(vol.list_xattrs_by_oid(oid).unwrap(), expected);
    }
    assert_eq!(vol.list_directory("/").unwrap().len(), 2);
}

/// An oversize data-stream `com.apple.decmpfs` attribute is rejected before
/// reading on every path; a valid data-stream attribute reads only its 16-byte
/// header during `list_directory`, `stat`, and `open_file`.
#[test]
fn data_stream_decmpfs_respects_cap_and_reads_header_only_when_sizing() {
    let oversize_records = vec![
        drec(2, "big", 16),
        inode_with_flags(16, 16, 0, apfs::catalog::UF_COMPRESSED),
        xattr_stream(16, "com.apple.decmpfs", 17, MAX_DECMPFS_XATTR_BYTES + 1),
    ];
    let oversize_blocks = unsealed_container(&oversize_records, vec![]);
    let mut vol = ApfsVolume::open(disk(&oversize_blocks)).unwrap();

    assert!(matches!(
        vol.list_directory("/"),
        Err(ApfsError::CorruptedData(_))
    ));
    assert!(matches!(vol.walk(), Err(ApfsError::CorruptedData(_))));
    assert!(matches!(vol.stat("/big"), Err(ApfsError::CorruptedData(_))));
    assert!(matches!(
        vol.read_file("/big"),
        Err(ApfsError::CorruptedData(_))
    ));
    assert!(matches!(
        vol.read_file_to("/big", &mut Vec::new()),
        Err(ApfsError::CorruptedData(_))
    ));
    assert!(matches!(
        vol.open_file("/big"),
        Err(ApfsError::CorruptedData(_))
    ));

    // Stream declares 32 bytes while its extent holds only the 16-byte header.
    // Header-only callers (`list_directory`, `walk`, `stat`, `open_file`)
    // succeed (or report `Unsupported` for `open_file`), while full reads fail
    // because the stream's full 32 bytes are not backed.
    let header = decmpfs_type10_header(Z_SIZE);
    let stream_records = vec![
        drec(2, "stream", 16),
        inode_with_flags(16, 16, 0, apfs::catalog::UF_COMPRESSED),
        xattr_stream(16, "com.apple.decmpfs", 17, 32),
        cat_extent(17, 0, 16, 7),
    ];
    let stream_blocks = unsealed_container(&stream_records, vec![padded_block(&header)]);
    let mut vol = ApfsVolume::open(disk(&stream_blocks)).unwrap();

    let listed = vol.list_directory("/").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].size, Z_SIZE);
    assert_eq!(vol.walk().unwrap()[0].entry.size, Z_SIZE);

    let stat = vol.stat("/stream").unwrap();
    assert_eq!(stat.size, Z_SIZE);
    assert_eq!(
        stat.compression
            .map(|h| (h.compression_type, h.uncompressed_size)),
        Some((10, Z_SIZE))
    );
    assert!(matches!(
        vol.open_file("/stream"),
        Err(ApfsError::Unsupported(_))
    ));
    assert!(matches!(
        vol.read_file("/stream"),
        Err(ApfsError::CorruptedData(_))
    ));
    assert!(matches!(
        vol.read_file_to("/stream", &mut Vec::new()),
        Err(ApfsError::CorruptedData(_))
    ));
}
