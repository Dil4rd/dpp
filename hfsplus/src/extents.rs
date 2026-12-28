use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};

use crate::btree::{self, BTreeHeaderRecord};
use crate::error::{HfsPlusError, Result};
use crate::volume::{ExtentDescriptor, ForkData, VolumeHeader};

/// A reader that presents a file's data fork as a contiguous `Read + Seek` stream.
/// Translates logical file offsets to physical disk offsets through the extent map.
pub struct ForkReader<'a, R: Read + Seek> {
    reader: &'a mut R,
    logical_size: u64,
    /// Flattened list of (logical_start_byte, physical_start_byte, length_bytes)
    extent_map: Vec<(u64, u64, u64)>,
    position: u64,
}

impl<'a, R: Read + Seek> ForkReader<'a, R> {
    /// Create a ForkReader from a fork's inline extents.
    /// For files with overflow extents, call `with_overflow_extents` instead.
    pub fn new(reader: &'a mut R, fork: &ForkData, block_size: u32) -> Self {
        let block_size = block_size as u64;
        let mut extent_map = Vec::new();
        let mut logical_offset = 0u64;

        for extent in &fork.extents {
            if extent.block_count == 0 {
                break;
            }
            // An extent whose bytes do not fit in u64 ends the map; reads past
            // the last mapped byte then fail as "beyond extent map".
            let Some((physical_start, length)) = extent_bytes(extent, block_size) else {
                break;
            };
            let Some(end) = logical_offset.checked_add(length) else {
                break;
            };
            extent_map.push((logical_offset, physical_start, length));
            logical_offset = end;
        }

        ForkReader {
            reader,
            logical_size: fork.logical_size,
            extent_map,
            position: 0,
        }
    }

    /// Translate a logical offset to a physical offset
    fn logical_to_physical(&self, logical_offset: u64) -> Option<u64> {
        for &(log_start, phys_start, length) in &self.extent_map {
            if logical_offset >= log_start && logical_offset < log_start + length {
                return Some(phys_start + (logical_offset - log_start));
            }
        }
        None
    }
}

impl<R: Read + Seek> Read for ForkReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.logical_size {
            return Ok(0);
        }

        let remaining = (self.logical_size - self.position) as usize;
        let to_read = buf.len().min(remaining);
        if to_read == 0 {
            return Ok(0);
        }

        let mut total_read = 0;
        while total_read < to_read {
            let logical_pos = self.position + total_read as u64;

            // Find which extent this position falls in
            let physical_pos = self.logical_to_physical(logical_pos).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "logical offset beyond extent map",
                )
            })?;

            // Calculate how many contiguous bytes we can read from this extent
            let mut extent_remaining = 0u64;
            for &(log_start, _, length) in &self.extent_map {
                if logical_pos >= log_start && logical_pos < log_start + length {
                    extent_remaining = (log_start + length) - logical_pos;
                    break;
                }
            }

            let chunk_size = ((to_read - total_read) as u64).min(extent_remaining) as usize;

            self.reader.seek(SeekFrom::Start(physical_pos))?;
            self.reader
                .read_exact(&mut buf[total_read..total_read + chunk_size])?;

            total_read += chunk_size;
        }

        self.position += total_read as u64;
        Ok(total_read)
    }
}

impl<R: Read + Seek> Seek for ForkReader<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let new_pos = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.logical_size.checked_add_signed(offset),
        };

        let Some(new_pos) = new_pos else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek out of range",
            ));
        };

        self.position = new_pos;
        Ok(self.position)
    }
}

/// Byte offset and byte length of an extent, or `None` when either, or the
/// end of the extent, overflows u64 — possible with 2 GiB blocks.
fn extent_bytes(extent: &ExtentDescriptor, block_size: u64) -> Option<(u64, u64)> {
    let start = u64::from(extent.start_block).checked_mul(block_size)?;
    let len = u64::from(extent.block_count).checked_mul(block_size)?;
    start.checked_add(len)?;
    Some((start, len))
}

/// Largest buffer a fork read uses. A block can be up to 2 GiB
/// (`HFSMAXBSIZE`), so blocks are read in pieces of at most this size rather
/// than whole.
pub const MAX_READ_BUFFER: usize = 64 << 10;

/// Size of the buffer for reading a fork on a volume with `block_size`-byte
/// blocks: the block size, capped at [`MAX_READ_BUFFER`].
pub fn read_buffer_len(block_size: u32) -> usize {
    (block_size as usize).min(MAX_READ_BUFFER)
}

/// Fork types
pub const FORK_TYPE_DATA: u8 = 0x00;
pub const FORK_TYPE_RESOURCE: u8 = 0xFF;

