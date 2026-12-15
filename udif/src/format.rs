//! Binary format definitions for DMG files
//!
//! DMG files have the following structure:
//! 1. Data blocks (compressed partition data)
//! 2. XML plist containing block maps (blkx)
//! 3. Koly trailer (512 bytes at end of file)

use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Read, Seek, SeekFrom};

use crate::error::{DppError, Result};

/// Koly magic bytes "koly" (0x6B6F6C79)
pub const KOLY_MAGIC: &[u8; 4] = b"koly";

/// Mish magic bytes "mish" (0x6D697368)
pub const MISH_MAGIC: &[u8; 4] = b"mish";

/// Koly header size in bytes
pub const KOLY_SIZE: usize = 512;

/// Size of the reserved block between the XML length and the master checksum.
pub const KOLY_RESERVED_SIZE: usize = 120;

/// Byte offsets of every koly field, counted from the start of the trailer
/// (that is, `file_len - 512`).
///
/// Layout (all integers big-endian), from libdmg-hfsplus `dmg.h`
/// (`UDIFResourceFile`, with `uint8_t reserved1[0x78]` after `fUDIFXMLLength`
/// and `UDIFChecksum` = type u32 + size u32 + `uint32_t data[32]`), and Jonathan
/// Levin's "Demystifying the DMG File Format" (newosxbook.com). Checked
/// against real images: `upscayl.dmg` has `(type 2, size 32)` at 0x160 and
/// `(variant 1, sectors 1913388)` at 0x1E8.
pub mod koly_offset {
    pub const MAGIC: usize = 0;
    pub const VERSION: usize = 4;
    pub const HEADER_SIZE: usize = 8;
    pub const FLAGS: usize = 12;
    pub const RUNNING_DATA_FORK_OFFSET: usize = 16;
    pub const DATA_FORK_OFFSET: usize = 24;
    pub const DATA_FORK_LENGTH: usize = 32;
    pub const RSRC_FORK_OFFSET: usize = 40;
    pub const RSRC_FORK_LENGTH: usize = 48;
    pub const SEGMENT_NUMBER: usize = 56;
    pub const SEGMENT_COUNT: usize = 60;
    pub const SEGMENT_ID: usize = 64;
    pub const DATA_CHECKSUM_TYPE: usize = 80;
    pub const DATA_CHECKSUM_SIZE: usize = 84;
    pub const DATA_CHECKSUM: usize = 88;
    pub const PLIST_OFFSET: usize = 216;
    pub const PLIST_LENGTH: usize = 224;
    pub const RESERVED: usize = 232;
    pub const MASTER_CHECKSUM_TYPE: usize = 352;
    pub const MASTER_CHECKSUM_SIZE: usize = 356;
    pub const MASTER_CHECKSUM: usize = 360;
    pub const IMAGE_VARIANT: usize = 488;
    pub const SECTOR_COUNT: usize = 492;
    /// Three reserved u32s, to the end of the trailer.
    pub const TRAILING_RESERVED: usize = 500;
}

const _: () = {
    use koly_offset as o;
    assert!(o::RESERVED + KOLY_RESERVED_SIZE == o::MASTER_CHECKSUM_TYPE);
    assert!(o::MASTER_CHECKSUM + 128 == o::IMAGE_VARIANT);
    assert!(o::SECTOR_COUNT + 8 == o::TRAILING_RESERVED);
    assert!(o::TRAILING_RESERVED + KOLY_TRAILING_RESERVED_SIZE == KOLY_SIZE);
};

/// Size of the reserved bytes after the sector count.
const KOLY_TRAILING_RESERVED_SIZE: usize = 12;

/// Block chunk types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum BlockType {
    /// Zero-filled block (no data stored)
    ZeroFill = 0x00000000,
    /// Raw/uncompressed data
    Raw = 0x00000001,
    /// Ignore/skip block
    Ignore = 0x00000002,
    /// ADC compressed (legacy)
    Adc = 0x80000004,
    /// Zlib compressed
    Zlib = 0x80000005,
    /// Bzip2 compressed
    Bzip2 = 0x80000006,
    /// LZFSE compressed
    Lzfse = 0x80000007,
    /// XZ (LZMA) compressed
    Xz = 0x80000008,
    /// Comment block (no data)
    Comment = 0x7FFFFFFE,
    /// End of partition marker
    End = 0xFFFFFFFF,
}

impl TryFrom<u32> for BlockType {
    type Error = DppError;

