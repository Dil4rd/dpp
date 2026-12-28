use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Read, Seek, SeekFrom};

use crate::error::{HfsPlusError, Result};

/// HFS+ volume header offset from the start of the partition
pub const VOLUME_HEADER_OFFSET: u64 = 1024;

/// HFS+ signature: "H+" (0x482B)
pub const HFS_PLUS_SIGNATURE: u16 = 0x482B;

/// HFSX signature: "HX" (0x4858) — case-sensitive variant
pub const HFSX_SIGNATURE: u16 = 0x4858;

/// HFS+ volume header version
pub const HFS_PLUS_VERSION: u16 = 4;
pub const HFSX_VERSION: u16 = 5;

/// An extent descriptor: contiguous range of allocation blocks
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtentDescriptor {
    pub start_block: u32,
    pub block_count: u32,
}

/// Fork data: describes a data or resource fork
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForkData {
    pub logical_size: u64,
    pub clump_size: u32,
    pub total_blocks: u32,
    pub extents: [ExtentDescriptor; 8],
}

/// The HFS+ Volume Header (512 bytes at offset 1024)
#[derive(Debug, Clone)]
pub struct VolumeHeader {
    pub signature: u16,
    pub version: u16,
    pub attributes: u32,
    pub last_mounted_version: u32,
    pub journal_info_block: u32,
    pub create_date: u32,
    pub modify_date: u32,
    pub backup_date: u32,
    pub checked_date: u32,
    pub file_count: u32,
    pub folder_count: u32,
    pub block_size: u32,
    pub total_blocks: u32,
    pub free_blocks: u32,
    pub next_allocation: u32,
    pub rsrc_clump_size: u32,
    pub data_clump_size: u32,
    pub next_catalog_id: u32,
    pub write_count: u32,
    pub encoding_bitmap: u64,
    pub finder_info: [u32; 8],
    pub allocation_file: ForkData,
    pub extents_file: ForkData,
    pub catalog_file: ForkData,
    pub attributes_file: ForkData,
    pub startup_file: ForkData,
    /// `true` when the volume signature is `'HX'` (HFSX). Case sensitivity
    /// also requires `key_compare_type == btree::KEY_COMPARE_BINARY` (`0xBC`)
    /// in the catalog B-tree header; see [`crate::catalog::is_case_sensitive`].
    pub is_hfsx: bool,
}

fn read_extent_descriptor<R: Read>(reader: &mut R) -> Result<ExtentDescriptor> {
    Ok(ExtentDescriptor {
        start_block: reader.read_u32::<BigEndian>()?,
        block_count: reader.read_u32::<BigEndian>()?,
    })
}

fn read_fork_data<R: Read>(reader: &mut R) -> Result<ForkData> {
    let logical_size = reader.read_u64::<BigEndian>()?;
    let clump_size = reader.read_u32::<BigEndian>()?;
    let total_blocks = reader.read_u32::<BigEndian>()?;
    let mut extents = [ExtentDescriptor::default(); 8];
    for extent in &mut extents {
        *extent = read_extent_descriptor(reader)?;
    }
    Ok(ForkData {
        logical_size,
        clump_size,
        total_blocks,
        extents,
    })
}

