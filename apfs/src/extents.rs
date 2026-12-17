use std::io::{Read, Seek, SeekFrom, Write};

use crate::btree;
use crate::catalog::{FileExtentRecord, FileExtentVal};
use crate::error::{ApfsError, Result};
use crate::filehash::DataHashes;
use crate::object;

/// `fext_tree_key_t` and `fext_tree_val_t` are both 16 bytes: `(private_id,
/// logical_addr)` and `(len_and_flags, phys_block_num)`, all little-endian u64.
const FEXT_KEY_SIZE: usize = 16;
const FEXT_VAL_SIZE: usize = 16;

/// The file extents of `private_id` from a sealed volume's fext tree.
///
/// Sealed volumes keep file extents out of the catalog, in a physical B-tree
/// at `apfs_fext_tree_oid` keyed by `(private_id, logical_addr)` and read
/// without the object map (linux-apfs-rw `apfs_extent_read`, which branches on
/// `apfs_is_sealed`). The records carry no crypto id; sealed volumes are not
/// per-extent encrypted, so it reads as 0, as linux-apfs-rw sets it.
pub(crate) fn lookup_fext_extents<R: Read + Seek>(
    reader: &mut R,
    cache: &mut btree::NodeCache,
    fext_root: u64,
    block_size: u32,
    private_id: u64,
) -> Result<Vec<FileExtentRecord>> {
    let compare_fn = |key: &[u8]| -> Result<std::cmp::Ordering> {
        let id = key
            .get(..8)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
            .ok_or_else(|| {
                ApfsError::CorruptedData(format!("fext key too short: {} bytes", key.len()))
            })?;
        Ok(id.cmp(&private_id))
    };
    let entries = btree::btree_scan_physical(
        reader,
        cache,
        fext_root,
        block_size,
        FEXT_KEY_SIZE as u32,
        FEXT_VAL_SIZE as u32,
        &compare_fn,
        object::OBJECT_TYPE_FEXT_TREE,
    )?;

    entries
        .iter()
        .map(|(key, val)| {
            // linux-apfs-rw rejects any other length as corrupt too.
            if key.len() != FEXT_KEY_SIZE || val.len() != FEXT_VAL_SIZE {
                return Err(ApfsError::CorruptedData(format!(
                    "fext record for {private_id} has a {}-byte key and {}-byte value",
                    key.len(),
                    val.len()
                )));
            }
            let u64_at = |b: &[u8], at: usize| {
                let mut word = [0u8; 8];
                word.copy_from_slice(&b[at..at + 8]);
                u64::from_le_bytes(word)
            };
            Ok(FileExtentRecord {
                logical_addr: u64_at(key, 8),
                value: FileExtentVal {
                    flags_and_length: u64_at(val, 0),
                    phys_block_num: u64_at(val, 8),
                    crypto_id: 0,
                },
            })
        })
        .collect()
}

/// Write `count` zero bytes to `writer`, reusing `scratch` as the source.
fn write_hole<W: Write>(writer: &mut W, mut count: u64, scratch: &[u8]) -> Result<()> {
    while count > 0 {
        let chunk = count.min(scratch.len() as u64) as usize;
        writer.write_all(&scratch[..chunk])?;
        count -= chunk as u64;
    }
    Ok(())
}