    fn try_from(value: u32) -> Result<Self> {
        match value {
            0x00000000 => Ok(BlockType::ZeroFill),
            0x00000001 => Ok(BlockType::Raw),
            0x00000002 => Ok(BlockType::Ignore),
            0x80000004 => Ok(BlockType::Adc),
            0x80000005 => Ok(BlockType::Zlib),
            0x80000006 => Ok(BlockType::Bzip2),
            0x80000007 => Ok(BlockType::Lzfse),
            0x80000008 => Ok(BlockType::Xz),
            0x7FFFFFFE => Ok(BlockType::Comment),
            0xFFFFFFFF => Ok(BlockType::End),
            _ => Err(DppError::UnsupportedCompression(value)),
        }
    }
}

/// Koly trailer structure (512 bytes at end of DMG)
#[derive(Debug, Clone)]
pub struct KolyHeader {
    /// Magic bytes "koly"
    pub magic: [u8; 4],
    /// Version (usually 4)
    pub version: u32,
    /// Header size (512)
    pub header_size: u32,
    /// Flags
    pub flags: u32,
    /// Running data fork offset
    pub running_data_fork_offset: u64,
    /// Data fork offset
    pub data_fork_offset: u64,
    /// Data fork length
    pub data_fork_length: u64,
    /// Resource fork offset
    pub rsrc_fork_offset: u64,
    /// Resource fork length
    pub rsrc_fork_length: u64,
    /// Segment number
    pub segment_number: u32,
    /// Segment count
    pub segment_count: u32,
    /// Segment ID (UUID)
    pub segment_id: [u8; 16],
    /// Data checksum type (2 = CRC32)
    pub data_checksum_type: u32,
    /// Data checksum size
    pub data_checksum_size: u32,
    /// Data checksum (up to 128 bytes, typically 32)
    pub data_checksum: [u8; 128],
    /// XML plist offset
    pub plist_offset: u64,
    /// XML plist length
    pub plist_length: u64,
    /// Reserved (120 bytes, `reserved1[0x78]` in libdmg-hfsplus)
    pub reserved: [u8; KOLY_RESERVED_SIZE],
    /// Master checksum type
    pub master_checksum_type: u32,
    /// Master checksum size
    pub master_checksum_size: u32,
    /// Master checksum (128 bytes)
    pub master_checksum: [u8; 128],
    /// Image variant
    pub image_variant: u32,
    /// Sector count
    pub sector_count: u64,
}

impl KolyHeader {
    /// Read koly header from the end of a file
    pub fn read<R: Read + Seek>(reader: &mut R) -> Result<Self> {
        // Seek to 512 bytes before end
        reader.seek(SeekFrom::End(-(KOLY_SIZE as i64)))?;

        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if &magic != KOLY_MAGIC {
            return Err(DppError::InvalidMagic);
        }

        let version = reader.read_u32::<BigEndian>()?;
        let header_size = reader.read_u32::<BigEndian>()?;
        let flags = reader.read_u32::<BigEndian>()?;
        let running_data_fork_offset = reader.read_u64::<BigEndian>()?;
        let data_fork_offset = reader.read_u64::<BigEndian>()?;
        let data_fork_length = reader.read_u64::<BigEndian>()?;
        let rsrc_fork_offset = reader.read_u64::<BigEndian>()?;
        let rsrc_fork_length = reader.read_u64::<BigEndian>()?;
        let segment_number = reader.read_u32::<BigEndian>()?;
        let segment_count = reader.read_u32::<BigEndian>()?;

        let mut segment_id = [0u8; 16];
        reader.read_exact(&mut segment_id)?;

        let data_checksum_type = reader.read_u32::<BigEndian>()?;
        let data_checksum_size = reader.read_u32::<BigEndian>()?;

        let mut data_checksum = [0u8; 128];
        reader.read_exact(&mut data_checksum)?;

        let plist_offset = reader.read_u64::<BigEndian>()?;
        let plist_length = reader.read_u64::<BigEndian>()?;

        let mut reserved = [0u8; KOLY_RESERVED_SIZE];
        reader.read_exact(&mut reserved)?;

        let master_checksum_type = reader.read_u32::<BigEndian>()?;
        let master_checksum_size = reader.read_u32::<BigEndian>()?;

        let mut master_checksum = [0u8; 128];
        reader.read_exact(&mut master_checksum)?;

        let image_variant = reader.read_u32::<BigEndian>()?;
        let sector_count = reader.read_u64::<BigEndian>()?;

        // The final 12 bytes are reserved and ignored.

        Ok(KolyHeader {
            magic,
            version,
            header_size,
            flags,
            running_data_fork_offset,
            data_fork_offset,
            data_fork_length,
            rsrc_fork_offset,
            rsrc_fork_length,
            segment_number,
            segment_count,
            segment_id,
            data_checksum_type,
            data_checksum_size,
            data_checksum,
            plist_offset,
            plist_length,
            reserved,
            master_checksum_type,
            master_checksum_size,
            master_checksum,
            image_variant,
            sector_count,
        })
    }

