use byteorder::{BigEndian, ReadBytesExt};
use std::fmt;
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

/// HFS+ volume header `attributes` bitmask (`core/hfs_format.h:591-622`).
///
/// Wraps the raw on-disk `u32` so callers can inspect every flag directly
/// (including unknown or reserved bits via [`Self::bits`]) without losing
/// information.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct VolumeAttributes(pub u32);

impl VolumeAttributes {
    /// `kHFSVolumeHardwareLockMask` (bit 7): volume locked by hardware.
    pub const HARDWARE_LOCK: u32 = 1 << 7;
    /// `kHFSVolumeUnmountedMask` (bit 8): volume was cleanly unmounted.
    pub const UNMOUNTED: u32 = 1 << 8;
    /// `kHFSVolumeSparedBlocksMask` (bit 9): volume has bad blocks spared.
    pub const SPARED_BLOCKS: u32 = 1 << 9;
    /// `kHFSVolumeNoCacheRequiredMask` (bit 10): do not cache volume blocks.
    pub const NO_CACHE_REQUIRED: u32 = 1 << 10;
    /// `kHFSBootVolumeInconsistentMask` (bit 11): boot volume inconsistent (System 7.6+).
    pub const BOOT_INCONSISTENT: u32 = 1 << 11;
    /// `kHFSCatalogNodeIDsReusedMask` (bit 12): catalog node IDs have wrapped/reused.
    pub const CNIDS_REUSED: u32 = 1 << 12;
    /// `kHFSVolumeJournaledMask` (bit 13): volume has a journal.
    pub const JOURNALED: u32 = 1 << 13;
    /// `kHFSVolumeInconsistentMask` (bit 14): serious inconsistencies detected at runtime.
    pub const INCONSISTENT: u32 = 1 << 14;
    /// `kHFSVolumeSoftwareLockMask` (bit 15): volume locked by software.
    pub const SOFTWARE_LOCK: u32 = 1 << 15;
    /// `kHFSExpandedTimesMask` (bit 29): expanded / non-Mac OS native timestamps.
    pub const EXPANDED_TIMES: u32 = 1 << 29;
    /// `kHFSContentProtectionMask` (bit 30): per-file content protection.
    pub const CONTENT_PROTECTION: u32 = 1 << 30;
    /// `kHFSUnusedNodeFixMask` (bit 31): unused Catalog B-tree nodes zero-filled.
    pub const UNUSED_NODE_FIX: u32 = 1 << 31;

    /// Construct from the raw on-disk `u32` word.
    pub const fn new(bits: u32) -> Self {
        Self(bits)
    }

    /// Return the raw on-disk `u32` word.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether every bit in `mask` is set.
    pub const fn contains(self, mask: u32) -> bool {
        self.0 & mask == mask
    }

    /// Whether [`Self::JOURNALED`] (`kHFSVolumeJournaledMask`) is set.
    pub const fn is_journaled(self) -> bool {
        self.contains(Self::JOURNALED)
    }

    /// Whether [`Self::UNMOUNTED`] (`kHFSVolumeUnmountedMask`) is set.
    pub const fn is_cleanly_unmounted(self) -> bool {
        self.contains(Self::UNMOUNTED)
    }

    /// Whether [`Self::INCONSISTENT`] (`kHFSVolumeInconsistentMask`) is set.
    pub const fn is_inconsistent(self) -> bool {
        self.contains(Self::INCONSISTENT)
    }
}

impl From<u32> for VolumeAttributes {
    fn from(bits: u32) -> Self {
        Self(bits)
    }
}

impl From<VolumeAttributes> for u32 {
    fn from(attrs: VolumeAttributes) -> Self {
        attrs.0
    }
}