/// Read file data from extents, streaming to a writer.
/// Returns the number of bytes written.
///
/// Each extent is placed at the logical address from its own record rather
/// than at the running sum of the lengths before it, so a sparse file's
/// extents land where they belong. A gap between two extents is a hole, and a
/// hole reads as zeros: an extent exists beyond it, so the file genuinely
/// extends across the gap and simply has no backing store there. An extent
/// whose physical block is 0 is an explicit hole and reads as zeros too
/// (linux-apfs-rw `apfs_ext_is_hole`: `return extent->phys_block_num == 0;`).
///
/// Returns fewer than `logical_size` bytes when no extent covers the end of
/// the file; see the note at the end of the function.
pub fn read_file_data<R: Read + Seek, W: Write>(
    reader: &mut R,
    block_size: u32,
    extents: &[FileExtentRecord],
    logical_size: u64,
    writer: &mut W,
) -> Result<u64> {
    if logical_size == 0 {
        return Ok(0);
    }

    let block_size = block_size as u64;
    let mut bytes_written: u64 = 0;
    let mut buf = vec![0u8; block_size as usize];
    let zeros = vec![0u8; block_size as usize];

    // The catalog orders extent records by logical address, so this is a
    // no-op on a well-formed volume. Sorting anyway keeps the streaming walk
    // in order if it is not, rather than emitting bytes at the wrong offsets.
    let mut ordered: Vec<&FileExtentRecord> = extents.iter().collect();
    ordered.sort_by_key(|record| record.logical_addr);

    for record in ordered {
        if bytes_written >= logical_size {
            break;
        }

        let extent_length = record.value.length();
        if extent_length == 0 {
            continue;
        }

        // Hole before this extent.
        if record.logical_addr > bytes_written {
            let gap = (record.logical_addr - bytes_written).min(logical_size - bytes_written);
            write_hole(writer, gap, &zeros)?;
            bytes_written += gap;
            if bytes_written >= logical_size {
                break;
            }
        }

        // PROVISIONAL(anomaly-channel): overlapping extents. The bytes
        // already emitted win and the overlap is skipped, which contains the
        // damage to this file but tells the caller nothing about it.
        let skip = bytes_written.saturating_sub(record.logical_addr);
        if skip >= extent_length {
            continue;
        }

        // An explicit hole: zeros, not block 0 of the container.
        // DELIBERATE(hole): a pointer zeroed by corruption is
        // indistinguishable from a real hole, and both read as zeros. Block 0
        // is the container superblock, never file data, so no reading of it
        // is more faithful (linux-apfs-rw `apfs_ext_is_hole` agrees).
        if record.value.phys_block_num == 0 {
            let len = (extent_length - skip).min(logical_size - bytes_written);
            write_hole(writer, len, &zeros)?;
            bytes_written += len;
            continue;
        }

        let phys_start = record
            .value
            .phys_block_num
            .checked_mul(block_size)
            .ok_or_else(|| {
                ApfsError::CorruptedData(format!(
                    "extent physical block {} overflows the device address space",
                    record.value.phys_block_num
                ))
            })?;

        let mut extent_offset = skip;
        while extent_offset < extent_length && bytes_written < logical_size {
            let remaining_in_file = logical_size - bytes_written;
            let remaining_in_extent = extent_length - extent_offset;
            let to_read = remaining_in_file.min(remaining_in_extent).min(block_size) as usize;

            let offset = phys_start.checked_add(extent_offset).ok_or_else(|| {
                ApfsError::CorruptedData(format!(
                    "extent at physical block {} runs past the device address space",
                    record.value.phys_block_num
                ))
            })?;
            reader.seek(SeekFrom::Start(offset))?;
            reader.read_exact(&mut buf[..to_read])?;
            writer.write_all(&buf[..to_read])?;

            bytes_written += to_read as u64;
            extent_offset += to_read as u64;
        }
    }

    // PROVISIONAL(anomaly-channel): a gap after the last extent is left
    // unwritten and surfaces only as a short count. Unlike an interior hole
    // it is ambiguous — a genuine trailing hole and a lost tail of extent
    // records look identical here — so zero-filling would fabricate bytes
    // indistinguishable from recovered ones. Resolve with the anomaly
    // channel, not by symmetry with the interior case.
    Ok(bytes_written)
}

/// A reader that presents a file's extents as a contiguous Read + Seek stream.
///
/// On a sealed volume every byte is checked against the file's data hashes
/// before it is returned: a read loads the whole hashed chunk holding it
/// (16 KiB on real volumes, at most 4 MiB), verifies it, and serves from that
/// one buffer. A chunk that fails is an [`std::io::ErrorKind::InvalidData`]
/// error wrapping [`ApfsError::CorruptedData`], and none of its bytes are
/// returned.
pub struct ApfsForkReader<'a, R: Read + Seek> {
    reader: &'a mut R,
    logical_size: u64,
    /// (logical_start, physical_start, length_bytes); `None` for an explicit
    /// hole (physical block 0).
    extent_map: Vec<(u64, Option<u64>, u64)>,
    position: u64,
    /// Set on a sealed volume.
    verified: Option<Box<Verified>>,
}

/// A sealed fork's hashes and the one chunk last verified.
struct Verified {
    hashes: DataHashes,
    /// Data stream id, for error messages.
    stream: u64,
    /// Offset of the chunk held in `buf`, once one is loaded and verified.
    loaded: Option<u64>,
    buf: Vec<u8>,
}