    /// Write koly header to a writer
    pub fn write<W: std::io::Write>(&self, writer: &mut W) -> Result<()> {
        use byteorder::WriteBytesExt;

        writer.write_all(&self.magic)?;
        writer.write_u32::<BigEndian>(self.version)?;
        writer.write_u32::<BigEndian>(self.header_size)?;
        writer.write_u32::<BigEndian>(self.flags)?;
        writer.write_u64::<BigEndian>(self.running_data_fork_offset)?;
        writer.write_u64::<BigEndian>(self.data_fork_offset)?;
        writer.write_u64::<BigEndian>(self.data_fork_length)?;
        writer.write_u64::<BigEndian>(self.rsrc_fork_offset)?;
        writer.write_u64::<BigEndian>(self.rsrc_fork_length)?;
        writer.write_u32::<BigEndian>(self.segment_number)?;
        writer.write_u32::<BigEndian>(self.segment_count)?;
        writer.write_all(&self.segment_id)?;
        writer.write_u32::<BigEndian>(self.data_checksum_type)?;
        writer.write_u32::<BigEndian>(self.data_checksum_size)?;
        writer.write_all(&self.data_checksum)?;
        writer.write_u64::<BigEndian>(self.plist_offset)?;
        writer.write_u64::<BigEndian>(self.plist_length)?;
        writer.write_all(&self.reserved)?;
        writer.write_u32::<BigEndian>(self.master_checksum_type)?;
        writer.write_u32::<BigEndian>(self.master_checksum_size)?;
        writer.write_all(&self.master_checksum)?;
        writer.write_u32::<BigEndian>(self.image_variant)?;
        writer.write_u64::<BigEndian>(self.sector_count)?;
        writer.write_all(&[0u8; KOLY_TRAILING_RESERVED_SIZE])?;

        Ok(())
    }
}

/// Block run descriptor in a mish block map
#[derive(Debug, Clone)]
pub struct BlockRun {
    /// Block type (compression/encoding)
    pub block_type: BlockType,
    /// Comment (usually 0)
    pub comment: u32,
    /// Sector number (512-byte sectors)
    pub sector_number: u64,
    /// Sector count
    pub sector_count: u64,
    /// Compressed offset in data fork
    pub compressed_offset: u64,
    /// Compressed length
    pub compressed_length: u64,
}

impl BlockRun {
    /// Read a block run from raw bytes
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        if data.len() < 40 {
            return Err(DppError::InvalidBlockMap("block run too short".into()));
        }

        let mut cursor = std::io::Cursor::new(data);
        let block_type_raw = cursor.read_u32::<BigEndian>()?;
        let block_type = BlockType::try_from(block_type_raw)?;
        let comment = cursor.read_u32::<BigEndian>()?;
        let sector_number = cursor.read_u64::<BigEndian>()?;
        let sector_count = cursor.read_u64::<BigEndian>()?;
        let compressed_offset = cursor.read_u64::<BigEndian>()?;
        let compressed_length = cursor.read_u64::<BigEndian>()?;

        Ok(BlockRun {
            block_type,
            comment,
            sector_number,
            sector_count,
            compressed_offset,
            compressed_length,
        })
    }

    /// Convert to bytes
    pub fn to_bytes(&self) -> Vec<u8> {
        use byteorder::WriteBytesExt;

        let mut buf = Vec::with_capacity(40);
        buf.write_u32::<BigEndian>(self.block_type as u32).unwrap();
        buf.write_u32::<BigEndian>(self.comment).unwrap();
        buf.write_u64::<BigEndian>(self.sector_number).unwrap();
        buf.write_u64::<BigEndian>(self.sector_count).unwrap();
        buf.write_u64::<BigEndian>(self.compressed_offset).unwrap();
        buf.write_u64::<BigEndian>(self.compressed_length).unwrap();
        buf
    }
}

/// Mish (block map) header structure
///
/// The mish header is 204 bytes total:
/// - 4 bytes: magic "mish"
/// - 4 bytes: version
/// - 8 bytes: first_sector
/// - 8 bytes: sector_count
/// - 8 bytes: data_offset
/// - 4 bytes: buffers_needed
/// - 4 bytes: block_descriptor_count
/// - 24 bytes: reserved1
/// - 4 bytes: checksum_type
/// - 4 bytes: checksum_size
/// - 128 bytes: checksum
/// - 4 bytes: reserved2 (total block count sometimes)
#[derive(Debug, Clone)]
pub struct MishHeader {
    /// Magic bytes "mish"
    pub magic: [u8; 4],
    /// Version
    pub version: u32,
    /// First sector
    pub first_sector: u64,
    /// Sector count
    pub sector_count: u64,
    /// Data offset
    pub data_offset: u64,
    /// Buffers needed
    pub buffers_needed: u32,
    /// Block descriptor count
    pub block_descriptor_count: u32,
    /// Reserved
    pub reserved: [u8; 24],
    /// Checksum type
    pub checksum_type: u32,
    /// Checksum size
    pub checksum_size: u32,
    /// Checksum (128 bytes)
    pub checksum: [u8; 128],
    /// Actual block count (at offset 200 in mish header)
    pub actual_block_count: u32,
    /// Block runs
    pub block_runs: Vec<BlockRun>,
}

