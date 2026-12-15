use byteorder::{LittleEndian, ReadBytesExt};
use std::io::{Cursor, Read, Seek, SeekFrom};

use crate::error::{ApfsError, Result};
use crate::fletcher;
use crate::object::{OBJECT_TYPE_NX_SUPERBLOCK, ObjectHeader};

/// NX_MAGIC = "NXSB" as little-endian u32
pub const NX_MAGIC: u32 = 0x4253584E;

/// Smallest container block size the APFS spec allows (`NX_MINIMUM_BLOCK_SIZE`).
pub const NX_MINIMUM_BLOCK_SIZE: u32 = 4096;
/// Largest container block size the APFS spec allows (`NX_MAXIMUM_BLOCK_SIZE`).
pub const NX_MAXIMUM_BLOCK_SIZE: u32 = 65536;

/// APSB_MAGIC = "APSB" as little-endian u32
pub const APSB_MAGIC: u32 = 0x42535041;

/// Maximum number of volume OIDs in a container
pub const NX_MAX_FILE_SYSTEMS: usize = 100;

/// Container superblock (NXSB) — the root structure of an APFS container.
#[derive(Debug, Clone)]
pub struct NxSuperblock {
    pub header: ObjectHeader,
    pub magic: u32,
    pub block_size: u32,
    pub block_count: u64,
    pub features: u64,
    pub readonly_compatible_features: u64,
    pub incompatible_features: u64,
    pub uuid: [u8; 16],
    pub next_oid: u64,
    pub next_xid: u64,
    pub xp_desc_blocks: u32,
    pub xp_data_blocks: u32,
    pub xp_desc_base: u64, // paddr_t — physical block of checkpoint descriptor area
    pub xp_data_base: u64,
    pub xp_desc_next: u32,
    pub xp_data_next: u32,
    pub xp_desc_index: u32,
    pub xp_desc_len: u32,
    pub xp_data_index: u32,
    pub xp_data_len: u32,
    pub spaceman_oid: u64,
    pub omap_oid: u64, // Physical block of container object map
    pub reaper_oid: u64,
    pub max_file_systems: u32,
    pub fs_oids: Vec<u64>, // Volume superblock OIDs (virtual)
}

