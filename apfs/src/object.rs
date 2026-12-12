use byteorder::{LittleEndian, ReadBytesExt};
use std::io::{Cursor, Read, Seek, SeekFrom};

use crate::error::{ApfsError, Result};
use crate::fletcher;

// Object type constants (lower 16 bits of type_and_flags)
pub const OBJECT_TYPE_NX_SUPERBLOCK: u32 = 0x01;
pub const OBJECT_TYPE_BTREE: u32 = 0x02;
pub const OBJECT_TYPE_BTREE_NODE: u32 = 0x03;
pub const OBJECT_TYPE_SPACEMAN: u32 = 0x05;
pub const OBJECT_TYPE_OMAP: u32 = 0x0B;
pub const OBJECT_TYPE_CHECKPOINT_MAP: u32 = 0x0C;
pub const OBJECT_TYPE_FS: u32 = 0x0D;
pub const OBJECT_TYPE_FEXT_TREE: u32 = 0x1F;

// Storage type flags (top two bits of type_and_flags), as in the Apple File
// System Reference and linux-apfs-rw `apfs_raw.h`: `APFS_OBJ_VIRTUAL
// 0x00000000`, `APFS_OBJ_EPHEMERAL 0x80000000`, `APFS_OBJ_PHYSICAL
// 0x40000000`. tests/appfs.raw agrees: its volume OMAP is 0x4000000b and the
// catalog's root_tree_type is 0x2.
pub const OBJ_VIRTUAL: u32 = 0x00000000;
pub const OBJ_EPHEMERAL: u32 = 0x80000000;
pub const OBJ_PHYSICAL: u32 = 0x40000000;
pub const OBJ_STORAGE_TYPE_MASK: u32 = 0xC0000000;
pub const OBJECT_TYPE_MASK: u32 = 0x0000FFFF;

/// 32-byte header present on every APFS on-disk object. All fields are little-endian.
#[derive(Debug, Clone)]
pub struct ObjectHeader {
    pub checksum: u64,       // 0x00
    pub oid: u64,            // 0x08
    pub xid: u64,            // 0x10
    pub type_and_flags: u32, // 0x18
    pub subtype: u32,        // 0x1C
}

impl ObjectHeader {
    /// Size of the on-disk header in bytes
    pub const SIZE: usize = 32;

    /// Parse an object header from the first 32 bytes of a block
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::SIZE {
            return Err(ApfsError::CorruptedData(format!(
                "object header too short: {} bytes",
                data.len()
            )));
        }

        let mut cursor = Cursor::new(data);
        Ok(ObjectHeader {
            checksum: cursor.read_u64::<LittleEndian>()?,
            oid: cursor.read_u64::<LittleEndian>()?,
            xid: cursor.read_u64::<LittleEndian>()?,
            type_and_flags: cursor.read_u32::<LittleEndian>()?,
            subtype: cursor.read_u32::<LittleEndian>()?,
        })
    }

    /// Get the object type (lower 16 bits, no flags)
    pub fn object_type(&self) -> u32 {
        self.type_and_flags & OBJECT_TYPE_MASK
    }

    /// Get the storage type flags (upper 2 bits)
    pub fn storage_type(&self) -> u32 {
        self.type_and_flags & OBJ_STORAGE_TYPE_MASK
    }

    /// Whether this is a physical object (address = block number)
    pub fn is_physical(&self) -> bool {
        self.storage_type() == OBJ_PHYSICAL
    }
}

/// Byte offset of a block, failing instead of overflowing.
///
/// `block_number` comes from on-disk pointers (OMAP targets, child OIDs) that a
/// corrupt or foreign block can set arbitrarily. Multiplying an unchecked value
/// by `block_size` panics in debug and silently wraps to the wrong offset in
/// release, so a value past the addressable range is rejected here.
fn block_offset(block_number: u64, block_size: u32) -> Result<u64> {
    block_number.checked_mul(block_size as u64).ok_or_else(|| {
        ApfsError::CorruptedData(format!(
            "block {block_number} overflows the device address space"
        ))
    })
}

/// Read a full block at the given block number, verify its checksum, and parse the header.
pub fn read_object<R: Read + Seek>(
    reader: &mut R,
    block_number: u64,
    block_size: u32,
) -> Result<(ObjectHeader, Vec<u8>)> {
    let offset = block_offset(block_number, block_size)?;
    reader.seek(SeekFrom::Start(offset))?;

    let mut block = vec![0u8; block_size as usize];
    reader.read_exact(&mut block)?;

    if !fletcher::verify_object(&block) {
        return Err(ApfsError::InvalidChecksum);
    }

    let header = ObjectHeader::parse(&block)?;
    Ok((header, block))
}

/// Read a block at the given block number without checksum verification.
pub fn read_block<R: Read + Seek>(
    reader: &mut R,
    block_number: u64,
    block_size: u32,
) -> Result<Vec<u8>> {
    let offset = block_offset(block_number, block_size)?;
    reader.seek(SeekFrom::Start(offset))?;

    let mut block = vec![0u8; block_size as usize];
    reader.read_exact(&mut block)?;
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn header(type_and_flags: u32) -> ObjectHeader {
        let mut block = [0u8; ObjectHeader::SIZE];
        block[24..28].copy_from_slice(&type_and_flags.to_le_bytes());
        ObjectHeader::parse(&block).unwrap()
    }

    /// Values from tests/appfs.raw: the volume OMAP object (0x4000000b) is
    /// physical, and a catalog tree type of 0x2 is virtual.
    #[test]
    fn storage_type_matches_what_macos_writes() {
        let omap = header(0x4000_000b);
        assert!(omap.is_physical());
        assert_eq!(omap.object_type(), OBJECT_TYPE_OMAP);
        let catalog = header(0x0000_0002);
        assert_eq!(catalog.storage_type(), OBJ_VIRTUAL);
        assert!(!catalog.is_physical());
        assert_eq!(header(0x8000_0002).storage_type(), OBJ_EPHEMERAL);
    }

    /// A block number that overflows the byte offset must fail, not panic in
    /// debug or seek to a wrapped offset in release.
    #[test]
    fn read_object_rejects_overflowing_block_number() {
        let mut reader = Cursor::new(vec![0u8; 4096]);
        let err = read_object(&mut reader, u64::MAX, 4096)
            .expect_err("an overflowing block number must be rejected");
        assert!(matches!(err, ApfsError::CorruptedData(_)), "{err:?}");
    }
}