/// Read a file's data or resource fork, streaming to a writer.
/// Returns the number of bytes written.
///
/// `fork_type` is [`FORK_TYPE_DATA`] or [`FORK_TYPE_RESOURCE`]: the Extents
/// Overflow B-tree keys each fork's records separately, so reading one fork
/// with the other's type would splice in the wrong blocks.
///
/// Passing `None` for `extents_btree` reads only the fork's eight inline
/// extents and stops early if the fork needed overflow extents, leaving
/// short-read handling to the caller.
pub fn read_fork_data<R: Read + Seek, W: Write>(
    reader: &mut R,
    vol: &VolumeHeader,
    extents_btree: Option<&BTreeHeaderRecord>,
    fork: &ForkData,
    file_id: u32,
    fork_type: u8,
    writer: &mut W,
) -> Result<u64> {
    read_fork_with(
        reader,
        vol.block_size,
        fork,
        file_id,
        None,
        writer,
        |reader, start| match extents_btree {
            Some(btree) => lookup_overflow_extents(reader, btree, file_id, fork_type, start),
            None => Ok(Vec::new()),
        },
    )
}

/// Read a fork, streaming to a writer, asking `overflow` for the extent record
/// that starts at a given block once the fork's own eight extents run out.
/// `overflow` returns an empty list when there is no such record.
///
/// File forks keep overflow extents in the Extents Overflow B-tree; attribute
/// forks keep them in the Attributes B-tree. `file_id` names the owner in
/// errors.
///
/// `limit` bounds what reaches `writer`: nothing past the fork's
/// `logical_size` is ever written, so a fork declaring more than `limit` is
/// refused with [`HfsPlusError::OutputTooLarge`] before any block is read.
/// Callers buffering into memory pass their in-memory limit; streaming
/// callers pass `None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read_fork_with<R, W, F>(
    reader: &mut R,
    block_size: u32,
    fork: &ForkData,
    file_id: u32,
    limit: Option<u64>,
    writer: &mut W,
    mut overflow: F,
) -> Result<u64>
where
    R: Read + Seek,
    W: Write,
    F: FnMut(&mut R, u32) -> Result<Vec<ExtentDescriptor>>,
{
    let total_bytes = fork.logical_size;

    if let Some(limit) = limit
        && total_bytes > limit
    {
        return Err(HfsPlusError::OutputTooLarge {
            size: total_bytes,
            limit,
        });
    }

    if total_bytes == 0 {
        return Ok(0);
    }

    let mut bytes_written: u64 = 0;
    let mut buf = vec![0u8; read_buffer_len(block_size)];
    let block_size = u64::from(block_size);

    // First, read from the inline extents (up to 8)
    for extent in &fork.extents {
        if extent.block_count == 0 || bytes_written >= total_bytes {
            break;
        }
        bytes_written += read_extent(
            reader,
            extent,
            block_size,
            total_bytes - bytes_written,
            file_id,
            &mut buf,
            writer,
        )?;
    }

    // If we've read all the data, we're done
    if bytes_written >= total_bytes {
        return Ok(bytes_written);
    }

    // Otherwise, look up overflow extents from the Extents B-tree
    let mut start_block = fork
        .extents
        .iter()
        .try_fold(0u32, |sum, e| sum.checked_add(e.block_count))
        .ok_or_else(|| block_count_overflow(file_id))?;

    loop {
        if bytes_written >= total_bytes {
            break;
        }

        // Look up the next extent record in the overflow B-tree
        let overflow_extents = overflow(reader, start_block)?;

        if overflow_extents.is_empty() {
            break;
        }

        let lookup_start = start_block;
        for extent in &overflow_extents {
            if extent.block_count == 0 || bytes_written >= total_bytes {
                break;
            }
            bytes_written += read_extent(
                reader,
                extent,
                block_size,
                total_bytes - bytes_written,
                file_id,
                &mut buf,
                writer,
            )?;
            start_block = start_block
                .checked_add(extent.block_count)
                .ok_or_else(|| block_count_overflow(file_id))?;
        }

        // The next lookup is keyed by the blocks covered so far, so a record
        // that adds none would be found again forever.
        if start_block == lookup_start && bytes_written < total_bytes {
            return Err(HfsPlusError::CorruptedData(format!(
                "file {file_id}: overflow extent record at block {lookup_start} holds no extents"
            )));
        }
    }

    Ok(bytes_written)
}

fn block_count_overflow(file_id: u32) -> HfsPlusError {
    HfsPlusError::CorruptedData(format!(
        "file {file_id}: extent block counts overflow a 32-bit block number"
    ))
}