impl NxSuperblock {
    /// Parse the container superblock from a raw block.
    pub fn parse(block: &[u8]) -> Result<Self> {
        let header = ObjectHeader::parse(block)?;
        let mut cursor = Cursor::new(block);
        cursor.set_position(ObjectHeader::SIZE as u64);

        let magic = cursor.read_u32::<LittleEndian>()?;
        if magic != NX_MAGIC {
            return Err(ApfsError::InvalidMagic(magic));
        }

        let block_size = cursor.read_u32::<LittleEndian>()?;
        // block_size sizes every block buffer the reader allocates
        // (`vec![0u8; block_size]` in object/extents/superblock), so an
        // unchecked value read from a crafted container is an allocation DoS: a
        // valid 4 KiB checksum plus block_size = 0xFFFF_FFFF asks for a 4 GiB
        // buffer. The spec allows a power of two from NX_MINIMUM_BLOCK_SIZE to
        // NX_MAXIMUM_BLOCK_SIZE (4096 in practice), so reject anything else
        // before it reaches an allocation.
        if !block_size.is_power_of_two()
            || !(NX_MINIMUM_BLOCK_SIZE..=NX_MAXIMUM_BLOCK_SIZE).contains(&block_size)
        {
            return Err(ApfsError::CorruptedData(format!(
                "container block size {block_size} is outside the APFS range \
                 ({NX_MINIMUM_BLOCK_SIZE}..={NX_MAXIMUM_BLOCK_SIZE}, a power of two)"
            )));
        }
        let block_count = cursor.read_u64::<LittleEndian>()?;
        let features = cursor.read_u64::<LittleEndian>()?;
        let readonly_compatible_features = cursor.read_u64::<LittleEndian>()?;
        let incompatible_features = cursor.read_u64::<LittleEndian>()?;

        let mut uuid = [0u8; 16];
        std::io::Read::read_exact(&mut cursor, &mut uuid)?;

        let next_oid = cursor.read_u64::<LittleEndian>()?;
        let next_xid = cursor.read_u64::<LittleEndian>()?;

        let xp_desc_blocks = cursor.read_u32::<LittleEndian>()?;
        let xp_data_blocks = cursor.read_u32::<LittleEndian>()?;
        let xp_desc_base = cursor.read_u64::<LittleEndian>()?;
        let xp_data_base = cursor.read_u64::<LittleEndian>()?;
        let xp_desc_next = cursor.read_u32::<LittleEndian>()?;
        let xp_data_next = cursor.read_u32::<LittleEndian>()?;
        let xp_desc_index = cursor.read_u32::<LittleEndian>()?;
        let xp_desc_len = cursor.read_u32::<LittleEndian>()?;
        let xp_data_index = cursor.read_u32::<LittleEndian>()?;
        let xp_data_len = cursor.read_u32::<LittleEndian>()?;

        let spaceman_oid = cursor.read_u64::<LittleEndian>()?;
        let omap_oid = cursor.read_u64::<LittleEndian>()?;
        let reaper_oid = cursor.read_u64::<LittleEndian>()?;

        let _test_type = cursor.read_u32::<LittleEndian>()?; // nx_test_type
        let max_file_systems = cursor.read_u32::<LittleEndian>()?;

        // The on-disk `nx_fs_oid` array is fixed at NX_MAX_FILE_SYSTEMS
        // slots, so a larger claim cannot hide a volume: the bytes after the
        // array are `nx_counters`, not more slots.
        // PROVISIONAL(anomaly-channel): a claim above the spec maximum is
        // clamped without a report, so the caller never learns the superblock
        // is out of spec. Blast radius is this one field; report it once there
        // is somewhere to report to.
        let fs_count = std::cmp::min(max_file_systems as usize, NX_MAX_FILE_SYSTEMS);
        let mut fs_oids = Vec::with_capacity(fs_count);
        for _ in 0..fs_count {
            fs_oids.push(cursor.read_u64::<LittleEndian>()?);
        }

        Ok(NxSuperblock {
            header,
            magic,
            block_size,
            block_count,
            features,
            readonly_compatible_features,
            incompatible_features,
            uuid,
            next_oid,
            next_xid,
            xp_desc_blocks,
            xp_data_blocks,
            xp_desc_base,
            xp_data_base,
            xp_desc_next,
            xp_data_next,
            xp_desc_index,
            xp_desc_len,
            xp_data_index,
            xp_data_len,
            spaceman_oid,
            omap_oid,
            reaper_oid,
            max_file_systems,
            fs_oids,
        })
    }
}

/// `apfs_fs_flags` bit set when a volume is not encrypted
/// (`APFS_FS_UNENCRYPTED`).
pub const APFS_FS_UNENCRYPTED: u64 = 0x1;

/// `apfs_incompatible_features` bit of a sealed volume
/// (`APFS_INCOMPAT_SEALED_VOLUME`). Its file extents live in the physical
/// fext tree at `apfs_fext_tree_oid`, not in the catalog.
pub const APFS_INCOMPAT_SEALED_VOLUME: u64 = 0x20;

/// Byte offset of `apfs_role` (a little-endian u16) in a volume superblock.
const APFS_ROLE_OFFSET: usize = 0x3C4;
/// Byte offset of `apfs_volume_group_id` (16 bytes).
const APFS_VOLUME_GROUP_ID_OFFSET: usize = 0x3F0;
/// Byte offset of `apfs_integrity_meta_oid` (u64); linux-apfs-rw
/// `apfs_raw.h` marks it `/*400*/`.
const APFS_INTEGRITY_META_OID_OFFSET: usize = 0x400;
/// Byte offset of `apfs_fext_tree_oid` (u64).
const APFS_FEXT_TREE_OID_OFFSET: usize = 0x408;

/// `N` bytes of a volume superblock at `offset`.
fn field<const N: usize>(block: &[u8], offset: usize, name: &str) -> Result<[u8; N]> {
    block
        .get(offset..offset + N)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| {
            ApfsError::CorruptedData(format!(
                "volume superblock too short for {name}: {} bytes",
                block.len()
            ))
        })
}

/// The raw `apfs_volume_group_id` of a volume superblock block. All zeros for
/// a volume in no group.
pub(crate) fn volume_group_id(block: &[u8]) -> Result<[u8; 16]> {
    field(block, APFS_VOLUME_GROUP_ID_OFFSET, "apfs_volume_group_id")
}