impl<'a, R: Read + Seek> ApfsForkReader<'a, R> {
    pub fn new(
        reader: &'a mut R,
        block_size: u32,
        extents: Vec<FileExtentRecord>,
        logical_size: u64,
    ) -> Self {
        let block_size = block_size as u64;
        let mut extent_map = Vec::new();

        for record in &extents {
            let length = record.value.length();
            if length == 0 {
                continue;
            }
            if record.value.phys_block_num == 0 {
                extent_map.push((record.logical_addr, None, length));
                continue;
            }
            let physical_start = match record.value.phys_block_num.checked_mul(block_size) {
                Some(start) => Some(start),
                // A block number that cannot be addressed cannot be read from
                // either. Drop the extent rather than seeking somewhere else.
                // PROVISIONAL(anomaly-channel): dropped silently, turning the
                // extent into a hole with no signal to the caller.
                None => continue,
            };
            // Placed at the address from the record's own key, not at the
            // running total of the lengths before it.
            extent_map.push((record.logical_addr, physical_start, length));
        }
        extent_map.sort_by_key(|&(logical_start, _, _)| logical_start);

        ApfsForkReader {
            reader,
            logical_size,
            extent_map,
            position: 0,
            verified: None,
        }
    }

    /// A reader over a sealed stream, every chunk verified against `hashes`
    /// before any of it is returned. `hashes` must have been parsed for
    /// `logical_size`, so they cover it to the next block boundary.
    pub(crate) fn sealed(
        reader: &'a mut R,
        block_size: u32,
        extents: Vec<FileExtentRecord>,
        logical_size: u64,
        hashes: DataHashes,
        stream: u64,
    ) -> Self {
        let mut fork = Self::new(reader, block_size, extents, logical_size);
        fork.verified = Some(Box::new(Verified {
            hashes,
            stream,
            loaded: None,
            buf: Vec::new(),
        }));
        fork
    }

    /// Map a logical offset to backing storage, or to the hole it falls in.
    fn map_offset(&self, logical_offset: u64) -> Mapping {
        for &(log_start, phys_start, length) in &self.extent_map {
            // log_start and length come from on-disk extent records; cap the
            // end rather than overflow it (a debug panic, a wrapped range in
            // release). An extent that would wrap is clamped to u64::MAX, which
            // still bounds the arithmetic below correctly.
            let log_end = log_start.saturating_add(length);
            if logical_offset >= log_start && logical_offset < log_end {
                let available = log_end - logical_offset;
                return match phys_start {
                    Some(phys_start) => Mapping::Data {
                        physical: phys_start.saturating_add(logical_offset - log_start),
                        available,
                    },
                    None => Mapping::Hole { available },
                };
            }
        }

        // Not backed by any extent: a hole running to the next extent. With
        // no extent after it, nothing shows the file extends this far, so it
        // is a missing tail rather than a hole; see `Mapping::Missing`.
        match self
            .extent_map
            .iter()
            .map(|&(log_start, _, _)| log_start)
            .filter(|&log_start| log_start > logical_offset)
            .min()
        {
            Some(next_start) => Mapping::Hole {
                available: next_start - logical_offset,
            },
            None => Mapping::Missing,
        }
    }

