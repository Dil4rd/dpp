//! Synthetic multi-volume containers, driven through the public API only.
//!
//! Each image is built block by block: a container superblock, the container
//! object map, and per volume a superblock, a volume object map and an empty
//! catalog root. That is everything [`ApfsVolume::volumes`] and
//! [`ApfsVolume::open_volume`] read.

use apfs::fletcher::fletcher64;
use apfs::superblock::{
    APFS_FS_UNENCRYPTED, APFS_VOL_ROLE_DATA, APFS_VOL_ROLE_SYSTEM, APSB_MAGIC, NX_MAGIC,
};
use apfs::{ApfsError, ApfsVolume, VolumeDetails};
use std::io::Cursor;

const BS: usize = 4096;
const OBJ_VIRTUAL: u32 = 0x8000_0000;
const TYPE_NX_SUPERBLOCK: u32 = 0x01;
const TYPE_BTREE: u32 = 0x02;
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
}

fn apsb(oid: u64, vol: &Vol, omap_block: u64) -> Vec<u8> {
    let mut block = object(oid, OBJ_VIRTUAL | TYPE_FS);
    put(&mut block, 0x20, &APSB_MAGIC.to_le_bytes());
    put(&mut block, 0x80, &omap_block.to_le_bytes());
    put(&mut block, 0x88, &CATALOG_OID.to_le_bytes());
    put(&mut block, 0x108, &vol.fs_flags.to_le_bytes());
    put(&mut block, 0x2C0, vol.name.as_bytes());
    put(&mut block, 0x3C4, &vol.role.to_le_bytes());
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
    }
}

fn data() -> Vol {
    Vol {
        name: "Macintosh HD - Data",
        role: APFS_VOL_ROLE_DATA,
        fs_flags: 0,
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
        .map(|e| (e.index, e.oid, e.details.as_ref().unwrap().clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                0,
                vol_oid(0),
                VolumeDetails {
                    name: "Macintosh HD".into(),
                    role: APFS_VOL_ROLE_SYSTEM,
                    encrypted: false,
                }
            ),
            (
                2,
                vol_oid(2),
                VolumeDetails {
                    name: "Macintosh HD - Data".into(),
                    role: APFS_VOL_ROLE_DATA,
                    encrypted: true,
                }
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