/// The `apfs_fext_tree_oid` of a volume superblock block: the physical block
/// of the fext tree root. Meaningful only for a sealed volume.
pub(crate) fn fext_tree(block: &[u8]) -> Result<u64> {
    field(block, APFS_FEXT_TREE_OID_OFFSET, "apfs_fext_tree_oid").map(u64::from_le_bytes)
}

/// The `apfs_integrity_meta_oid` of a volume superblock block: "The virtual
/// object identifier of the integrity metadata object" (Apple File System
/// Reference, 2020-06-22, `apfs_superblock_t`). Meaningful only for a sealed
/// volume.
pub(crate) fn integrity_meta_oid(block: &[u8]) -> Result<u64> {
    field(
        block,
        APFS_INTEGRITY_META_OID_OFFSET,
        "apfs_integrity_meta_oid",
    )
    .map(u64::from_le_bytes)
}

// Volume roles (`apfs_role`), as in the Apple File System Reference and
// linux-apfs-rw `apfs_raw.h`. A volume with no role, which includes any
// formatted before roles existed, reads as `APFS_VOL_ROLE_NONE`.
const APFS_VOLUME_ENUM_SHIFT: u16 = 6;
/// No role.
pub const APFS_VOL_ROLE_NONE: u16 = 0x0000;
/// The root of the operating system.
pub const APFS_VOL_ROLE_SYSTEM: u16 = 0x0001;
/// Users' home directories.
pub const APFS_VOL_ROLE_USER: u16 = 0x0002;
/// A recovery system.
pub const APFS_VOL_ROLE_RECOVERY: u16 = 0x0004;
/// Swap space for virtual memory.
pub const APFS_VOL_ROLE_VM: u16 = 0x0008;
/// Files needed to boot from an encrypted volume.
pub const APFS_VOL_ROLE_PREBOOT: u16 = 0x0010;
/// Used by the OS installer.
pub const APFS_VOL_ROLE_INSTALLER: u16 = 0x0020;
/// Mutable data: the Data half of a system/data volume group.
pub const APFS_VOL_ROLE_DATA: u16 = 1 << APFS_VOLUME_ENUM_SHIFT;
/// Used by the radio firmware.
pub const APFS_VOL_ROLE_BASEBAND: u16 = 2 << APFS_VOLUME_ENUM_SHIFT;
/// Used by the software update mechanism.
pub const APFS_VOL_ROLE_UPDATE: u16 = 3 << APFS_VOLUME_ENUM_SHIFT;
/// Manages OS access to secure user data.
pub const APFS_VOL_ROLE_XART: u16 = 4 << APFS_VOLUME_ENUM_SHIFT;
/// Used for firmware data.
pub const APFS_VOL_ROLE_HARDWARE: u16 = 5 << APFS_VOLUME_ENUM_SHIFT;
/// Used by Time Machine.
pub const APFS_VOL_ROLE_BACKUP: u16 = 6 << APFS_VOLUME_ENUM_SHIFT;
/// Used for enterprise-managed data.
pub const APFS_VOL_ROLE_ENTERPRISE: u16 = 9 << APFS_VOLUME_ENUM_SHIFT;
/// Used for the pre-login environment.
pub const APFS_VOL_ROLE_PRELOGIN: u16 = 11 << APFS_VOLUME_ENUM_SHIFT;

/// The raw `apfs_role` of a volume superblock block, as stored.
///
/// Read separately from [`ApfsSuperblock::parse`] because that struct's fields
/// are public, so adding one would break callers that construct it.
pub(crate) fn volume_role(block: &[u8]) -> Result<u16> {
    field(block, APFS_ROLE_OFFSET, "apfs_role").map(u16::from_le_bytes)
}