impl VolumeHeader {
    /// Parse the volume header from a reader positioned at the start of the partition
    pub fn parse<R: Read + Seek>(reader: &mut R) -> Result<Self> {
        reader.seek(SeekFrom::Start(VOLUME_HEADER_OFFSET))?;

        let signature = reader.read_u16::<BigEndian>()?;
        let version = reader.read_u16::<BigEndian>()?;
        let is_hfsx = match (signature, version) {
            (HFS_PLUS_SIGNATURE, HFS_PLUS_VERSION) => false,
            (HFSX_SIGNATURE, HFSX_VERSION) => true,
            (HFS_PLUS_SIGNATURE | HFSX_SIGNATURE, v) => {
                return Err(HfsPlusError::UnsupportedVersion(v));
            }
            (s, _) => return Err(HfsPlusError::InvalidSignature(s)),
        };

        let attributes = reader.read_u32::<BigEndian>()?;
        let last_mounted_version = reader.read_u32::<BigEndian>()?;
        let journal_info_block = reader.read_u32::<BigEndian>()?;
        let create_date = reader.read_u32::<BigEndian>()?;
        let modify_date = reader.read_u32::<BigEndian>()?;
        let backup_date = reader.read_u32::<BigEndian>()?;
        let checked_date = reader.read_u32::<BigEndian>()?;
        let file_count = reader.read_u32::<BigEndian>()?;
        let folder_count = reader.read_u32::<BigEndian>()?;
        let block_size = reader.read_u32::<BigEndian>()?;
        // HFS+ allocation blocks are a power of two of at least 512 bytes, as
        // `hfs_MountHFSPlusVolume` (core/hfs_vfsutils.c) checks, with no upper
        // bound short of `HFSMAXBSIZE` (2^31, newfs_hfs.h) — the largest power
        // of two a u32 holds. Nothing sizes a buffer by block_size (reads go
        // through `extents::read_buffer_len`), and block-to-byte offsets use
        // checked arithmetic, so a large value is safe to accept.
        if !block_size.is_power_of_two() || block_size < 512 {
            return Err(HfsPlusError::CorruptedData(format!(
                "implausible HFS+ allocation block size: {block_size}"
            )));
        }
        let total_blocks = reader.read_u32::<BigEndian>()?;
        let free_blocks = reader.read_u32::<BigEndian>()?;
        let next_allocation = reader.read_u32::<BigEndian>()?;
        let rsrc_clump_size = reader.read_u32::<BigEndian>()?;
        let data_clump_size = reader.read_u32::<BigEndian>()?;
        let next_catalog_id = reader.read_u32::<BigEndian>()?;
        let write_count = reader.read_u32::<BigEndian>()?;
        let encoding_bitmap = reader.read_u64::<BigEndian>()?;

        let mut finder_info = [0u32; 8];
        for fi in &mut finder_info {
            *fi = reader.read_u32::<BigEndian>()?;
        }

        let allocation_file = read_fork_data(reader)?;
        let extents_file = read_fork_data(reader)?;
        let catalog_file = read_fork_data(reader)?;
        let attributes_file = read_fork_data(reader)?;
        let startup_file = read_fork_data(reader)?;

        Ok(VolumeHeader {
            signature,
            version,
            attributes,
            last_mounted_version,
            journal_info_block,
            create_date,
            modify_date,
            backup_date,
            checked_date,
            file_count,
            folder_count,
            block_size,
            total_blocks,
            free_blocks,
            next_allocation,
            rsrc_clump_size,
            data_clump_size,
            next_catalog_id,
            write_count,
            encoding_bitmap,
            finder_info,
            allocation_file,
            extents_file,
            catalog_file,
            attributes_file,
            startup_file,
            is_hfsx,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Build a minimal partition image whose HFS+ volume header carries the
    /// given block size; every other field is zero. `block_size` lives at
    /// offset 40 within the 512-byte header.
    fn image_with_block_size(block_size: u32) -> Vec<u8> {
        let vh = VOLUME_HEADER_OFFSET as usize;
        let mut img = vec![0u8; vh + 512];
        img[vh..vh + 2].copy_from_slice(&HFS_PLUS_SIGNATURE.to_be_bytes());
        img[vh + 2..vh + 4].copy_from_slice(&HFS_PLUS_VERSION.to_be_bytes());
        img[vh + 40..vh + 44].copy_from_slice(&block_size.to_be_bytes());
        img
    }

    /// Anything that is not a power of two of at least 512 is rejected.
    #[test]
    fn parse_rejects_invalid_block_sizes() {
        for block_size in [0, 256, 5000, 3 << 20, u32::MAX] {
            let err = VolumeHeader::parse(&mut Cursor::new(image_with_block_size(block_size)))
                .expect_err("an invalid block size must be rejected");
            assert!(
                matches!(err, HfsPlusError::CorruptedData(_)),
                "{block_size}: {err:?}"
            );
        }
    }

    /// Every power of two from 512 to Apple's `HFSMAXBSIZE` (2^31) parses:
    /// `newfs_hfs -b` makes volumes with blocks larger than 64 KiB.
    #[test]
    fn parse_accepts_every_valid_block_size() {
        for shift in 9..=31 {
            let block_size = 1u32 << shift;
            let header = VolumeHeader::parse(&mut Cursor::new(image_with_block_size(block_size)))
                .expect("a power-of-two block size of at least 512 is valid");
            assert_eq!(header.block_size, block_size);
        }
    }

    #[test]
    fn parse_rejects_mismatched_signature_and_version_pairs() {
        let with_sig_ver = |sig: u16, ver: u16| {
            let mut img = image_with_block_size(4096);
            let vh = VOLUME_HEADER_OFFSET as usize;
            img[vh..vh + 2].copy_from_slice(&sig.to_be_bytes());
            img[vh + 2..vh + 4].copy_from_slice(&ver.to_be_bytes());
            img
        };

        let hplus = VolumeHeader::parse(&mut Cursor::new(with_sig_ver(
            HFS_PLUS_SIGNATURE,
            HFS_PLUS_VERSION,
        )))
        .unwrap();
        assert!(!hplus.is_hfsx);

        let hfsx =
            VolumeHeader::parse(&mut Cursor::new(with_sig_ver(HFSX_SIGNATURE, HFSX_VERSION)))
                .unwrap();
        assert!(hfsx.is_hfsx);

        assert!(matches!(
            VolumeHeader::parse(&mut Cursor::new(with_sig_ver(
                HFS_PLUS_SIGNATURE,
                HFSX_VERSION
            ))),
            Err(HfsPlusError::UnsupportedVersion(HFSX_VERSION))
        ));
        assert!(matches!(
            VolumeHeader::parse(&mut Cursor::new(with_sig_ver(
                HFSX_SIGNATURE,
                HFS_PLUS_VERSION
            ))),
            Err(HfsPlusError::UnsupportedVersion(HFS_PLUS_VERSION))
        ));
    }
}