    /// Read the stored bytes at `position` into `buf`, no further than `end`
    /// and without verification. Returns the count; 0 at `end`.
    fn read_mapped(&mut self, position: u64, buf: &mut [u8], end: u64) -> std::io::Result<usize> {
        if position >= end {
            return Ok(0);
        }
        let remaining = usize::try_from(end - position).unwrap_or(usize::MAX);
        let to_read = buf.len().min(remaining);

        let mut total_read = 0;
        while total_read < to_read {
            let logical_pos = position + total_read as u64;
            let wanted = (to_read - total_read) as u64;

            let chunk_size = match self.map_offset(logical_pos) {
                Mapping::Data {
                    physical,
                    available,
                } => {
                    let chunk_size = wanted.min(available) as usize;
                    self.reader.seek(SeekFrom::Start(physical))?;
                    self.reader
                        .read_exact(&mut buf[total_read..total_read + chunk_size])?;
                    chunk_size
                }
                // A hole is genuinely zeros on disk, not missing data.
                Mapping::Hole { available } => {
                    let chunk_size = wanted.min(available) as usize;
                    buf[total_read..total_read + chunk_size].fill(0);
                    chunk_size
                }
                // Return what was read so far; the next read reports the gap.
                Mapping::Missing if total_read > 0 => break,
                Mapping::Missing => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!(
                            "no extent covers offset {logical_pos} of a {}-byte fork",
                            self.logical_size
                        ),
                    ));
                }
            };

            if chunk_size == 0 {
                // Nothing backs this offset and nothing follows it, so the
                // map cannot advance. Stop rather than spin.
                break;
            }
            total_read += chunk_size;
        }
        Ok(total_read)
    }

    /// Serve a read of a sealed fork from the verified chunk holding the
    /// current position, loading and verifying that chunk first if needed.
    fn read_verified(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(mut verified) = self.verified.take() else {
            return Ok(0);
        };
        let result = self.read_verified_with(&mut verified, buf);
        self.verified = Some(verified);
        result
    }

    fn read_verified_with(
        &mut self,
        verified: &mut Verified,
        buf: &mut [u8],
    ) -> std::io::Result<usize> {
        let position = self.position;
        let stream = verified.stream;
        // Parsing checked that the chunks cover the whole size, so a miss
        // means hashes parsed for another size: refuse rather than serve
        // unverified bytes.
        let chunk = verified.hashes.chunk_at(position).cloned().ok_or_else(|| {
            invalid(ApfsError::CorruptedData(format!(
                "data stream {stream}: no data hash covers offset {position}"
            )))
        })?;
        if verified.loaded != Some(chunk.offset) {
            verified.loaded = None;
            // At most MAX_CHUNK_BYTES, checked when the hashes were parsed.
            let len = usize::try_from(chunk.len).map_err(std::io::Error::other)?;
            verified.buf.resize(len, 0);
            // The whole chunk, slack past the end of file included: the hash
            // covers whole blocks.
            let end = verified.hashes.covered();
            let short = || {
                invalid(ApfsError::CorruptedData(format!(
                    "data stream {stream}: extents end inside the data hash at {}, \
                     so it cannot be verified",
                    chunk.offset
                )))
            };
            let mut filled = 0;
            while filled < len {
                let at = chunk.offset + filled as u64;
                let n = match self.read_mapped(at, &mut verified.buf[filled..], end) {
                    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(short()),
                    other => other?,
                };
                if n == 0 {
                    return Err(short());
                }
                filled += n;
            }
            verified
                .hashes
                .verify(&chunk, &verified.buf, stream)
                .map_err(invalid)?;
            verified.loaded = Some(chunk.offset);
        }
        // position < logical_size <= chunk end rounded to a block, and the
        // chunk starts at or before position.
        let start = (position - chunk.offset) as usize;
        let chunk_data_end = chunk.len.min(self.logical_size - chunk.offset) as usize;
        let n = buf.len().min(chunk_data_end - start);
        buf[..n].copy_from_slice(&verified.buf[start..start + n]);
        Ok(n)
    }
}

/// An `ApfsError` carried through `std::io::Read`; recover it with
/// `std::io::Error::downcast`.
pub(crate) fn invalid(error: ApfsError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, error)
}

/// What backs a given logical offset in a fork.
enum Mapping {
    Data {
        physical: u64,
        available: u64,
    },
    Hole {
        available: u64,
    },
    /// Past the last extent but inside the logical size. A read here fails
    /// with `UnexpectedEof`, as `read_file` fails on the same shortfall:
    /// zero-filling would fabricate a tail indistinguishable from data.
    Missing,
}

impl<R: Read + Seek> Read for ApfsForkReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.position >= self.logical_size || buf.is_empty() {
            return Ok(0);
        }
        let read = if self.verified.is_some() {
            self.read_verified(buf)?
        } else {
            self.read_mapped(self.position, buf, self.logical_size)?
        };
        self.position += read as u64;
        Ok(read)
    }
}

impl<R: Read + Seek> Seek for ApfsForkReader<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        // logical_size comes from disk, so it can sit anywhere in u64; casting
        // it or the position to i64 would wrap above i64::MAX.
        let new_pos = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.logical_size.checked_add_signed(delta),
        };

        self.position = new_pos.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "seek to a negative or overflowing position",
            )
        })?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests;