/// Read up to `remaining` bytes of one extent, writing them to the output.
/// Returns bytes written.
///
/// An extent's blocks are contiguous on disk, so it is read as one byte range
/// in `buf`-sized pieces: a block may be far larger than `buf` (up to 2 GiB).
fn read_extent<R: Read + Seek, W: Write>(
    reader: &mut R,
    extent: &ExtentDescriptor,
    block_size: u64,
    remaining: u64,
    file_id: u32,
    buf: &mut [u8],
    writer: &mut W,
) -> Result<u64> {
    let (start, len) = extent_bytes(extent, block_size).ok_or_else(|| {
        HfsPlusError::CorruptedData(format!(
            "file {file_id}: extent at block {} of {} blocks lies beyond any byte offset",
            extent.start_block, extent.block_count
        ))
    })?;
    let to_write = len.min(remaining);

    reader.seek(SeekFrom::Start(start))?;
    let mut written = 0u64;
    while written < to_write {
        let chunk = (to_write - written).min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..chunk])?;
        writer.write_all(&buf[..chunk])?;
        written += chunk as u64;
    }

    Ok(written)
}

/// Look up overflow extent records from the Extents B-tree.
/// Returns up to 8 extent descriptors.
pub(crate) fn lookup_overflow_extents<R: Read + Seek>(
    reader: &mut R,
    extents_btree: &BTreeHeaderRecord,
    file_id: u32,
    fork_type: u8,
    start_block: u32,
) -> Result<Vec<ExtentDescriptor>> {
    // An undecodable key fails the lookup rather than ordering `Less`, which
    // would steer the descent past the damage and report extents that exist
    // as absent. PROVISIONAL(anomaly-channel): fail now, degrade to a
    // reported miss once there is somewhere to report to.
    let comparator = move |record_data: &[u8]| -> Result<std::cmp::Ordering> {
        if record_data.len() < 12 {
            return Err(HfsPlusError::InvalidBTree(format!(
                "extent key too short: {} bytes",
                record_data.len()
            )));
        }
        // Extent key: key_length(2) + fork_type(1) + pad(1) + file_id(4) + start_block(4)
        let _key_length = u16::from_be_bytes([record_data[0], record_data[1]]);
        let rec_fork_type = record_data[2];
        let rec_file_id = u32::from_be_bytes([
            record_data[4],
            record_data[5],
            record_data[6],
            record_data[7],
        ]);
        let rec_start_block = u32::from_be_bytes([
            record_data[8],
            record_data[9],
            record_data[10],
            record_data[11],
        ]);

        match rec_file_id.cmp(&file_id) {
            std::cmp::Ordering::Equal => {}
            ord => return Ok(ord),
        }
        match rec_fork_type.cmp(&fork_type) {
            std::cmp::Ordering::Equal => {}
            ord => return Ok(ord),
        }
        Ok(rec_start_block.cmp(&start_block))
    };

    match btree::search_btree(reader, extents_btree, &comparator)? {
        Some((node, record_idx)) => {
            let record_data = node.record_data(record_idx)?;
            // Key is 12 bytes (2 key_length + 1 fork_type + 1 pad + 4 file_id + 4 start_block)
            let key_length = u16::from_be_bytes([record_data[0], record_data[1]]) as usize;
            let data_start = 2 + key_length;
            if data_start + 64 > record_data.len() {
                return Err(HfsPlusError::InvalidBTree("extent record too short".into()));
            }

            let mut cursor = Cursor::new(&record_data[data_start..]);
            let mut extents = Vec::with_capacity(8);
            for _ in 0..8 {
                let start = cursor.read_u32::<BigEndian>()?;
                let count = cursor.read_u32::<BigEndian>()?;
                extents.push(ExtentDescriptor {
                    start_block: start,
                    block_count: count,
                });
            }
            Ok(extents)
        }
        None => Ok(Vec::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn fork_reader_seek_handles_overflow_and_large_sizes() {
        let fork = ForkData {
            logical_size: u64::MAX,
            clump_size: 0,
            total_blocks: 0,
            extents: [ExtentDescriptor::default(); 8],
        };
        let mut backing = Cursor::new(Vec::<u8>::new());
        let mut reader = ForkReader::new(&mut backing, &fork, 4096);

        assert_eq!(reader.seek(SeekFrom::Start(u64::MAX)).unwrap(), u64::MAX);
        assert_eq!(
            reader.seek(SeekFrom::Current(1)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(reader.seek(SeekFrom::End(0)).unwrap(), u64::MAX);
        assert_eq!(reader.seek(SeekFrom::End(-10)).unwrap(), u64::MAX - 10);
        assert_eq!(
            reader.seek(SeekFrom::End(1)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );

        assert_eq!(reader.seek(SeekFrom::Start(0)).unwrap(), 0);
        assert_eq!(
            reader.seek(SeekFrom::Current(-1)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(
            reader.seek(SeekFrom::Current(i64::MIN)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
}
