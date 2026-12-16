//! Sealed-volume file data hashes: the `APFS_TYPE_FILE_INFO` records that
//! authenticate a sealed file's contents, as the catalog's hashed tree
//! authenticates its metadata (see [`crate::integrity`]).
//!
//! Layout (Apple File System Reference, 2020-06-22, "File-System Objects";
//! apfsprogs `include/apfs/raw.h`, `struct apfs_file_info_key` and
//! `struct apfs_file_data_hash_val`):
//!
//! - key `j_file_info_key_t`: `j_key_t hdr` (type `APFS_TYPE_FILE_INFO`,
//!   13) then `u64 info_and_lba`, the info type in the top byte
//!   (`J_FILE_INFO_TYPE_SHIFT` 56; `APFS_FILE_INFO_DATA_HASH` = 1) and an
//!   address in the low 56 bits (`J_FILE_INFO_LBA_MASK`).
//! - value `j_file_data_hash_val_t`: `u16 hashed_len` (in blocks),
//!   `u8 hash_size`, `u8 hash[hash_size]`.
//!
//! The reference does not say what the "LBA" addresses, what object id keys
//! the records, or exactly which bytes are hashed. The rule below is the one
//! apfsprogs `apfsck` checks (`apfsck/extents.c`), and was recomputed on every
//! uncompressed file of two real sealed volumes, the iOS 16.5 and macOS 14.6
//! app cryptexes (980 files, 1453 records, all matching):
//!
//! - The records belong to a data stream, keyed by its id: an inode's
//!   `private_id`, as the fext tree is (`parse_file_info_record`:
//!   `dstream = get_dstream(cat_cnid(&key->hdr))`). On the cryptexes every
//!   inode's `private_id` is its own id, so they cannot tell the two apart;
//!   the resource fork case below, keyed by its own stream id, agrees.
//! - The "LBA" is the **logical byte offset** of the chunk in the stream, not
//!   a block number and not a physical address: `verify_dstream_info_hash`
//!   looks up `fext_tree_lookup(dstream->d_id, info->addr + i *
//!   sb->s_blocksize, &bno)`. On the cryptexes every record sits at a
//!   multiple of 16 KiB.
//! - Each record hashes `hashed_len` whole blocks starting there, with the
//!   volume's `im_hash_type`. A hole reads as a zero block ("`if (bno == 0)
//!   /* A hole */`" maps anonymous zero pages). The final block is hashed
//!   whole, slack past the end of file included; on both cryptexes that slack
//!   is always zero, so they cannot tell a raw block from a zero-padded one.
//! - The records cover the stream exactly: the cryptexes chunk it into runs
//!   of 4 blocks with a shorter last run, ending at the end of file rounded
//!   up to a block. Every regular file with data has them; empty files have
//!   none.
//!
//! A file compressed into its resource fork has its records on the resource
//! fork's data stream, and they hash the **decompressed** contents, each block
//! zero-padded past the end (`verify_compressed_dstream_info_hash`:
//! `apfs_compress_read(...)`, `memset(block + res, 0, ...)`). The cryptexes
//! agree as far as they can: those records cover the uncompressed size
//! rounded up to a block, and never match the raw resource fork bytes. But
//! every such file on them is LZBITMAP, which `cmpfs` cannot decode, so the
//! decompressed rule itself is apfsck's claim and not yet recomputed here.
//! PROVISIONAL: confirm on an image with a zlib or LZFSE resource fork.
//!
//! A file whose `com.apple.decmpfs` attribute holds its data inline has no
//! records on the cryptexes; its bytes come from the catalog leaf, which the
//! catalog hashes already authenticate.
//!
//! linux-apfs-rw does not read these records at all.

use crate::error::{ApfsError, Result};
use crate::integrity::HashType;

/// `APFS_FILE_INFO_DATA_HASH`, the only `j_obj_file_info_type`.
const APFS_FILE_INFO_DATA_HASH: u64 = 1;
/// `J_FILE_INFO_TYPE_SHIFT`.
const J_FILE_INFO_TYPE_SHIFT: u32 = 56;
/// `J_FILE_INFO_LBA_MASK`.
const J_FILE_INFO_LBA_MASK: u64 = 0x00FF_FFFF_FFFF_FFFF;

/// `hashed_len u16 | hash_size u8`, before the hash.
const DATA_HASH_VAL_HEADER: usize = 3;

/// Largest chunk a reader buffers to verify before releasing any of it. The
/// cryptexes use 16 KiB; `hashed_len` could ask for 65535 blocks (256 MiB at
/// 4 KiB), which a streaming read would have to hold in memory.
pub(crate) const MAX_CHUNK_BYTES: u64 = 4 << 20;

/// One hashed run of a data stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    /// Logical byte offset in the stream.
    pub(crate) offset: u64,
    /// Bytes hashed: `hashed_len` blocks.
    pub(crate) len: u64,
    pub(crate) digest: Vec<u8>,
}

impl Chunk {
    fn end(&self) -> u64 {
        // Checked when the chunk list is built.
        self.offset + self.len
    }
}

/// The validated data hashes of one stream: contiguous chunks covering it
/// from offset 0 to its size rounded up to a block.
#[derive(Debug, Clone)]
pub(crate) struct DataHashes {
    hash: HashType,
    chunks: Vec<Chunk>,
    /// Stream size in bytes.
    size: u64,
    /// Stream size rounded up to the block size: the end of the last chunk.
    covered: u64,
}