impl MishHeader {
    /// Parse mish header from base64-decoded data
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        // Header is 204 bytes + block runs (40 bytes each)
        if data.len() < 204 {
            return Err(DppError::InvalidBlockMap("mish data too short".into()));
        }

        let mut cursor = std::io::Cursor::new(data);

        let mut magic = [0u8; 4];
        cursor.read_exact(&mut magic)?;
        if &magic != MISH_MAGIC {
            return Err(DppError::InvalidBlockMap(format!(
                "invalid mish magic: {:?}",
                magic
            )));
        }

        let version = cursor.read_u32::<BigEndian>()?;
        let first_sector = cursor.read_u64::<BigEndian>()?;
        let sector_count = cursor.read_u64::<BigEndian>()?;
        let data_offset = cursor.read_u64::<BigEndian>()?;
        let buffers_needed = cursor.read_u32::<BigEndian>()?;
        let block_descriptor_count = cursor.read_u32::<BigEndian>()?;

        let mut reserved = [0u8; 24];
        cursor.read_exact(&mut reserved)?;

        let checksum_type = cursor.read_u32::<BigEndian>()?;
        let checksum_size = cursor.read_u32::<BigEndian>()?;

        let mut checksum = [0u8; 128];
        cursor.read_exact(&mut checksum)?;

        // Read the actual block count from reserved2 field (at offset 200)
        // The field at offset 36 (block_descriptor_count) often contains the partition index
        let actual_block_count = cursor.read_u32::<BigEndian>()?;

        // Parse block runs (40 bytes each). actual_block_count is untrusted, so
        // cap the reservation by how many 40-byte runs the remaining data could
        // actually hold -- otherwise a u32 count reserves gigabytes up front.
        // The loop below still fails cleanly when the data runs out.
        let remaining_runs = data.len().saturating_sub(cursor.position() as usize) / 40;
        let mut block_runs = Vec::with_capacity((actual_block_count as usize).min(remaining_runs));
        for _ in 0..actual_block_count {
            let mut run_data = [0u8; 40];
            cursor.read_exact(&mut run_data)?;
            block_runs.push(BlockRun::from_bytes(&run_data)?);
        }

        Ok(MishHeader {
            magic,
            version,
            first_sector,
            sector_count,
            data_offset,
            buffers_needed,
            block_descriptor_count,
            reserved,
            checksum_type,
            checksum_size,
            checksum,
            actual_block_count,
            block_runs,
        })
    }

    /// Calculate total uncompressed size in bytes.
    ///
    /// Saturates at `u64::MAX` rather than wrapping: the sector count is
    /// untrusted, and a wrapped size could pass a caller's size check.
    pub fn uncompressed_size(&self) -> u64 {
        self.sector_count.saturating_mul(512)
    }

    /// Calculate total compressed size in bytes, saturating at `u64::MAX`.
    pub fn compressed_size(&self) -> u64 {
        self.block_runs
            .iter()
            .fold(0u64, |acc, r| acc.saturating_add(r.compressed_length))
    }
}

/// Partition entry from the DMG plist
#[derive(Debug, Clone)]
pub struct PartitionEntry {
    /// Partition name
    pub name: String,
    /// Partition ID
    pub id: i32,
    /// Attributes
    pub attributes: u32,
    /// Block map (mish data)
    pub block_map: MishHeader,
}

/// Check if data has the koly magic at the end (512 bytes from end)
pub fn is_dmg<R: Read + Seek>(reader: &mut R) -> bool {
    let pos = reader.stream_position().ok();
    let result = (|| {
        reader.seek(SeekFrom::End(-(KOLY_SIZE as i64)))?;
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        Ok::<_, std::io::Error>(magic == *KOLY_MAGIC)
    })();

    // Restore position
    if let Some(p) = pos {
        let _ = reader.seek(SeekFrom::Start(p));
    }

    result.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mish header declaring a u32::MAX block count must fail without trying
    /// to reserve ~170 GB for the block-run vector up front.
    #[test]
    fn mish_rejects_implausible_block_count_without_reserving() {
        let mut data = vec![0u8; 204];
        data[0..4].copy_from_slice(MISH_MAGIC);
        // actual_block_count (big-endian u32) lives at offset 200.
        data[200..204].copy_from_slice(&u32::MAX.to_be_bytes());
        // No block-run bytes follow, so parsing must error promptly.
        assert!(MishHeader::from_bytes(&data).is_err());
    }
}