impl fmt::Debug for VolumeAttributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMED: &[(u32, &str)] = &[
            (VolumeAttributes::HARDWARE_LOCK, "HARDWARE_LOCK"),
            (VolumeAttributes::UNMOUNTED, "UNMOUNTED"),
            (VolumeAttributes::SPARED_BLOCKS, "SPARED_BLOCKS"),
            (VolumeAttributes::NO_CACHE_REQUIRED, "NO_CACHE_REQUIRED"),
            (VolumeAttributes::BOOT_INCONSISTENT, "BOOT_INCONSISTENT"),
            (VolumeAttributes::CNIDS_REUSED, "CNIDS_REUSED"),
            (VolumeAttributes::JOURNALED, "JOURNALED"),
            (VolumeAttributes::INCONSISTENT, "INCONSISTENT"),
            (VolumeAttributes::SOFTWARE_LOCK, "SOFTWARE_LOCK"),
            (VolumeAttributes::EXPANDED_TIMES, "EXPANDED_TIMES"),
            (VolumeAttributes::CONTENT_PROTECTION, "CONTENT_PROTECTION"),
            (VolumeAttributes::UNUSED_NODE_FIX, "UNUSED_NODE_FIX"),
        ];
        write!(f, "VolumeAttributes(0x{:08x}", self.0)?;
        let mut first = true;
        for &(mask, name) in NAMED {
            if self.contains(mask) {
                if first {
                    write!(f, " [")?;
                    first = false;
                } else {
                    write!(f, " | ")?;
                }
                write!(f, "{name}")?;
            }
        }
        if !first {
            write!(f, "]")?;
        }
        write!(f, ")")
    }
}

/// Journal state derived solely from the [`VolumeHeader`] (zero extra I/O).
///
/// Reflects `attributes` ([`VolumeAttributes::JOURNALED`] and
/// [`VolumeAttributes::UNMOUNTED`]) and `journal_info_block` only — it does
/// not read the Journal Info Block or journal header, so it cannot detect an
/// external journal or verify whether `journal_header.start == end` on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JournalState {
    /// [`VolumeAttributes::JOURNALED`] is clear (any non-zero
    /// `journal_info_block` is ignored, matching xnu).
    None,
    /// Journaled, `journal_info_block != 0`, and [`VolumeAttributes::UNMOUNTED`]
    /// is set.
    Clean,
    /// Journaled, `journal_info_block != 0`, and [`VolumeAttributes::UNMOUNTED`]
    /// is clear; on-disk home blocks may lag committed journal transactions.
    DirtyReplayPending,
    /// Journaled, but `journal_info_block == 0`. With
    /// `last_mounted_version == 'HFSJ'` xnu fails early journal init (reads
    /// block 0); with other values xnu searches the catalog for
    /// `.journal_info_block` in `hfs_late_journal_init`.
    InvalidInfoBlock,
}

/// The HFS+ Volume Header (512 bytes at offset 1024)
#[derive(Debug, Clone)]
pub struct VolumeHeader {
    pub signature: u16,
    pub version: u16,
    pub attributes: VolumeAttributes,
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

        let attributes = VolumeAttributes(reader.read_u32::<BigEndian>()?);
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