/// Volume superblock (APSB) — one per filesystem within a container.
#[derive(Debug, Clone)]
pub struct ApfsSuperblock {
    pub header: ObjectHeader,
    pub magic: u32,
    pub fs_index: u32,
    pub features: u64,
    pub readonly_compatible_features: u64,
    pub incompatible_features: u64,
    pub unmount_time: u64,
    pub fs_reserve_block_count: u64,
    pub fs_quota_block_count: u64,
    pub fs_alloc_count: u64,
    // Wrapped meta crypto state (68 bytes) — skip for read-only
    pub root_tree_type: u32,
    pub extentref_tree_type: u32,
    pub snap_meta_tree_type: u32,
    pub omap_oid: u64,      // Physical block of volume object map
    pub root_tree_oid: u64, // Virtual OID of the catalog (fs root) B-tree
    pub extentref_tree_oid: u64,
    pub snap_meta_tree_oid: u64,
    pub revert_to_xid: u64,
    pub revert_to_sblock_oid: u64,
    pub next_obj_id: u64,
    pub num_files: u64,
    pub num_directories: u64,
    pub num_symlinks: u64,
    pub num_other_fsobjects: u64,
    pub num_snapshots: u64,
    pub total_blocks_alloced: u64,
    pub total_blocks_freed: u64,
    pub uuid: [u8; 16],
    pub last_mod_time: u64,
    pub fs_flags: u64,
    pub volume_name: String,
}

impl ApfsSuperblock {
    /// Parse volume superblock from a raw block.
    pub fn parse(block: &[u8]) -> Result<Self> {
        let header = ObjectHeader::parse(block)?;
        let mut cursor = Cursor::new(block);
        cursor.set_position(ObjectHeader::SIZE as u64);

        let magic = cursor.read_u32::<LittleEndian>()?;
        if magic != APSB_MAGIC {
            return Err(ApfsError::InvalidMagic(magic));
        }

        let fs_index = cursor.read_u32::<LittleEndian>()?;
        let features = cursor.read_u64::<LittleEndian>()?;
        let readonly_compatible_features = cursor.read_u64::<LittleEndian>()?;
        let incompatible_features = cursor.read_u64::<LittleEndian>()?;
        let unmount_time = cursor.read_u64::<LittleEndian>()?;
        let fs_reserve_block_count = cursor.read_u64::<LittleEndian>()?;
        let fs_quota_block_count = cursor.read_u64::<LittleEndian>()?;
        let fs_alloc_count = cursor.read_u64::<LittleEndian>()?;

        // Skip wrapped_meta_crypto_state_t (20 bytes):
        // { major_version: u16, minor_version: u16, cpflags: u32, persistent_class: u32,
        //   key_os_version: u32, key_revision: u16, unused: u16 } = 20 bytes
        // We're at APSB + 0x40, need to reach APSB + 0x54 (root_tree_type)
        let mut _skip = [0u8; 20];
        std::io::Read::read_exact(&mut cursor, &mut _skip)?;

        let root_tree_type = cursor.read_u32::<LittleEndian>()?;
        let extentref_tree_type = cursor.read_u32::<LittleEndian>()?;
        let snap_meta_tree_type = cursor.read_u32::<LittleEndian>()?;

        let omap_oid = cursor.read_u64::<LittleEndian>()?;
        let root_tree_oid = cursor.read_u64::<LittleEndian>()?;
        let extentref_tree_oid = cursor.read_u64::<LittleEndian>()?;
        let snap_meta_tree_oid = cursor.read_u64::<LittleEndian>()?;

        let revert_to_xid = cursor.read_u64::<LittleEndian>()?;
        let revert_to_sblock_oid = cursor.read_u64::<LittleEndian>()?;

        let next_obj_id = cursor.read_u64::<LittleEndian>()?;
        let num_files = cursor.read_u64::<LittleEndian>()?;
        let num_directories = cursor.read_u64::<LittleEndian>()?;
        let num_symlinks = cursor.read_u64::<LittleEndian>()?;
        let num_other_fsobjects = cursor.read_u64::<LittleEndian>()?;
        let num_snapshots = cursor.read_u64::<LittleEndian>()?;
        let total_blocks_alloced = cursor.read_u64::<LittleEndian>()?;
        let total_blocks_freed = cursor.read_u64::<LittleEndian>()?;

        let mut uuid = [0u8; 16];
        std::io::Read::read_exact(&mut cursor, &mut uuid)?;

        let last_mod_time = cursor.read_u64::<LittleEndian>()?;
        let fs_flags = cursor.read_u64::<LittleEndian>()?;

        // formatted_by (apfs_modified_by_t: 32-byte name + 8-byte timestamp + 8-byte last_xid)
        let mut _formatted_by = [0u8; 48];
        std::io::Read::read_exact(&mut cursor, &mut _formatted_by)?;

        // modified_by array: 8 entries of apfs_modified_by_t (48 bytes each) = 384 bytes
        let mut _modified_by = [0u8; 48];
        for _ in 0..8 {
            std::io::Read::read_exact(&mut cursor, &mut _modified_by)?;
        }

        // volume_name: null-terminated UTF-8, up to 256 bytes
        let mut name_buf = [0u8; 256];
        std::io::Read::read_exact(&mut cursor, &mut name_buf)?;
        let volume_name = {
            let nul_pos = name_buf.iter().position(|&b| b == 0).unwrap_or(256);
            String::from_utf8_lossy(&name_buf[..nul_pos]).to_string()
        };

        Ok(ApfsSuperblock {
            header,
            magic,
            fs_index,
            features,
            readonly_compatible_features,
            incompatible_features,
            unmount_time,
            fs_reserve_block_count,
            fs_quota_block_count,
            fs_alloc_count,
            root_tree_type,
            extentref_tree_type,
            snap_meta_tree_type,
            omap_oid,
            root_tree_oid,
            extentref_tree_oid,
            snap_meta_tree_oid,
            revert_to_xid,
            revert_to_sblock_oid,
            next_obj_id,
            num_files,
            num_directories,
            num_symlinks,
            num_other_fsobjects,
            num_snapshots,
            total_blocks_alloced,
            total_blocks_freed,
            uuid,
            last_mod_time,
            fs_flags,
            volume_name,
        })
    }
}