impl DataHashes {
    /// Decode and validate the file-info records of a stream of `size` bytes.
    ///
    /// `records` are `(info_and_lba, value)` pairs as the catalog stores them
    /// under the stream's id. Records of another info type are ignored: they
    /// hash nothing, and the coverage check still requires data hashes for
    /// every block. Everything else must hold or the stream cannot be read
    /// verified: each `hash_size` equals the volume's digest size, each
    /// `hashed_len` is nonzero and at most [`MAX_CHUNK_BYTES`], and the
    /// chunks run back to back from 0 to `size` rounded up to a block, with
    /// no gap, overlap or excess. A stream with data and no records fails.
    pub(crate) fn parse(
        records: &[(u64, Vec<u8>)],
        hash: HashType,
        block_size: u32,
        size: u64,
        stream: u64,
    ) -> Result<Self> {
        let corrupt =
            |what: String| ApfsError::CorruptedData(format!("data stream {stream}: {what}"));
        let block_size = u64::from(block_size);
        if block_size == 0 {
            return Err(corrupt("block size is zero".into()));
        }
        let covered = size
            .div_ceil(block_size)
            .checked_mul(block_size)
            .ok_or_else(|| corrupt(format!("size {size} overflows when rounded to a block")))?;

        let mut chunks = Vec::with_capacity(records.len());
        for (info_and_lba, value) in records {
            if info_and_lba >> J_FILE_INFO_TYPE_SHIFT != APFS_FILE_INFO_DATA_HASH {
                continue;
            }
            let offset = info_and_lba & J_FILE_INFO_LBA_MASK;
            let (header, digest) = value
                .split_at_checked(DATA_HASH_VAL_HEADER)
                .ok_or_else(|| corrupt(format!("file info value is {} bytes", value.len())))?;
            let hashed_len = u16::from_le_bytes([header[0], header[1]]);
            let hash_size = usize::from(header[2]);
            if hash_size != hash.size() || digest.len() != hash_size {
                return Err(corrupt(format!(
                    "data hash at {offset} is {} bytes (hash_size {hash_size}), \
                     expected {} for {hash:?}",
                    digest.len(),
                    hash.size()
                )));
            }
            if hashed_len == 0 {
                return Err(corrupt(format!("data hash at {offset} covers no blocks")));
            }
            let len = u64::from(hashed_len)
                .checked_mul(block_size)
                .filter(|&len| len <= MAX_CHUNK_BYTES)
                .ok_or_else(|| {
                    ApfsError::Unsupported(format!(
                        "data stream {stream}: data hash at {offset} covers {hashed_len} blocks, \
                         more than the {MAX_CHUNK_BYTES}-byte chunk a read verifies"
                    ))
                })?;
            chunks.push(Chunk {
                offset,
                len,
                digest: digest.to_vec(),
            });
        }
        // The catalog returns them in key order; sorting costs nothing then,
        // and the contiguity check below catches duplicates either way.
        chunks.sort_by_key(|chunk| chunk.offset);

        if chunks.is_empty() && covered > 0 {
            return Err(corrupt(format!(
                "sealed stream of {size} bytes has no file data hashes"
            )));
        }
        let mut expected = 0u64;
        for chunk in &chunks {
            if chunk.offset != expected {
                return Err(corrupt(format!(
                    "data hashes are not contiguous: one starts at {} where {expected} was expected",
                    chunk.offset
                )));
            }
            expected = chunk
                .offset
                .checked_add(chunk.len)
                .ok_or_else(|| corrupt(format!("data hash at {} overflows", chunk.offset)))?;
        }
        if expected != covered {
            return Err(corrupt(format!(
                "data hashes cover {expected} bytes of a {size}-byte stream, expected {covered}"
            )));
        }
        Ok(DataHashes {
            hash,
            chunks,
            size,
            covered,
        })
    }

    /// The stream size rounded up to a block: what the chunks cover.
    pub(crate) fn covered(&self) -> u64 {
        self.covered
    }

    /// The chunk holding logical offset `offset`, if any.
    pub(crate) fn chunk_at(&self, offset: u64) -> Option<&Chunk> {
        let index = self.chunks.partition_point(|chunk| chunk.end() <= offset);
        self.chunks
            .get(index)
            .filter(|chunk| chunk.offset <= offset)
    }

    /// Check `data`, the `chunk.len` bytes of `chunk`, against its hash.
    pub(crate) fn verify(&self, chunk: &Chunk, data: &[u8], stream: u64) -> Result<()> {
        if data.len() as u64 != chunk.len || self.hash.digest(data) != chunk.digest {
            return Err(ApfsError::CorruptedData(format!(
                "data stream {stream}: bytes {}-{} do not match their {:?} data hash",
                chunk.offset,
                chunk.end(),
                self.hash
            )));
        }
        Ok(())
    }

    /// Verify a whole stream held in memory, each block past the end of
    /// `data` zero-padded, as the hashes of decompressed data are computed.
    /// `data` must be exactly the stream's size, or zero padding could stand
    /// in for missing bytes.
    pub(crate) fn verify_buffer(&self, data: &[u8], stream: u64) -> Result<()> {
        if data.len() as u64 != self.size {
            return Err(ApfsError::CorruptedData(format!(
                "data stream {stream}: {} bytes to verify, but its hashes cover {} bytes",
                data.len(),
                self.size
            )));
        }
        let mut padded = Vec::new();
        for chunk in &self.chunks {
            // Only the last chunk runs past the data, by less than a block.
            let start = usize::try_from(chunk.offset).unwrap_or(usize::MAX);
            let end = usize::try_from(chunk.end()).unwrap_or(usize::MAX);
            match data.get(start..end) {
                Some(slice) => self.verify(chunk, slice, stream)?,
                None => {
                    let tail = data.get(start..).unwrap_or(&[]);
                    padded.clear();
                    padded.extend_from_slice(tail);
                    padded.resize(end - start, 0);
                    self.verify(chunk, &padded, stream)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