    /// Journal state derived solely from this volume header (no extra I/O).
    ///
    /// Does not read the Journal Info Block or journal header, so it cannot
    /// distinguish an external journal or confirm `journal_header.start == end`
    /// on disk.
    pub fn journal_state(&self) -> JournalState {
        if !self.attributes.is_journaled() {
            JournalState::None
        } else if self.journal_info_block == 0 {
            JournalState::InvalidInfoBlock
        } else if self.attributes.is_cleanly_unmounted() {
            JournalState::Clean
        } else {
            JournalState::DirtyReplayPending
        }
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

    #[test]
    fn volume_attributes_constants_helpers_and_debug() {
        let expected = [
            (VolumeAttributes::HARDWARE_LOCK, 1 << 7, "HARDWARE_LOCK"),
            (VolumeAttributes::UNMOUNTED, 1 << 8, "UNMOUNTED"),
            (VolumeAttributes::SPARED_BLOCKS, 1 << 9, "SPARED_BLOCKS"),
            (
                VolumeAttributes::NO_CACHE_REQUIRED,
                1 << 10,
                "NO_CACHE_REQUIRED",
            ),
            (
                VolumeAttributes::BOOT_INCONSISTENT,
                1 << 11,
                "BOOT_INCONSISTENT",
            ),
            (VolumeAttributes::CNIDS_REUSED, 1 << 12, "CNIDS_REUSED"),
            (VolumeAttributes::JOURNALED, 1 << 13, "JOURNALED"),
            (VolumeAttributes::INCONSISTENT, 1 << 14, "INCONSISTENT"),
            (VolumeAttributes::SOFTWARE_LOCK, 1 << 15, "SOFTWARE_LOCK"),
            (VolumeAttributes::EXPANDED_TIMES, 1 << 29, "EXPANDED_TIMES"),
            (
                VolumeAttributes::CONTENT_PROTECTION,
                1 << 30,
                "CONTENT_PROTECTION",
            ),
            (
                VolumeAttributes::UNUSED_NODE_FIX,
                1 << 31,
                "UNUSED_NODE_FIX",
            ),
        ];
        for (mask, bit, name) in expected {
            assert_eq!(mask, bit, "{name}");
            let attrs = VolumeAttributes::new(mask);
            assert_eq!(attrs.bits(), mask);
            assert!(attrs.contains(mask));
            assert_eq!(VolumeAttributes::from(mask), attrs);
            assert_eq!(u32::from(attrs), mask);
            assert_eq!(
                format!("{attrs:?}"),
                format!("VolumeAttributes(0x{mask:08x} [{name}])")
            );
        }

        assert_eq!(
            format!("{:?}", VolumeAttributes::default()),
            "VolumeAttributes(0x00000000)"
        );
        let jcrash = VolumeAttributes(0x8000_2000);
        assert!(jcrash.is_journaled());
        assert!(!jcrash.is_cleanly_unmounted());
        assert!(!jcrash.is_inconsistent());
        assert!(jcrash.contains(VolumeAttributes::JOURNALED | VolumeAttributes::UNUSED_NODE_FIX));
        assert!(!jcrash.contains(VolumeAttributes::JOURNALED | VolumeAttributes::UNMOUNTED));
        assert_eq!(
            format!("{jcrash:?}"),
            "VolumeAttributes(0x80002000 [JOURNALED | UNUSED_NODE_FIX])"
        );

        let with_unknown = VolumeAttributes(VolumeAttributes::INCONSISTENT | 0x0000_0001);
        assert!(with_unknown.is_inconsistent());
        assert_eq!(with_unknown.bits(), 0x0000_4001);
        assert_eq!(
            format!("{with_unknown:?}"),
            "VolumeAttributes(0x00004001 [INCONSISTENT])"
        );
    }

    #[test]
    fn volume_header_journal_state_truth_table() {
        let parse_with = |attrs: u32, jib: u32| {
            let mut img = image_with_block_size(4096);
            let vh = VOLUME_HEADER_OFFSET as usize;
            img[vh + 4..vh + 8].copy_from_slice(&attrs.to_be_bytes());
            img[vh + 12..vh + 16].copy_from_slice(&jib.to_be_bytes());
            VolumeHeader::parse(&mut Cursor::new(img)).unwrap()
        };

        // Clean non-journaled.
        let h = parse_with(VolumeAttributes::UNMOUNTED, 0);
        assert_eq!(h.journal_state(), JournalState::None);
        assert!(h.attributes.is_cleanly_unmounted());
        assert!(!h.attributes.is_journaled());

        // Non-journaled with stale journal_info_block pointer.
        let h = parse_with(VolumeAttributes::UNMOUNTED, 2);
        assert_eq!(h.journal_state(), JournalState::None);

        // Unclean non-journaled.
        let h = parse_with(0, 0);
        assert_eq!(h.journal_state(), JournalState::None);
        assert!(!h.attributes.is_cleanly_unmounted());

        // Clean journaled.
        let h = parse_with(
            VolumeAttributes::UNUSED_NODE_FIX
                | VolumeAttributes::JOURNALED
                | VolumeAttributes::UNMOUNTED,
            2,
        );
        assert_eq!(h.journal_state(), JournalState::Clean);

        // Dirty journaled (matches 01-jcrash.img: 0x8000_2000, jib = 2).
        let h = parse_with(0x8000_2000, 2);
        assert_eq!(h.journal_state(), JournalState::DirtyReplayPending);
        assert!(h.attributes.is_journaled());
        assert!(!h.attributes.is_cleanly_unmounted());

        // Journaled with missing journal_info_block pointer (both unmounted states).
        for attrs in [
            VolumeAttributes::JOURNALED,
            VolumeAttributes::JOURNALED | VolumeAttributes::UNMOUNTED,
        ] {
            let h = parse_with(attrs, 0);
            assert_eq!(h.journal_state(), JournalState::InvalidInfoBlock);
        }

        // INCONSISTENT is orthogonal to JournalState.
        let h = parse_with(
            VolumeAttributes::JOURNALED
                | VolumeAttributes::UNMOUNTED
                | VolumeAttributes::INCONSISTENT,
            2,
        );
        assert_eq!(h.journal_state(), JournalState::Clean);
        assert!(h.attributes.is_inconsistent());

        let h = parse_with(VolumeAttributes::INCONSISTENT, 0);
        assert_eq!(h.journal_state(), JournalState::None);
        assert!(h.attributes.is_inconsistent());
    }
}