/// Highest bit of `nx_xp_desc_blocks`. Per the Apple File System Reference,
/// when it is set the checkpoint descriptor area is not contiguous and
/// `nx_xp_desc_base` holds the physical OID of a B-tree mapping the area's
/// fragments, not the address of its first block. The bit is not part of the
/// count.
pub const XP_DESC_NONCONTIGUOUS: u32 = 0x8000_0000;

/// Scan the checkpoint descriptor area for the latest valid NX superblock.
///
/// For a contiguous area, the `xp_desc_blocks` blocks from `xp_desc_base` are
/// scanned for NX superblocks and the one with the highest transaction ID wins.
/// The count is capped by the container's `block_count`, and the scan stops at
/// the first block past the end of the image: the area is one contiguous run,
/// so every later block lies past the end too. A block inside the image that
/// fails its checksum or does not parse is skipped, not treated as the end.
///
/// A non-contiguous area is not scanned: its address tree is not read, so the
/// block-zero superblock is used, as it is when no newer one is found.
pub fn find_latest_nxsb<R: Read + Seek>(
    reader: &mut R,
    nxsb: &NxSuperblock,
) -> Result<NxSuperblock> {
    if nxsb.xp_desc_blocks & XP_DESC_NONCONTIGUOUS != 0 {
        return Ok(nxsb.clone());
    }

    let block_size = u64::from(nxsb.block_size);
    let base = nxsb.xp_desc_base;
    let count = u64::from(nxsb.xp_desc_blocks).min(nxsb.block_count);
    // A run that would end past the address space cannot be scanned in full;
    // the blocks it starts with are already far past any real image.
    let Some(end) = base.checked_add(count) else {
        return Ok(nxsb.clone());
    };
    let image_len = reader.seek(SeekFrom::End(0))?;

    let mut best: Option<NxSuperblock> = None;
    let mut best_xid: u64 = 0;
    let mut block = vec![0u8; nxsb.block_size as usize];

    for block_num in base..end {
        let Some(offset) = block_num.checked_mul(block_size) else {
            break;
        };
        if offset.checked_add(block_size).is_none_or(|e| e > image_len) {
            break;
        }

        reader.seek(SeekFrom::Start(offset))?;
        match reader.read_exact(&mut block) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => continue,
        }

        if !fletcher::verify_object(&block) {
            continue;
        }

        let header = match ObjectHeader::parse(&block) {
            Ok(h) => h,
            Err(_) => continue,
        };

        if header.object_type() != OBJECT_TYPE_NX_SUPERBLOCK {
            continue;
        }

        let candidate = match NxSuperblock::parse(&block) {
            Ok(sb) => sb,
            Err(_) => continue,
        };

        if candidate.magic != NX_MAGIC {
            continue;
        }

        if candidate.header.xid > best_xid {
            best_xid = candidate.header.xid;
            best = Some(candidate);
        }
    }

    // If we found a newer one in the checkpoint area, use it.
    // Otherwise fall back to the block-0 superblock.
    match best {
        Some(sb) if sb.header.xid > nxsb.header.xid => Ok(sb),
        _ => Ok(nxsb.clone()),
    }
}

/// Read and parse the container superblock from block 0.
pub fn read_nxsb<R: Read + Seek>(reader: &mut R) -> Result<NxSuperblock> {
    reader.seek(SeekFrom::Start(0))?;

    // First read with a default block size of 4096 to get the actual block size
    let mut block = vec![0u8; 4096];
    reader.read_exact(&mut block)?;

    if !fletcher::verify_object(&block) {
        return Err(ApfsError::InvalidChecksum);
    }

    let nxsb = NxSuperblock::parse(&block)?;

    // If the actual block size differs, re-read with the correct size
    if nxsb.block_size != 4096 {
        reader.seek(SeekFrom::Start(0))?;
        let mut block = vec![0u8; nxsb.block_size as usize];
        reader.read_exact(&mut block)?;

        if !fletcher::verify_object(&block) {
            return Err(ApfsError::InvalidChecksum);
        }

        return NxSuperblock::parse(&block);
    }

    Ok(nxsb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_nxsb_invalid_magic() {
        // Build a block that has wrong NXSB magic at offset 32
        let mut block = vec![0u8; 4096];
        // ObjectHeader: checksum [0..8], oid [8..16], xid [16..24], type [24..28], subtype [28..32]
        block[24..28].copy_from_slice(&0x01u32.to_le_bytes()); // type = NX_SUPERBLOCK
        // Wrong magic at offset 32
        block[32..36].copy_from_slice(&0xDEADBEEFu32.to_le_bytes());

        let result = NxSuperblock::parse(&block);
        assert!(matches!(result, Err(ApfsError::InvalidMagic(0xDEADBEEF))));
    }

    /// A block size field read from a crafted container must be rejected before
    /// it sizes a `vec![0u8; block_size]` allocation (a 4 GiB alloc otherwise).
    #[test]
    fn test_nxsb_rejects_implausible_block_size() {
        let mut block = vec![0u8; 4096];
        block[24..28].copy_from_slice(&0x01u32.to_le_bytes()); // type = NX_SUPERBLOCK
        block[32..36].copy_from_slice(&NX_MAGIC.to_le_bytes());
        // block_size (offset 36) = u32::MAX — valid magic, implausible size.
        block[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
        let result = NxSuperblock::parse(&block);
        assert!(
            matches!(result, Err(ApfsError::CorruptedData(_))),
            "{result:?}"
        );
    }

    const BS: usize = 4096;

    /// A checksummed container superblock with the given checkpoint fields.
    fn nxsb_block(xid: u64, desc_blocks: u32, desc_base: u64, block_count: u64) -> Vec<u8> {
        let mut block = vec![0u8; BS];
        block[8..16].copy_from_slice(&1u64.to_le_bytes());
        block[16..24].copy_from_slice(&xid.to_le_bytes());
        block[24..28].copy_from_slice(&OBJECT_TYPE_NX_SUPERBLOCK.to_le_bytes());
        block[32..36].copy_from_slice(&NX_MAGIC.to_le_bytes());
        block[36..40].copy_from_slice(&(BS as u32).to_le_bytes());
        block[40..48].copy_from_slice(&block_count.to_le_bytes());
        block[104..108].copy_from_slice(&desc_blocks.to_le_bytes());
        block[112..120].copy_from_slice(&desc_base.to_le_bytes());
        let checksum = fletcher::fletcher64(&block[8..]);
        block[..8].copy_from_slice(&checksum.to_le_bytes());
        block
    }

    /// Resolve the latest superblock of an image made of `blocks`, whose
    /// block 0 is the superblock the scan starts from.
    fn latest_xid(blocks: &[Vec<u8>]) -> u64 {
        let mut reader = std::io::Cursor::new(blocks.concat());
        let nxsb = NxSuperblock::parse(&blocks[0]).unwrap();
        find_latest_nxsb(&mut reader, &nxsb).unwrap().header.xid
    }

    #[test]
    fn finds_the_latest_superblock_in_a_contiguous_area() {
        let blocks = [
            nxsb_block(5, 3, 1, 4),
            nxsb_block(6, 3, 1, 4),
            nxsb_block(8, 3, 1, 4),
            nxsb_block(7, 3, 1, 4),
        ];
        assert_eq!(latest_xid(&blocks), 8);
    }

    /// A block inside the image that fails its checksum is skipped; the scan
    /// goes on to the blocks after it.
    #[test]
    fn a_corrupt_block_inside_the_area_is_skipped() {
        let blocks = [
            nxsb_block(5, 3, 1, 4),
            vec![0xA5; BS],
            nxsb_block(8, 3, 1, 4),
            nxsb_block(7, 3, 1, 4),
        ];
        assert_eq!(latest_xid(&blocks), 8);
    }

    /// The count is a u32 from disk. A huge one used to drive up to 2^31 reads
    /// past the end of a two-block image; the scan now stops at the end.
    #[test]
    fn a_huge_count_stops_at_the_end_of_the_image() {
        let blocks = [
            nxsb_block(5, 0x7FFF_FFFF, 1, u64::MAX),
            nxsb_block(6, 0, 0, 0),
        ];
        assert_eq!(latest_xid(&blocks), 6);
    }

    /// With the top bit set, `xp_desc_base` names an address tree, not the
    /// area's first block, so the blocks after it are not superblocks to scan.
    #[test]
    fn a_non_contiguous_area_is_not_scanned_linearly() {
        let blocks = [nxsb_block(5, 0x8000_0001, 1, 2), nxsb_block(9, 0, 0, 0)];
        assert_eq!(latest_xid(&blocks), 5);
    }

    /// The area cannot extend past the container, so the count is capped by
    /// the container's block count.
    #[test]
    fn the_count_is_capped_by_the_container_size() {
        let blocks = [
            nxsb_block(5, 10, 1, 2),
            nxsb_block(6, 0, 0, 0),
            nxsb_block(6, 0, 0, 0),
            nxsb_block(9, 0, 0, 0),
        ];
        assert_eq!(latest_xid(&blocks), 6);
    }

    #[test]
    fn an_area_past_the_address_space_falls_back_to_block_zero() {
        let blocks = [nxsb_block(5, 8, u64::MAX - 1, u64::MAX)];
        assert_eq!(latest_xid(&blocks), 5);
    }

    fn nxsb_with_block_size(block_size: u32) -> Vec<u8> {
        let mut block = vec![0u8; 4096];
        block[24..28].copy_from_slice(&0x01u32.to_le_bytes());
        block[32..36].copy_from_slice(&NX_MAGIC.to_le_bytes());
        block[36..40].copy_from_slice(&block_size.to_le_bytes());
        block
    }

    /// Powers of two below the spec minimum are refused, though no allocation
    /// they size would be large.
    #[test]
    fn test_nxsb_rejects_block_size_below_spec_minimum() {
        for block_size in [512u32, 1024, 2048] {
            let result = NxSuperblock::parse(&nxsb_with_block_size(block_size));
            assert!(
                matches!(result, Err(ApfsError::CorruptedData(_))),
                "{block_size}: {result:?}"
            );
        }
    }

    /// Every power of two the spec allows is accepted.
    #[test]
    fn test_nxsb_accepts_spec_block_sizes() {
        for block_size in [4096u32, 8192, 16384, 32768, 65536] {
            let result = NxSuperblock::parse(&nxsb_with_block_size(block_size));
            assert!(result.is_ok(), "{block_size}: {result:?}");
        }
    }

    /// A non-power-of-two block size is equally rejected.
    #[test]
    fn test_nxsb_rejects_non_power_of_two_block_size() {
        let mut block = vec![0u8; 4096];
        block[24..28].copy_from_slice(&0x01u32.to_le_bytes());
        block[32..36].copy_from_slice(&NX_MAGIC.to_le_bytes());
        block[36..40].copy_from_slice(&5000u32.to_le_bytes());
        let result = NxSuperblock::parse(&block);
        assert!(
            matches!(result, Err(ApfsError::CorruptedData(_))),
            "{result:?}"
        );
    }
}
