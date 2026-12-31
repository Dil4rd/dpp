//! DMG reader implementation
//!
//! Provides streaming and full decompression of DMG disk images.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::adc::decode_adc_exact;
use crate::checksum::{extract_crc32, has_checksum, verify_crc32};
use crate::error::{DppError, Result};
use crate::format::{BlockRun, BlockType, KolyHeader, MishHeader, PartitionEntry};

/// Sector size in bytes
const SECTOR_SIZE: u64 = 512;

/// Read exactly `len` bytes into a fresh buffer, growing it as bytes arrive.
///
/// `len` is an untrusted size field (a `koly` length, a block run's
/// `compressed_length`). Sizing a `vec![0u8; len]` from it directly lets a
/// crafted value commit gigabytes before any byte is read; reading through
/// `take` bounds the allocation by the bytes actually present, so a too-large
/// length fails with `UnexpectedEof` once the input runs dry.
fn read_exact_bounded<R: Read>(reader: &mut R, len: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let got = reader.take(len).read_to_end(&mut buf)?;
    if got as u64 != len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("expected {len} bytes, found {got}"),
        ));
    }
    Ok(buf)
}

/// Convert a sector count to a byte length, failing instead of overflowing.
///
/// Sector numbers and counts come from the untrusted block map; multiplying by
/// `SECTOR_SIZE` unchecked panics in debug and wraps in release (which can slip
/// a bounds check and leave a later slice out of range).
fn sector_bytes(sectors: u64) -> Result<u64> {
    sectors.checked_mul(SECTOR_SIZE).ok_or_else(|| {
        DppError::InvalidBlockMap(format!("sector count {sectors} overflows a byte length"))
    })
}

/// Validate an `offset..offset+len` window against a buffer of `total` bytes.
///
/// Block-map offsets and lengths are untrusted, so a run can address past the
/// output buffer. Returning an error here turns what was an out-of-range slice
/// panic (in both debug and release) into a reported bad block map.
fn out_region(offset: u64, len: u64, total: usize) -> Result<std::ops::Range<usize>> {
    let start = usize::try_from(offset)
        .ok()
        .filter(|&s| s <= total)
        .ok_or_else(|| DppError::InvalidBlockMap(format!("block offset {offset} past output")))?;
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l <= total - start)
        .ok_or_else(|| DppError::InvalidBlockMap(format!("block length {len} past output")))?;
    Ok(start..start + len)
}

/// File offset of a block run's stored bytes, after checking that the run lies
/// inside the data fork.
///
/// A run's `compressed_offset` is relative to its partition's mish
/// `data_offset`, which is itself relative to the data fork.
///
/// `data_offset`, `compressed_offset` and `compressed_length` are untrusted.
/// Adding them to the data fork's offset unchecked panics in debug and wraps in
/// release, and a run outside the data fork would read the plist, the trailer
/// or another run's bytes.
fn run_source(koly: &KolyHeader, data_offset: u64, run: &BlockRun) -> Result<u64> {
    let fork_offset = data_offset.checked_add(run.compressed_offset);
    let inside = fork_offset
        .and_then(|start| start.checked_add(run.compressed_length))
        .is_some_and(|end| end <= koly.data_fork_length);
    match fork_offset.and_then(|start| koly.data_fork_offset.checked_add(start)) {
        Some(start) if inside => Ok(start),
        _ => Err(DppError::InvalidBlockMap(format!(
            "block run at data-fork offset {} + {} ({} bytes) lies outside the {}-byte data fork",
            data_offset, run.compressed_offset, run.compressed_length, koly.data_fork_length
        ))),
    }
}

/// Output window (byte offset, byte length) of a run that produces output,
/// checked against the partition and the output already produced.
///
/// Runs must lie inside the partition and come in order without overlapping.
/// A run starting before `produced` would make a streaming writer put its bytes
/// at the wrong offset, and one past the partition would let a tiny image
/// declare an unbounded amount of output.
fn run_window(run: &BlockRun, partition_sectors: u64, produced: u64) -> Result<(u64, u64)> {
    let inside = run
        .sector_number
        .checked_add(run.sector_count)
        .is_some_and(|end| end <= partition_sectors);
    if !inside {
        return Err(DppError::InvalidBlockMap(format!(
            "block run at sector {} ({} sectors) lies outside the {partition_sectors}-sector partition",
            run.sector_number, run.sector_count
        )));
    }
    let offset = sector_bytes(run.sector_number)?;
    if offset < produced {
        return Err(DppError::InvalidBlockMap(format!(
            "block run at byte {offset} overlaps output already produced up to byte {produced}"
        )));
    }
    Ok((offset, sector_bytes(run.sector_count)?))
}

// Codec knowledge lives here: `BlockType::is_compressed` says which runs are
// decoded, and `decode_run` decodes them. Every read path, sequential and
// parallel, classifies runs with the first and decodes compressed runs with the
// second, so a new codec touches only these two matches.

impl BlockType {
    /// Whether a run of this type stores compressed bytes that must be decoded.
    fn is_compressed(self) -> bool {
        match self {
            BlockType::Zlib
            | BlockType::Bzip2
            | BlockType::Lzfse
            | BlockType::Xz
            | BlockType::Adc => true,
            BlockType::ZeroFill
            | BlockType::Raw
            | BlockType::Ignore
            | BlockType::Comment
            | BlockType::End => false,
        }
    }
}

/// Decode one run's stored bytes into `output`, its full uncompressed window.
///
/// Compressed runs must fill `output` exactly. Raw and Ignore runs copy what
/// they store and leave the rest of `output` as it is (only the parallel
/// in-memory path buffers them; the others read them straight to the output);
/// ZeroFill, Comment and End store nothing and write nothing.
fn decode_run(block_type: BlockType, stored: &[u8], output: &mut [u8]) -> Result<()> {
    match block_type {
        BlockType::Zlib => {
            decode_exact(&mut flate2::read::ZlibDecoder::new(stored), output, "zlib")
        }
        BlockType::Bzip2 => decode_exact(&mut bzip2::read::BzDecoder::new(stored), output, "bzip2"),
        BlockType::Lzfse => decode_lzfse_exact(stored, output),
        BlockType::Xz => decode_exact(&mut lzma_rust2::XzReader::new(stored, false), output, "xz"),
        BlockType::Adc => decode_adc_exact(stored, output),
        BlockType::Raw | BlockType::Ignore => {
            let copy_len = stored.len().min(output.len());
            output[..copy_len].copy_from_slice(&stored[..copy_len]);
            Ok(())
        }
        BlockType::ZeroFill | BlockType::Comment | BlockType::End => Ok(()),
    }
}

/// Whether a run carries stored bytes that must be read from the data fork.
fn has_stored_data(run: &BlockRun) -> bool {
    match run.block_type {
        BlockType::Raw | BlockType::Ignore => run.compressed_length > 0,
        other => other.is_compressed(),
    }
}

/// Upper bound on a single block run's uncompressed size.
///
/// Real UDIF chunks are at most a couple of MiB. In the streaming paths there
/// is no full-partition buffer to clamp a block against, so this bounds the
/// per-block decode buffer that would otherwise be sized straight from an
/// untrusted sector count. Every path applies it to compressed runs, so an
/// image decodes the same in memory as streamed. ZeroFill, Ignore and Raw runs
/// are not decoded and are not capped.
const MAX_BLOCK_BYTES: u64 = 64 * 1024 * 1024;

/// Length of a per-block decode buffer, rejecting an implausible block size.
fn block_buf_len(out_size: u64) -> Result<usize> {
    if out_size > MAX_BLOCK_BYTES {
        return Err(DppError::InvalidBlockMap(format!(
            "block run uncompressed size {out_size} exceeds the {MAX_BLOCK_BYTES}-byte limit"
        )));
    }
    Ok(out_size as usize)
}

/// Apply the [`MAX_BLOCK_BYTES`] cap to a run that is decoded.
fn check_block_size(run: &BlockRun, out_size: u64) -> Result<()> {
    if run.block_type.is_compressed() {
        block_buf_len(out_size).map(drop)
    } else {
        Ok(())
    }
}

/// Fixed scratch buffer size used when stream-copying uncompressed runs in
/// [`DmgReader::decompress_all_to`].
const RAW_COPY_BUF_BYTES: usize = 64 * 1024;

/// Copy exactly `len` bytes from `reader` to `writer` through `buf`, so large
/// uncompressed runs never allocate proportionally to their length.
fn copy_exact<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    mut len: u64,
    buf: &mut [u8],
) -> Result<()> {
    while len > 0 {
        let chunk = len.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..chunk])?;
        writer.write_all(&buf[..chunk])?;
        len -= chunk as u64;
    }
    Ok(())
}

/// Write `n` zero bytes in bounded chunks, so an untrusted gap or block size is
/// not turned into an `n`-byte allocation up front.
fn write_zeros<W: Write>(writer: &mut W, mut n: u64) -> Result<()> {
    let zeros = [0u8; 8192];
    while n > 0 {
        let chunk = n.min(zeros.len() as u64) as usize;
        writer.write_all(&zeros[..chunk])?;
        n -= chunk as u64;
    }
    Ok(())
}

/// Read from a decoder until the buffer is full or EOF.
/// Unlike `read()`, this loops to handle decoders that return partial data.
///
/// PROVISIONAL(anomaly-channel): an over-long decode is truncated silently. The
/// truncation is necessary; the silence is not.
pub(crate) fn read_full<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..])? {
            0 => break, // EOF
            n => total += n,
        }
    }
    Ok(total)
}

/// Fill `buf` from a decoder, failing if it yields fewer bytes than the block
/// map declared. Zeroing the rest would pass off padding as recovered data.
///
/// PROVISIONAL(anomaly-channel): should become a reported partial recovery.
pub(crate) fn decode_exact<R: Read>(reader: &mut R, buf: &mut [u8], format: &str) -> Result<()> {
    let decoded = read_full(reader, buf)?;
    if decoded != buf.len() {
        return Err(DppError::Decompression(format!(
            "{format} decoded {decoded} bytes, expected {}",
            buf.len()
        )));
    }
    Ok(())
}

/// Decode an LZFSE block, failing if its length disagrees with the block map.
///
/// PROVISIONAL(anomaly-channel): should become a reported partial recovery.
///
/// Decodes straight into `buf`, then probes for one more byte, so a stream that
/// inflates past the declared size is rejected after a single extra byte.
/// Decoding the whole stream first let a few hundred KiB of input inflate to
/// gigabytes before the length check ran.
fn decode_lzfse_exact(compressed: &[u8], buf: &mut [u8]) -> Result<()> {
    thread_local! {
        // The ring decoder allocates sizeable ring buffers; reusing one per
        // thread keeps that cost out of every block.
        static DECODER: std::cell::RefCell<lzfse_rust::LzfseRingDecoder> =
            std::cell::RefCell::default();
    }
    let lzfse_err = |e: std::io::Error| DppError::Decompression(format!("LZFSE: {e}"));
    DECODER.with_borrow_mut(|decoder| {
        let mut reader = decoder.reader_bytes(compressed);
        let n = read_full(&mut reader, buf).map_err(lzfse_err)?;
        if n != buf.len() {
            return Err(DppError::Decompression(format!(
                "lzfse decoded {n} bytes, expected {}",
                buf.len()
            )));
        }
        if read_full(&mut reader, &mut [0u8; 1]).map_err(lzfse_err)? != 0 {
            return Err(DppError::Decompression(format!(
                "lzfse decoded more than the expected {} bytes",
                buf.len()
            )));
        }
        Ok(())
    })
}

/// Allocate the zeroed output buffer for a whole partition or image.
///
/// `len` comes from untrusted sector counts. `vec![0; len]` aborts the process
/// when the allocation fails, so a crafted size could kill the caller even with
/// no in-memory limit set. Probing with `try_reserve_exact` turns that failure
/// into an error. The probe is then dropped and the buffer allocated zeroed,
/// rather than filled by `resize`, so regions no block run writes (ZeroFill,
/// gaps) stay untouched pages instead of being committed by a memset.
fn zeroed_output(len: usize) -> Result<Vec<u8>> {
    let mut probe: Vec<u8> = Vec::new();
    probe.try_reserve_exact(len).map_err(|e| {
        DppError::Io(std::io::Error::new(
            std::io::ErrorKind::OutOfMemory,
            format!("cannot allocate {len} bytes for the decompressed output: {e}"),
        ))
    })?;
    drop(probe);
    Ok(vec![0u8; len])
}

/// Default for [`DmgReaderOptions::max_in_memory`]: generous for real
/// partitions, but far below a crafted `sector_count` that would otherwise
/// drive a huge allocation.
pub const DEFAULT_MAX_IN_MEMORY: u64 = 4 << 30; // 4 GiB

/// Default for [`DmgReaderOptions::max_output`]: far above any real disk image
/// partition, but it stops a few bytes of crafted block map from making the
/// streaming methods write terabytes.
pub const DEFAULT_MAX_OUTPUT: u64 = 64 << 30; // 64 GiB

/// Default for [`DmgReaderOptions::max_plist_bytes`]: the XML plist size limit.
///
/// The parsed plist is held as a tree that costs about 30 times its input in
/// memory, so this limit bounds the plist's memory at roughly 240 MiB. Real
/// plists are 11 to 65 KiB (the fixtures in `tests/`), so 8 MiB leaves a wide
/// margin. Raise it only for images with unusually large plists.
pub const DEFAULT_MAX_PLIST_BYTES: u64 = 8 << 20; // 8 MiB

/// Options for DMG reader
#[derive(Debug, Clone)]
pub struct DmgReaderOptions {
    /// Whether to verify checksums when opening the DMG
    pub verify_checksums: bool,
    /// Largest decompressed partition the Vec-returning `decompress_*` methods
    /// will assemble in memory. Defaults to [`DEFAULT_MAX_IN_MEMORY`]; `None`
    /// disables the limit. The streaming `*_to` methods ignore it.
    pub max_in_memory: Option<u64>,
    /// Largest partition or image the streaming `*_to` methods will write,
    /// checked against its declared size before anything is written.
    /// Defaults to [`DEFAULT_MAX_OUTPUT`]; `None` disables the limit.
    pub max_output: Option<u64>,
    /// Largest XML plist the reader will parse, in bytes. The parsed tree costs
    /// about 30 times this in memory. Defaults to [`DEFAULT_MAX_PLIST_BYTES`];
    /// `None` disables the limit. Exceeding it fails `open` with
    /// [`DppError::PlistTooLarge`], before the plist is read.
    pub max_plist_bytes: Option<u64>,
}

impl Default for DmgReaderOptions {
    fn default() -> Self {
        Self {
            verify_checksums: true,
            max_in_memory: Some(DEFAULT_MAX_IN_MEMORY),
            max_output: Some(DEFAULT_MAX_OUTPUT),
            max_plist_bytes: Some(DEFAULT_MAX_PLIST_BYTES),
        }
    }
}

/// DMG reader for parsing and extracting disk images
pub struct DmgReader<R> {
    reader: R,
    koly: KolyHeader,
    partitions: Vec<PartitionEntry>,
    max_in_memory: Option<u64>,
    max_output: Option<u64>,
}

impl<R: Read + Seek> DmgReader<R> {
    /// Create a new DMG reader with default options (checksum verification enabled)
    pub fn new(reader: R) -> Result<Self> {
        Self::with_options(reader, DmgReaderOptions::default())
    }

    /// Create a new DMG reader with custom options
    pub fn with_options(mut reader: R, options: DmgReaderOptions) -> Result<Self> {
        // Read koly header
        let koly = KolyHeader::read(&mut reader)?;

        // Verify data fork checksum if enabled
        if options.verify_checksums {
            Self::verify_data_fork_checksum(&mut reader, &koly)?;
        }

        // Read and parse plist. Check its declared length before reading it.
        if let Some(limit) = options.max_plist_bytes
            && koly.plist_length > limit
        {
            return Err(DppError::PlistTooLarge {
                size: koly.plist_length,
                limit,
            });
        }
        reader.seek(SeekFrom::Start(koly.plist_offset))?;
        let plist_data = read_exact_bounded(&mut reader, koly.plist_length)?;

        let partitions = parse_plist(&plist_data)?;

        // Verify master checksum (CRC32 of all mish checksums)
        if options.verify_checksums {
            Self::verify_master_checksum(&koly, &partitions)?;
        }

        Ok(DmgReader {
            reader,
            koly,
            partitions,
            max_in_memory: options.max_in_memory,
            max_output: options.max_output,
        })
    }

    /// Error if assembling `bytes` in memory would exceed the configured limit.
    fn enforce_in_memory_limit(&self, bytes: u64) -> Result<()> {
        if let Some(limit) = self.max_in_memory
            && bytes > limit
        {
            return Err(DppError::OutputTooLarge { size: bytes, limit });
        }
        Ok(())
    }

    /// Error if streaming `bytes` would exceed the configured output limit.
    fn enforce_output_limit(&self, bytes: u64) -> Result<()> {
        if let Some(limit) = self.max_output
            && bytes > limit
        {
            return Err(DppError::OutputTooLarge { size: bytes, limit });
        }
        Ok(())
    }

    /// Seek to a run's stored bytes in a partition whose mish `data_offset`
    /// is given, after checking that they lie inside the data fork.
    fn seek_to_run(&mut self, data_offset: u64, run: &BlockRun) -> Result<()> {
        self.reader
            .seek(SeekFrom::Start(run_source(&self.koly, data_offset, run)?))?;
        Ok(())
    }

    /// Read a run's stored bytes into a buffer that grows as they arrive.
    fn read_stored(&mut self, data_offset: u64, run: &BlockRun) -> Result<Vec<u8>> {
        self.seek_to_run(data_offset, run)?;
        Ok(read_exact_bounded(&mut self.reader, run.compressed_length)?)
    }

    /// Verify the data fork checksum.
    ///
    /// The CRC is computed over fixed-size reads, so verifying a large image
    /// does not hold its whole data fork in memory.
    fn verify_data_fork_checksum(reader: &mut R, koly: &KolyHeader) -> Result<()> {
        // Skip if no checksum is set; this also rules out anything but CRC32.
        if !has_checksum(koly.data_checksum_type, &koly.data_checksum) {
            return Ok(());
        }

        reader.seek(SeekFrom::Start(koly.data_fork_offset))?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut left = koly.data_fork_length;
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..n])?;
            hasher.update(&buf[..n]);
            left -= n as u64;
        }

        let expected = extract_crc32(&koly.data_checksum);
        let actual = hasher.finalize();
        if expected != actual {
            return Err(DppError::ChecksumMismatch { expected, actual });
        }
        Ok(())
    }

    /// Verify the master checksum (CRC32 of all mish checksums concatenated)
    fn verify_master_checksum(koly: &KolyHeader, partitions: &[PartitionEntry]) -> Result<()> {
        // Skip if no checksum is set
        if !has_checksum(koly.master_checksum_type, &koly.master_checksum) {
            return Ok(());
        }

        // Concatenate all mish checksums
        let mut all_checksums = Vec::new();
        for partition in partitions {
            // Each mish checksum is the first 4 bytes of the 128-byte array
            all_checksums.extend_from_slice(&partition.block_map.checksum[..4]);
        }

        // Verify master checksum
        verify_crc32(
            koly.master_checksum_type,
            &koly.master_checksum,
            &all_checksums,
        )
        .map_err(|(expected, actual)| DppError::ChecksumMismatch { expected, actual })
    }

    /// Get the koly header
    pub fn koly(&self) -> &KolyHeader {
        &self.koly
    }

    /// Get all partitions
    pub fn partitions(&self) -> &[PartitionEntry] {
        &self.partitions
    }

    /// Get partition by name
    pub fn partition(&self, name: &str) -> Option<&PartitionEntry> {
        self.partitions.iter().find(|p| p.name == name)
    }

    /// List all partition names
    pub fn list_partitions(&self) -> Vec<&str> {
        self.partitions.iter().map(|p| p.name.as_str()).collect()
    }

    /// Get DMG statistics
    pub fn stats(&self) -> DmgStats {
        // Saturating: these sizes come from the untrusted block map, and a
        // wrapped total could pass a caller's size check.
        let total_sectors = self
            .partitions
            .iter()
            .fold(0u64, |acc, p| acc.saturating_add(p.block_map.sector_count));
        let total_compressed = self.partitions.iter().fold(0u64, |acc, p| {
            acc.saturating_add(p.block_map.compressed_size())
        });

        DmgStats {
            version: self.koly.version,
            sector_count: self.koly.sector_count,
            partition_count: self.partitions.len(),
            total_uncompressed: total_sectors.saturating_mul(SECTOR_SIZE),
            total_compressed,
            data_fork_length: self.koly.data_fork_length,
        }
    }

    /// Look up a partition by ID.
    fn find_partition(&self, partition_id: i32) -> Result<PartitionEntry> {
        self.partitions
            .iter()
            .find(|p| p.id == partition_id)
            .cloned()
            .ok_or_else(|| DppError::FileNotFound(format!("partition {}", partition_id)))
    }

    /// Validate a partition's block map for the in-memory and parallel paths,
    /// without reading or allocating, and list the runs that carry stored bytes
    /// with their output window (byte offset, byte length).
    ///
    /// Runs must lie inside the partition and the data fork, come in order
    /// without overlapping, store no more in total than the data fork holds,
    /// and an uncompressed run must not store more than it declares.
    fn plan_stored_runs<'p>(
        &self,
        partition: &'p PartitionEntry,
    ) -> Result<Vec<(&'p BlockRun, u64, u64)>> {
        let partition_sectors = partition.block_map.sector_count;
        let mut runs = Vec::with_capacity(partition.block_map.block_runs.len());
        let mut produced = 0u64;
        let mut stored = 0u64;
        for block_run in &partition.block_map.block_runs {
            if matches!(block_run.block_type, BlockType::Comment | BlockType::End) {
                continue;
            }
            let (out_offset, out_size) = run_window(block_run, partition_sectors, produced)?;
            check_block_size(block_run, out_size)?;
            // Cannot overflow: run_window keeps the run inside the partition.
            produced = out_offset + out_size;
            if !has_stored_data(block_run) {
                continue;
            }
            if !block_run.block_type.is_compressed() && block_run.compressed_length > out_size {
                return Err(DppError::InvalidBlockMap(format!(
                    "block run stores {} bytes but declares only {out_size}",
                    block_run.compressed_length
                )));
            }
            run_source(&self.koly, partition.block_map.data_offset, block_run)?;
            stored = stored
                .checked_add(block_run.compressed_length)
                .filter(|&s| s <= self.koly.data_fork_length)
                .ok_or_else(|| {
                    DppError::InvalidBlockMap(format!(
                        "partition {}'s block runs store more than the {}-byte data fork",
                        partition.id, self.koly.data_fork_length
                    ))
                })?;
            runs.push((block_run, out_offset, out_size));
        }
        Ok(runs)
    }

    /// Decompress a specific partition to raw disk data.
    ///
    /// The block map is validated first, without allocating: runs must lie
    /// inside the partition and the data fork, come in order without
    /// overlapping, and store no more in total than the data fork holds.
    pub fn decompress_partition(&mut self, partition_id: i32) -> Result<Vec<u8>> {
        let partition = self.find_partition(partition_id)?;
        let total_bytes = sector_bytes(partition.block_map.sector_count)?;
        self.enforce_in_memory_limit(total_bytes)?;
        let total_size = usize::try_from(total_bytes).map_err(|_| {
            DppError::InvalidBlockMap("partition size exceeds this platform's address space".into())
        })?;
        let runs = self.plan_stored_runs(&partition)?;
        let mut output = zeroed_output(total_size)?;

        for (block_run, out_offset, out_size) in runs {
            match block_run.block_type {
                BlockType::Raw | BlockType::Ignore => {
                    self.seek_to_run(partition.block_map.data_offset, block_run)?;
                    // Read only compressed_length bytes (actual stored size)
                    // remaining bytes in the sector stay zero-filled
                    let region = out_region(out_offset, block_run.compressed_length, output.len())?;
                    self.reader.read_exact(&mut output[region])?;
                }
                codec => {
                    let stored = self.read_stored(partition.block_map.data_offset, block_run)?;
                    let region = out_region(out_offset, out_size, output.len())?;
                    decode_run(codec, &stored, &mut output[region])?;
                }
            }
        }

        Ok(output)
    }

    /// Decompress a partition and stream to a writer block-by-block.
    /// Only uses ~block_size memory per block instead of buffering the full partition.
    /// Integrity is ensured by koly checksums verified on open.
    /// Returns the total number of bytes written.
    pub fn decompress_partition_to<W: Write>(
        &mut self,
        partition_id: i32,
        writer: &mut W,
    ) -> Result<u64> {
        let partition = self.find_partition(partition_id)?;

        let partition_sectors = partition.block_map.sector_count;
        let block_size = sector_bytes(partition_sectors)?;
        // Every run is checked to lie inside the partition, so the declared
        // size bounds what is written; check it before writing anything.
        self.enforce_output_limit(block_size)?;
        let mut bytes_written = 0u64;
        let mut stored_bytes = 0u64;

        for block_run in &partition.block_map.block_runs {
            if matches!(block_run.block_type, BlockType::Comment | BlockType::End) {
                continue;
            }
            let (out_offset, out_size) = run_window(block_run, partition_sectors, bytes_written)?;
            if has_stored_data(block_run) {
                stored_bytes = stored_bytes
                    .checked_add(block_run.compressed_length)
                    .filter(|&s| s <= self.koly.data_fork_length)
                    .ok_or_else(|| {
                        DppError::InvalidBlockMap(format!(
                            "partition {}'s block runs store more than the {}-byte data fork",
                            partition.id, self.koly.data_fork_length
                        ))
                    })?;
            }

            // Emit zero padding if there's a gap between the current position and this block
            if out_offset > bytes_written {
                let gap = out_offset - bytes_written;
                write_zeros(writer, gap)?;
                bytes_written += gap;
            }

            match block_run.block_type {
                BlockType::ZeroFill => {
                    write_zeros(writer, out_size)?;
                    bytes_written += out_size;
                }
                BlockType::Raw | BlockType::Ignore => {
                    if block_run.compressed_length > 0 {
                        // PROVISIONAL(anomaly-channel): the zeroed remainder
                        // below is indistinguishable from recovered data.
                        let remaining = out_size
                            .checked_sub(block_run.compressed_length)
                            .ok_or_else(|| {
                                DppError::InvalidBlockMap(format!(
                                    "block run stores {} bytes but declares only {}",
                                    block_run.compressed_length, out_size
                                ))
                            })?;
                        let buf = self.read_stored(partition.block_map.data_offset, block_run)?;
                        writer.write_all(&buf)?;
                        bytes_written += block_run.compressed_length;
                        if remaining > 0 {
                            write_zeros(writer, remaining)?;
                            bytes_written += remaining;
                        }
                    } else {
                        write_zeros(writer, out_size)?;
                        bytes_written += out_size;
                    }
                }
                BlockType::Comment | BlockType::End => {
                    // No data
                }
                codec => {
                    let stored = self.read_stored(partition.block_map.data_offset, block_run)?;
                    let mut block = vec![0u8; block_buf_len(out_size)?];
                    decode_run(codec, &stored, &mut block)?;
                    writer.write_all(&block)?;
                    bytes_written += out_size;
                }
            }
        }

        // Pad to full partition size if needed
        if bytes_written < block_size {
            let remaining = block_size - bytes_written;
            write_zeros(writer, remaining)?;
            bytes_written += remaining;
        }

        Ok(bytes_written)
    }

    /// Decompress the main HFS+ partition (largest one)
    pub fn decompress_main_partition(&mut self) -> Result<Vec<u8>> {
        let id = self.main_partition_id()?;
        self.decompress_partition(id)
    }

    /// Stream the main HFS+/APFS partition to a writer.
    pub fn decompress_main_partition_to<W: Write>(&mut self, writer: &mut W) -> Result<u64> {
        let id = self.main_partition_id()?;
        self.decompress_partition_to(id, writer)
    }

    /// Find the partition ID of the main HFS+/APFS partition.
    pub fn main_partition_id(&self) -> Result<i32> {
        let partition = self
            .partitions
            .iter()
            .filter(|p| {
                p.name.contains("Apple_HFS")
                    || p.name.contains("Apple_HFSX")
                    || p.name.contains("Apple_APFS")
            })
            .max_by_key(|p| p.block_map.sector_count)
            .or_else(|| {
                self.partitions
                    .iter()
                    .max_by_key(|p| p.block_map.sector_count)
            })
            .ok_or_else(|| DppError::FileNotFound("no partitions found".into()))?;
        Ok(partition.id)
    }

    /// Find the partition ID of the main HFS+/HFSX partition (excludes APFS).
    /// Returns `Err(FileNotFound)` if no HFS-compatible partition exists.
    pub fn hfs_partition_id(&self) -> Result<i32> {
        let partition = self
            .partitions
            .iter()
            .filter(|p| p.name.contains("Apple_HFS") || p.name.contains("Apple_HFSX"))
            .max_by_key(|p| p.block_map.sector_count)
            .ok_or_else(|| DppError::FileNotFound("no HFS+/HFSX partition found".into()))?;
        Ok(partition.id)
    }

    /// Sectors the whole image spans: the furthest `first_sector +
    /// sector_count` of any partition.
    ///
    /// Sized from the partitions rather than the koly `sector_count`, an
    /// untrusted header field that is not needed to place them.
    fn image_sectors(&self) -> Result<u64> {
        self.partitions.iter().try_fold(0u64, |end, p| {
            let map = &p.block_map;
            map.first_sector
                .checked_add(map.sector_count)
                .map(|e| end.max(e))
                .ok_or_else(|| {
                    DppError::InvalidBlockMap(format!(
                        "partition {} extends past the largest sector number",
                        p.id
                    ))
                })
        })
    }

    /// Decompress all partitions into a single raw disk image.
    ///
    /// The image is sized to cover every partition, and is subject to the
    /// in-memory limit. An image whose partitions cover no sectors is an error.
    pub fn decompress_all(&mut self) -> Result<Vec<u8>> {
        let total_sectors = self.image_sectors()?;
        if total_sectors == 0 {
            return Err(DppError::InvalidBlockMap(
                "no partition covers any sectors".into(),
            ));
        }
        let total_bytes = sector_bytes(total_sectors)?;
        self.enforce_in_memory_limit(total_bytes)?;
        let total_size = usize::try_from(total_bytes).map_err(|_| {
            DppError::InvalidBlockMap("image size exceeds this platform's address space".into())
        })?;
        let mut output = zeroed_output(total_size)?;
        let mut decoded_bytes = 0u64;
        let mut stored_bytes = 0u64;

        for partition in self.partitions.clone() {
            let mut partition_produced = 0u64;
            for block_run in &partition.block_map.block_runs {
                if matches!(block_run.block_type, BlockType::Comment | BlockType::End) {
                    continue;
                }
                // A wild sector number/count is treated as an out-of-bounds
                // block and skipped (this image is a best-effort assembly), not
                // an error -- but the arithmetic must not overflow first.
                let Some(run_offset) = block_run.sector_number.checked_mul(SECTOR_SIZE) else {
                    continue;
                };
                let Some(out_offset) = partition
                    .block_map
                    .first_sector
                    .checked_add(block_run.sector_number)
                    .and_then(|s| s.checked_mul(SECTOR_SIZE))
                else {
                    continue;
                };
                let Some(out_size) = block_run.sector_count.checked_mul(SECTOR_SIZE) else {
                    continue;
                };
                check_block_size(block_run, out_size)?;
                if matches!(block_run.block_type, BlockType::Raw | BlockType::Ignore)
                    && block_run.compressed_length > out_size
                {
                    return Err(DppError::InvalidBlockMap(format!(
                        "block run stores {} bytes but declares only {out_size}",
                        block_run.compressed_length
                    )));
                }
                let Ok(region) = out_region(out_offset, out_size, output.len()) else {
                    continue;
                };
                if run_offset < partition_produced {
                    return Err(DppError::InvalidBlockMap(format!(
                        "block run at byte {run_offset} overlaps output already produced up to byte {partition_produced}"
                    )));
                }
                partition_produced = run_offset.checked_add(out_size).ok_or_else(|| {
                    DppError::InvalidBlockMap("block run overflows partition offset".into())
                })?;
                if has_stored_data(block_run) {
                    stored_bytes = stored_bytes
                        .checked_add(block_run.compressed_length)
                        .filter(|&s| s <= self.koly.data_fork_length)
                        .ok_or_else(|| {
                            DppError::InvalidBlockMap(format!(
                                "image block runs store more than the {}-byte data fork",
                                self.koly.data_fork_length
                            ))
                        })?;
                }

                match block_run.block_type {
                    BlockType::ZeroFill => {}
                    BlockType::Raw | BlockType::Ignore => {
                        if block_run.compressed_length > 0 {
                            decoded_bytes = decoded_bytes
                                .checked_add(block_run.compressed_length)
                                .filter(|&d| d <= total_bytes)
                                .ok_or_else(|| {
                                    DppError::InvalidBlockMap(format!(
                                        "image decodes more than its {total_bytes}-byte size"
                                    ))
                                })?;
                            let raw_region =
                                out_region(out_offset, block_run.compressed_length, output.len())?;
                            self.seek_to_run(partition.block_map.data_offset, block_run)?;
                            self.reader.read_exact(&mut output[raw_region])?;
                        }
                    }
                    BlockType::Comment | BlockType::End => {}
                    codec => {
                        decoded_bytes = decoded_bytes
                            .checked_add(out_size)
                            .filter(|&d| d <= total_bytes)
                            .ok_or_else(|| {
                                DppError::InvalidBlockMap(format!(
                                    "image decodes more than its {total_bytes}-byte size"
                                ))
                            })?;
                        let stored =
                            self.read_stored(partition.block_map.data_offset, block_run)?;
                        decode_run(codec, &stored, &mut output[region])?;
                    }
                }
            }
        }

        Ok(output)
    }

    /// Decompress all partitions into a single raw disk image streamed to a
    /// seekable writer.
    ///
    /// The image is sized to cover every partition (as in
    /// [`Self::decompress_all`]) and is subject to `max_output`, not
    /// `max_in_memory`. An image whose partitions cover no sectors is an error.
    ///
    /// Peak memory is bounded by a single compressed block (at most 64 MiB) or
    /// a 64 KiB copy buffer for uncompressed runs.
    ///
    /// `writer` is expected to be empty or zeroed from its current position:
    /// `ZeroFill` runs, inter-partition gaps, and short `Raw`/`Ignore` tails
    /// rely on sparse seeking rather than overwriting pre-existing bytes.
    /// On success, the writer is positioned `total_bytes` past its starting
    /// offset and `total_bytes` is returned.
    pub fn decompress_all_to<W: Write + Seek>(&mut self, writer: &mut W) -> Result<u64> {
        let total_sectors = self.image_sectors()?;
        if total_sectors == 0 {
            return Err(DppError::InvalidBlockMap(
                "no partition covers any sectors".into(),
            ));
        }
        let total_bytes = sector_bytes(total_sectors)?;
        self.enforce_output_limit(total_bytes)?;
        let base_pos = writer.stream_position()?;
        let end_pos = base_pos.checked_add(total_bytes).ok_or_else(|| {
            DppError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "writer position plus image size overflows u64",
            ))
        })?;

        let mut writer_pos = base_pos;
        let mut max_end = 0u64;
        let mut decoded_bytes = 0u64;
        let mut stored_bytes = 0u64;
        let mut decode_buf: Vec<u8> = Vec::new();
        let mut copy_buf: Vec<u8> = Vec::new();

        for partition in self.partitions.clone() {
            let mut partition_produced = 0u64;
            for block_run in &partition.block_map.block_runs {
                if matches!(block_run.block_type, BlockType::Comment | BlockType::End) {
                    continue;
                }
                // Match `decompress_all`: a wild sector number/count is treated
                // as an out-of-bounds block and skipped, without overflowing.
                let Some(run_offset) = block_run.sector_number.checked_mul(SECTOR_SIZE) else {
                    continue;
                };
                let Some(out_offset) = partition
                    .block_map
                    .first_sector
                    .checked_add(block_run.sector_number)
                    .and_then(|s| s.checked_mul(SECTOR_SIZE))
                else {
                    continue;
                };
                let Some(out_size) = block_run.sector_count.checked_mul(SECTOR_SIZE) else {
                    continue;
                };
                check_block_size(block_run, out_size)?;
                if matches!(block_run.block_type, BlockType::Raw | BlockType::Ignore)
                    && block_run.compressed_length > out_size
                {
                    return Err(DppError::InvalidBlockMap(format!(
                        "block run stores {} bytes but declares only {out_size}",
                        block_run.compressed_length
                    )));
                }
                if !out_offset
                    .checked_add(out_size)
                    .is_some_and(|end| end <= total_bytes)
                {
                    continue;
                }
                if run_offset < partition_produced {
                    return Err(DppError::InvalidBlockMap(format!(
                        "block run at byte {run_offset} overlaps output already produced up to byte {partition_produced}"
                    )));
                }
                partition_produced = run_offset.checked_add(out_size).ok_or_else(|| {
                    DppError::InvalidBlockMap("block run overflows partition offset".into())
                })?;
                if has_stored_data(block_run) {
                    stored_bytes = stored_bytes
                        .checked_add(block_run.compressed_length)
                        .filter(|&s| s <= self.koly.data_fork_length)
                        .ok_or_else(|| {
                            DppError::InvalidBlockMap(format!(
                                "image block runs store more than the {}-byte data fork",
                                self.koly.data_fork_length
                            ))
                        })?;
                }

                match block_run.block_type {
                    BlockType::ZeroFill => {}
                    BlockType::Raw | BlockType::Ignore => {
                        let raw_len = block_run.compressed_length;
                        if raw_len > 0 {
                            decoded_bytes = decoded_bytes
                                .checked_add(raw_len)
                                .filter(|&d| d <= total_bytes)
                                .ok_or_else(|| {
                                    DppError::InvalidBlockMap(format!(
                                        "image decodes more than its {total_bytes}-byte size"
                                    ))
                                })?;
                            // `seek_to_run` checks data-fork bounds without
                            // loading an uncapped raw/ignore run into memory.
                            self.seek_to_run(partition.block_map.data_offset, block_run)?;
                            let target = base_pos + out_offset;
                            if writer_pos != target {
                                writer.seek(SeekFrom::Start(target))?;
                                writer_pos = target;
                            }
                            if copy_buf.is_empty() {
                                copy_buf.resize(RAW_COPY_BUF_BYTES, 0);
                            }
                            copy_exact(&mut self.reader, writer, raw_len, &mut copy_buf)?;
                            writer_pos += raw_len;
                            max_end = max_end.max(out_offset + raw_len);
                        }
                    }
                    BlockType::Comment | BlockType::End => {}
                    codec => {
                        decoded_bytes = decoded_bytes
                            .checked_add(out_size)
                            .filter(|&d| d <= total_bytes)
                            .ok_or_else(|| {
                                DppError::InvalidBlockMap(format!(
                                    "image decodes more than its {total_bytes}-byte size"
                                ))
                            })?;
                        let stored =
                            self.read_stored(partition.block_map.data_offset, block_run)?;
                        let out_len = block_buf_len(out_size)?;
                        decode_buf.resize(out_len, 0);
                        decode_run(codec, &stored, &mut decode_buf[..out_len])?;
                        if out_len > 0 {
                            let target = base_pos + out_offset;
                            if writer_pos != target {
                                writer.seek(SeekFrom::Start(target))?;
                                writer_pos = target;
                            }
                            writer.write_all(&decode_buf[..out_len])?;
                            writer_pos += out_size;
                            max_end = max_end.max(out_offset + out_size);
                        }
                    }
                }
            }
        }

        if max_end < total_bytes {
            let last = base_pos + (total_bytes - 1);
            if writer_pos != last {
                writer.seek(SeekFrom::Start(last))?;
            }
            writer.write_all(&[0u8; 1])?;
        } else if writer_pos != end_pos {
            writer.seek(SeekFrom::Start(end_pos))?;
        }

        Ok(total_bytes)
    }

    /// Decompress a specific partition to raw disk data.
    ///
    /// Automatically uses parallel decompression when the `parallel` feature
    /// is enabled.
    pub fn decompress_partition_auto(&mut self, partition_id: i32) -> Result<Vec<u8>> {
        #[cfg(feature = "parallel")]
        {
            self.decompress_partition_parallel(partition_id)
        }
        #[cfg(not(feature = "parallel"))]
        {
            self.decompress_partition(partition_id)
        }
    }

    /// Decompress the main HFS+ partition using auto-selected strategy.
    pub fn decompress_main_partition_auto(&mut self) -> Result<Vec<u8>> {
        let id = self.main_partition_id()?;
        self.decompress_partition_auto(id)
    }

    /// Stream a partition to a writer, decoding in parallel when the
    /// `parallel` feature is enabled.
    ///
    /// Either way the partition is streamed, never assembled in memory: peak
    /// memory is bounded by a block (sequential) or a batch of about 64 MiB
    /// (parallel). The output is bounded by `max_output`, not `max_in_memory`.
    pub fn decompress_partition_to_auto<W: Write>(
        &mut self,
        partition_id: i32,
        writer: &mut W,
    ) -> Result<u64> {
        #[cfg(feature = "parallel")]
        {
            self.decompress_partition_to_parallel(partition_id, writer)
        }
        #[cfg(not(feature = "parallel"))]
        {
            self.decompress_partition_to(partition_id, writer)
        }
    }

    /// Stream the main HFS+/APFS partition to a writer, using auto-selected
    /// strategy. See [`Self::decompress_partition_to_auto`].
    pub fn decompress_main_partition_to_auto<W: Write>(&mut self, writer: &mut W) -> Result<u64> {
        let id = self.main_partition_id()?;
        self.decompress_partition_to_auto(id, writer)
    }

    /// Get info about block compression types used
    pub fn compression_info(&self) -> CompressionInfo {
        let mut info = CompressionInfo::default();

        for partition in &self.partitions {
            for block_run in &partition.block_map.block_runs {
                match block_run.block_type {
                    BlockType::ZeroFill => info.zero_fill_blocks += 1,
                    BlockType::Raw => info.raw_blocks += 1,
                    BlockType::Zlib => info.zlib_blocks += 1,
                    BlockType::Bzip2 => info.bzip2_blocks += 1,
                    BlockType::Lzfse => info.lzfse_blocks += 1,
                    BlockType::Xz => info.xz_blocks += 1,
                    BlockType::Adc => info.adc_blocks += 1,
                    _ => {}
                }
            }
        }

        info
    }
}

impl DmgReader<BufReader<File>> {
    /// Open a DMG file from a path with default options (checksum verification enabled)
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open_with_options(path, DmgReaderOptions::default())
    }

    /// Open a DMG file from a path with custom options
    pub fn open_with_options<P: AsRef<Path>>(path: P, options: DmgReaderOptions) -> Result<Self> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        Self::with_options(reader, options)
    }
}

/// A block read from disk, ready for parallel decompression.
#[cfg(feature = "parallel")]
struct ReadBlock {
    /// Block compression type
    block_type: BlockType,
    /// Compressed data read from disk
    data: Vec<u8>,
}

/// Stored bytes the parallel path reads before decoding them as one batch.
///
/// Reading every run before decoding held the whole compressed partition in
/// memory next to the output buffer; batching bounds that to about this much.
/// The streaming path holds up to three batches at once (the one being read,
/// the one being decoded and its output), so this sets most of its peak.
/// 16 MiB measured the same speed as 64 MiB on the fixtures at a third to a
/// half of the memory; 4 MiB lost parallelism on 4 MiB LZMA blocks.
#[cfg(feature = "parallel")]
const PARALLEL_BATCH_BYTES: u64 = 16 * 1024 * 1024;

/// Decode a batch of blocks in parallel, each into its own output slice.
#[cfg(feature = "parallel")]
fn decode_batch(batch: Vec<(ReadBlock, &mut [u8])>) -> Result<()> {
    batch
        .into_par_iter()
        .try_for_each(|(block, slice)| decode_run(block.block_type, &block.data, slice))
}

#[cfg(feature = "parallel")]
impl<R: Read + Seek> DmgReader<R> {
    /// Decompress a specific partition using parallel block decompression.
    ///
    /// The block map is validated first, without reading or allocating: runs
    /// must lie inside the partition and the data fork, come in order without
    /// overlapping, and store no more in total than the data fork holds. Runs
    /// are then read sequentially in batches of about 64 MiB of stored bytes,
    /// and each batch is decoded in parallel straight into its own slices of
    /// the output buffer.
    pub fn decompress_partition_parallel(&mut self, partition_id: i32) -> Result<Vec<u8>> {
        let partition = self.find_partition(partition_id)?;
        let total_bytes = sector_bytes(partition.block_map.sector_count)?;
        self.enforce_in_memory_limit(total_bytes)?;
        let total_size = usize::try_from(total_bytes).map_err(|_| {
            DppError::InvalidBlockMap("partition size exceeds this platform's address space".into())
        })?;
        // Every window lies inside the partition, whose size fits in usize.
        let runs = self
            .plan_stored_runs(&partition)?
            .into_iter()
            .map(|(run, offset, size)| (run, offset as usize, size as usize));

        // Pre-allocate the output buffer (zeroed for ZeroFill runs and gaps).
        let mut output = zeroed_output(total_size)?;
        let mut remaining = output.as_mut_slice();
        let mut position = 0usize;
        let mut runs = runs.peekable();
        let mut pending: Vec<(ReadBlock, &mut [u8])> = Vec::new();

        // Each round decodes the batch read in the previous round on the
        // thread pool while this thread reads the next one, so disk reads and
        // decoding overlap. `in_place_scope` runs the reading closure here and
        // waits for the decode before returning, so the reader needs no `Send`.
        while runs.peek().is_some() || !pending.is_empty() {
            let to_decode = std::mem::take(&mut pending);
            let mut decoded = Ok(());
            let mut next = Vec::new();
            let reader = &mut self.reader;
            let koly = &self.koly;
            let data_offset = partition.block_map.data_offset;
            let read: Result<()> = rayon::in_place_scope(|scope| {
                let decoded = &mut decoded;
                scope.spawn(move |_| *decoded = decode_batch(to_decode));

                let mut batch_bytes = 0u64;
                while batch_bytes < PARALLEL_BATCH_BYTES {
                    let Some((block_run, out_offset, out_size)) = runs.next() else {
                        break;
                    };
                    // Validated above: runs are ordered, non-overlapping and
                    // inside the partition, so these splits stay in range.
                    let (_, rest) =
                        std::mem::take(&mut remaining).split_at_mut(out_offset - position);
                    let (slice, rest) = rest.split_at_mut(out_size);
                    remaining = rest;
                    position = out_offset + out_size;

                    reader.seek(SeekFrom::Start(run_source(koly, data_offset, block_run)?))?;
                    let data = read_exact_bounded(reader, block_run.compressed_length)?;
                    batch_bytes += block_run.compressed_length;
                    let block = ReadBlock {
                        block_type: block_run.block_type,
                        data,
                    };
                    next.push((block, slice));
                }
                Ok(())
            });
            decoded?;
            read?;
            pending = next;
        }

        Ok(output)
    }

    /// Decompress a partition in parallel and stream it to a writer.
    ///
    /// Compressed runs are read and decoded in batches of about 64 MiB (of
    /// stored or of decoded bytes, whichever fills first), and each batch is
    /// written in order once decoded, while the next one is read. Zero runs and
    /// gaps are written directly, and uncompressed runs are copied straight
    /// from the image, so peak memory is bounded by the batch size rather than
    /// the partition. The output is bounded by `max_output`, not
    /// `max_in_memory`. Returns the total number of bytes written.
    pub fn decompress_partition_to_parallel<W: Write>(
        &mut self,
        partition_id: i32,
        writer: &mut W,
    ) -> Result<u64> {
        let partition = self.find_partition(partition_id)?;
        let total_bytes = sector_bytes(partition.block_map.sector_count)?;
        // Every run lies inside the partition, so its declared size bounds
        // what is written; check it before writing anything.
        self.enforce_output_limit(total_bytes)?;
        let mut runs = self.plan_stored_runs(&partition)?.into_iter().peekable();
        let mut written = 0u64;
        let mut pending: Vec<PendingBlock> = Vec::new();

        loop {
            // Decode the batch read last round on the thread pool while this
            // thread reads the next one. `in_place_scope` runs the reading
            // closure here and waits for the decode, so the reader needs no
            // `Send`.
            let to_decode = std::mem::take(&mut pending);
            let mut decoded = Ok(Vec::new());
            let mut next = Vec::new();
            let reader = &mut self.reader;
            let koly = &self.koly;
            let data_offset = partition.block_map.data_offset;
            let read: Result<()> = rayon::in_place_scope(|scope| {
                let decoded = &mut decoded;
                scope.spawn(move |_| *decoded = decode_pending(to_decode));

                let (mut stored, mut out) = (0u64, 0u64);
                while stored < PARALLEL_BATCH_BYTES && out < PARALLEL_BATCH_BYTES {
                    // Uncompressed runs end the batch: they are copied
                    // straight through below, never buffered.
                    let Some(&(run, offset, size)) = runs.peek() else {
                        break;
                    };
                    if !run.block_type.is_compressed() {
                        break;
                    }
                    runs.next();
                    reader.seek(SeekFrom::Start(run_source(koly, data_offset, run)?))?;
                    let data = read_exact_bounded(reader, run.compressed_length)?;
                    stored += run.compressed_length;
                    out += size;
                    next.push(PendingBlock {
                        offset,
                        // Fits: check_block_size capped it at MAX_BLOCK_BYTES.
                        size: size as usize,
                        block: ReadBlock {
                            block_type: run.block_type,
                            data,
                        },
                    });
                }
                Ok(())
            });
            for (offset, buf) in decoded? {
                write_zeros(writer, offset - written)?;
                writer.write_all(&buf)?;
                written = offset + buf.len() as u64;
            }
            read?;
            pending = next;
            if !pending.is_empty() {
                continue;
            }

            // Nothing left to decode: the next run, if any, is uncompressed.
            let Some((run, offset, size)) = runs.next() else {
                break;
            };
            write_zeros(writer, offset - written)?;
            self.seek_to_run(partition.block_map.data_offset, run)?;
            let len = run.compressed_length;
            let copied = std::io::copy(&mut (&mut self.reader).take(len), writer)?;
            if copied != len {
                return Err(DppError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!("expected {len} stored bytes, found {copied}"),
                )));
            }
            // PROVISIONAL(anomaly-channel): the zeroed remainder is
            // indistinguishable from recovered data. plan_stored_runs checked
            // that the run stores no more than it declares.
            write_zeros(writer, size - len)?;
            written = offset + size;
        }

        write_zeros(writer, total_bytes - written)?;
        Ok(total_bytes)
    }
}

/// A compressed block read for the streaming parallel path, with the output
/// window it decodes into.
#[cfg(feature = "parallel")]
struct PendingBlock {
    offset: u64,
    size: usize,
    block: ReadBlock,
}

/// Decode a batch of blocks in parallel, each into its own buffer, keeping
/// their order.
#[cfg(feature = "parallel")]
fn decode_pending(batch: Vec<PendingBlock>) -> Result<Vec<(u64, Vec<u8>)>> {
    batch
        .into_par_iter()
        .map(|pending| {
            let mut buf = vec![0u8; pending.size];
            decode_run(pending.block.block_type, &pending.block.data, &mut buf)?;
            Ok((pending.offset, buf))
        })
        .collect()
}

/// Statistics about a DMG file
#[derive(Debug, Clone)]
pub struct DmgStats {
    /// DMG version
    pub version: u32,
    /// Total sector count
    pub sector_count: u64,
    /// Number of partitions
    pub partition_count: usize,
    /// Total uncompressed size in bytes
    pub total_uncompressed: u64,
    /// Total compressed size in bytes
    pub total_compressed: u64,
    /// Data fork length
    pub data_fork_length: u64,
}

impl DmgStats {
    /// Calculate compression ratio
    pub fn compression_ratio(&self) -> f64 {
        if self.total_uncompressed == 0 {
            return 1.0;
        }
        self.total_compressed as f64 / self.total_uncompressed as f64
    }

    /// Calculate space savings percentage
    pub fn space_savings(&self) -> f64 {
        (1.0 - self.compression_ratio()) * 100.0
    }
}

/// Information about compression methods used
#[derive(Debug, Clone, Default)]
pub struct CompressionInfo {
    pub zero_fill_blocks: u32,
    pub raw_blocks: u32,
    pub zlib_blocks: u32,
    pub bzip2_blocks: u32,
    pub lzfse_blocks: u32,
    pub xz_blocks: u32,
    pub adc_blocks: u32,
}

/// Maximum element nesting depth accepted in a DMG XML plist.
///
/// Real UDIF plists nest 6 elements deep; 64 leaves wide headroom while
/// bounding recursive drops inside `plist::Value::from_reader_xml` on parse
/// errors to at most 64 stack frames.
const MAX_PLIST_DEPTH: usize = 64;

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn is_xml_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

/// Skip from the byte after `<!` past the closing `>` of a declaration such
/// as `<!DOCTYPE ...>`, respecting quotes, `[...]` internal subsets, and
/// comments inside the internal subset.
fn skip_xml_decl(xml: &[u8], mut i: usize) -> Result<usize> {
    let mut quote: Option<u8> = None;
    let mut bracket_depth: usize = 0;

    while i < xml.len() {
        let b = xml[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if bracket_depth > 0 && xml[i..].starts_with(b"<!--") {
            let end = find_bytes(&xml[i + 4..], b"-->")
                .ok_or_else(|| DppError::InvalidPlist("unterminated XML comment".into()))?;
            i = i + 4 + end + 3;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'>' if bracket_depth == 0 => return Ok(i + 1),
            _ => i += 1,
        }
    }

    Err(DppError::InvalidPlist(
        "unterminated XML declaration".into(),
    ))
}

/// Verify that XML element nesting never exceeds `max_depth` before handing
/// the bytes to the `plist` crate, whose internal builder drops completed
/// subtrees recursively on parse errors.
fn check_xml_nesting_depth(xml: &[u8], max_depth: usize) -> Result<()> {
    let mut stack: Vec<&[u8]> = Vec::new();
    let mut i = 0;

    while let Some(rel) = xml[i..].iter().position(|&b| b == b'<') {
        i += rel;
        let rest = &xml[i..];

        if rest.starts_with(b"<!--") {
            let end = find_bytes(&rest[4..], b"-->")
                .ok_or_else(|| DppError::InvalidPlist("unterminated XML comment".into()))?;
            i += 4 + end + 3;
            continue;
        }
        if rest.starts_with(b"<![CDATA[") {
            let end = find_bytes(&rest[9..], b"]]>")
                .ok_or_else(|| DppError::InvalidPlist("unterminated CDATA section".into()))?;
            i += 9 + end + 3;
            continue;
        }
        if rest.starts_with(b"<?") {
            let end = find_bytes(&rest[2..], b"?>").ok_or_else(|| {
                DppError::InvalidPlist("unterminated processing instruction".into())
            })?;
            i += 2 + end + 2;
            continue;
        }
        if rest.starts_with(b"<!") {
            i = skip_xml_decl(xml, i + 2)?;
            continue;
        }
        if rest.starts_with(b"</") {
            let mut j = i + 2;
            let name_start = j;
            while j < xml.len() && !is_xml_whitespace(xml[j]) && xml[j] != b'>' {
                j += 1;
            }
            let name = &xml[name_start..j];
            while j < xml.len() && is_xml_whitespace(xml[j]) {
                j += 1;
            }
            if name.is_empty() || xml.get(j) != Some(&b'>') {
                return Err(DppError::InvalidPlist("malformed closing XML tag".into()));
            }
            if stack.pop() != Some(name) {
                return Err(DppError::InvalidPlist("mismatched closing XML tag".into()));
            }
            i = j + 1;
            continue;
        }

        // Start tag or self-closing tag.
        let mut j = i + 1;
        let name_start = j;
        while j < xml.len() && !is_xml_whitespace(xml[j]) && xml[j] != b'/' && xml[j] != b'>' {
            j += 1;
        }
        let name = &xml[name_start..j];
        if name.is_empty() {
            return Err(DppError::InvalidPlist("malformed opening XML tag".into()));
        }

        let mut quote: Option<u8> = None;
        let mut prev_unquoted: Option<u8> = None;
        let mut closed = false;
        while j < xml.len() {
            let b = xml[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                    prev_unquoted = None;
                }
                j += 1;
                continue;
            }
            match b {
                b'"' | b'\'' => {
                    quote = Some(b);
                    prev_unquoted = None;
                    j += 1;
                }
                b'<' => {
                    return Err(DppError::InvalidPlist(
                        "unexpected '<' in XML start tag".into(),
                    ));
                }
                b'>' => {
                    closed = true;
                    break;
                }
                other => {
                    prev_unquoted = Some(other);
                    j += 1;
                }
            }
        }
        if !closed {
            return Err(DppError::InvalidPlist("unterminated XML start tag".into()));
        }
        let self_closing = prev_unquoted == Some(b'/');
        if stack.len() >= max_depth {
            return Err(DppError::InvalidPlist(format!(
                "XML nesting depth exceeds limit of {max_depth} elements"
            )));
        }
        if !self_closing {
            stack.push(name);
        }
        i = j + 1;
    }

    Ok(())
}

/// Parse the DMG XML plist to extract partition info.
///
/// Only XML plists are accepted (UDIF koly plists are XML by specification), and
/// nesting depth is capped at `MAX_PLIST_DEPTH` before parsing so an error
/// inside `plist::Value::from_reader_xml` cannot trigger a deep recursive drop
/// in its internal builder.
fn parse_plist(plist_data: &[u8]) -> Result<Vec<PartitionEntry>> {
    check_xml_nesting_depth(plist_data, MAX_PLIST_DEPTH)?;
    let plist = plist::Value::from_reader_xml(std::io::Cursor::new(plist_data))
        .map_err(|e| DppError::InvalidPlist(format!("plist parse error: {}", e)))?;

    partitions_from_plist(&plist)
}

fn partitions_from_plist(plist: &plist::Value) -> Result<Vec<PartitionEntry>> {
    let dict = plist
        .as_dictionary()
        .ok_or_else(|| DppError::InvalidPlist("expected dictionary".into()))?;

    let resource_fork = dict
        .get("resource-fork")
        .and_then(|v| v.as_dictionary())
        .ok_or_else(|| DppError::InvalidPlist("missing resource-fork".into()))?;

    let blkx = resource_fork
        .get("blkx")
        .and_then(|v| v.as_array())
        .ok_or_else(|| DppError::InvalidPlist("missing blkx array".into()))?;

    let mut partitions = Vec::with_capacity(blkx.len());

    for entry in blkx {
        let entry_dict = entry
            .as_dictionary()
            .ok_or_else(|| DppError::InvalidPlist("blkx entry not a dictionary".into()))?;

        let name = entry_dict
            .get("Name")
            .and_then(|v| v.as_string())
            .unwrap_or("")
            .to_string();

        let id = entry_dict
            .get("ID")
            .and_then(|v| v.as_string())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let attributes = entry_dict
            .get("Attributes")
            .and_then(|v| v.as_string())
            .and_then(|s| {
                if let Some(hex) = s.strip_prefix("0x") {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    s.parse().ok()
                }
            })
            .unwrap_or(0);

        let data = entry_dict
            .get("Data")
            .and_then(|v| v.as_data())
            .ok_or_else(|| DppError::InvalidPlist("missing Data in blkx entry".into()))?;

        let block_map = MishHeader::from_bytes(data)?;

        partitions.push(PartitionEntry {
            name,
            id,
            attributes,
            block_map,
        });
    }

    Ok(partitions)
}

/// Convenience function to open a DMG file
pub fn open<P: AsRef<Path>>(path: P) -> Result<DmgReader<BufReader<File>>> {
    DmgReader::open(path)
}

/// Check if a file is a valid DMG
pub fn is_dmg<P: AsRef<Path>>(path: P) -> bool {
    File::open(path)
        .ok()
        .map(BufReader::new)
        .map(|mut r| crate::format::is_dmg(&mut r))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn assert_plist_depth_error(err: DppError) {
        assert!(
            matches!(
                &err,
                DppError::InvalidPlist(msg)
                    if msg.contains("nesting depth")
                        && msg.contains(&MAX_PLIST_DEPTH.to_string())
            ),
            "expected clear depth-limit InvalidPlist error, got {err:?}"
        );
    }

    /// A plist nested far deeper than the old serde path could parse. It has no
    /// resource fork, so it must fail with `InvalidPlist`, not overflow the
    /// stack. The 256 KiB thread stack is far below what recursion would need.
    #[test]
    fn parse_plist_survives_deep_nesting() {
        const DEPTH: usize = 500_000;
        let mut xml = String::with_capacity(DEPTH * 15 + 128);
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">");
        xml.push_str(&"<array>".repeat(DEPTH));
        xml.push_str(&"</array>".repeat(DEPTH));
        xml.push_str("</plist>");

        let result = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_plist(xml.as_bytes()).map(|_| ()))
            .expect("spawn")
            .join()
            .expect("parse_plist must not panic or overflow the stack");

        assert_plist_depth_error(result.unwrap_err());
    }

    /// A minimal image: the plist at offset 0, then a koly trailer describing it.
    fn image_with_plist(plist: &[u8]) -> Vec<u8> {
        let mut img = plist.to_vec();
        KolyHeader {
            magic: *b"koly",
            version: 4,
            header_size: 512,
            flags: 0,
            running_data_fork_offset: 0,
            data_fork_offset: 0,
            data_fork_length: 0,
            rsrc_fork_offset: 0,
            rsrc_fork_length: 0,
            segment_number: 1,
            segment_count: 1,
            segment_id: [0; 16],
            data_checksum_type: 0,
            data_checksum_size: 0,
            data_checksum: [0; 128],
            plist_offset: 0,
            plist_length: plist.len() as u64,
            reserved: [0; crate::format::KOLY_RESERVED_SIZE],
            master_checksum_type: 0,
            master_checksum_size: 0,
            master_checksum: [0; 128],
            image_variant: 1,
            sector_count: 0,
        }
        .write(&mut img)
        .expect("write koly");
        img
    }

    fn open_with_plist_limit(plist: &[u8], max_plist_bytes: Option<u64>) -> Result<()> {
        let options = DmgReaderOptions {
            verify_checksums: false,
            max_plist_bytes,
            ..Default::default()
        };
        DmgReader::with_options(Cursor::new(image_with_plist(plist)), options).map(|_| ())
    }

    const SMALL_PLIST: &[u8] = b"<?xml version=\"1.0\"?><plist version=\"1.0\"><array/></plist>";

    /// A plist over `max_plist_bytes` is refused before it is read.
    #[test]
    fn plist_over_max_plist_bytes_is_refused() {
        let err = open_with_plist_limit(SMALL_PLIST, Some(16)).unwrap_err();
        assert!(
            matches!(err, DppError::PlistTooLarge { size, limit }
                if size == SMALL_PLIST.len() as u64 && limit == 16),
            "{err:?}"
        );
    }

    /// `None` lifts the limit, so the same plist gets past the size check and
    /// fails only on its content, which is not a limit error.
    #[test]
    fn plist_limit_none_disables_the_check() {
        let err = open_with_plist_limit(SMALL_PLIST, None).unwrap_err();
        assert!(!matches!(err, DppError::PlistTooLarge { .. }), "{err:?}");
    }

    /// Real-sized plists are unaffected by the default limit.
    #[test]
    fn plist_under_default_limit_is_not_refused() {
        let err = open_with_plist_limit(SMALL_PLIST, Some(DEFAULT_MAX_PLIST_BYTES)).unwrap_err();
        assert!(!matches!(err, DppError::PlistTooLarge { .. }), "{err:?}");
    }

    /// Deep nesting that is malformed partway through must also fail cleanly.
    #[test]
    fn parse_plist_survives_deep_malformed_nesting() {
        const DEPTH: usize = 500_000;
        let mut xml = String::with_capacity(DEPTH * 7 + 128);
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">");
        xml.push_str(&"<array>".repeat(DEPTH));
        xml.push_str("<integer>oops</integer>");

        let result = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_plist(xml.as_bytes()).map(|_| ()))
            .expect("spawn")
            .join()
            .expect("parse_plist must not panic or overflow the stack");

        assert_plist_depth_error(result.unwrap_err());
    }

    /// A closed deep subtree inside a dict followed by a parse error used to
    /// drop recursively inside `plist::Value::from_reader` and abort the
    /// process before `drop_iteratively` could run.
    #[test]
    fn parse_plist_survives_closed_deep_subtree_then_error() {
        const DEPTH: usize = 500_000;
        let mut xml = String::with_capacity(DEPTH * 15 + 128);
        xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\">");
        xml.push_str("<dict><key>a</key>");
        xml.push_str(&"<array>".repeat(DEPTH));
        xml.push_str(&"</array>".repeat(DEPTH));
        xml.push_str("<integer>1</integer></dict></plist>");

        let result = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || parse_plist(xml.as_bytes()).map(|_| ()))
            .expect("spawn")
            .join()
            .expect("parse_plist must not panic or overflow the stack");

        assert_plist_depth_error(result.unwrap_err());
    }

    /// Edge cases must not fool the depth pre-check, and non-XML plists
    /// (binary and ASCII) must be rejected.
    #[test]
    fn parse_plist_rejects_deep_nesting_with_xml_edge_cases() {
        let fake_closes = format!(
            "{}{}{}{}<integer>1</integer>{}",
            "<array>".repeat(MAX_PLIST_DEPTH + 5),
            "<!-- </array> -->",
            "<![CDATA[ </array> ]]>",
            "<dict x=\"></array>\">",
            "</dict>".to_string() + &"</array>".repeat(MAX_PLIST_DEPTH + 5),
        );
        let xml = format!("<?xml version=\"1.0\"?><plist version=\"1.0\">{fake_closes}</plist>");
        assert_plist_depth_error(parse_plist(xml.as_bytes()).unwrap_err());

        let namespaced = format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\">{}{}</plist>",
            "<ns:array>".repeat(MAX_PLIST_DEPTH + 5),
            "</ns:array>".repeat(MAX_PLIST_DEPTH + 5),
        );
        assert_plist_depth_error(parse_plist(namespaced.as_bytes()).unwrap_err());

        let self_closing_at_limit = format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\">{}<array/>{}</plist>",
            "<array>".repeat(MAX_PLIST_DEPTH),
            "</array>".repeat(MAX_PLIST_DEPTH),
        );
        assert_plist_depth_error(parse_plist(self_closing_at_limit.as_bytes()).unwrap_err());

        // Binary plist header/payload and ASCII plist are rejected (XML only).
        assert!(matches!(
            parse_plist(b"bplist00\x00\x00\x00\x00\x00\x00\x00\x00"),
            Err(DppError::InvalidPlist(_))
        ));
        assert!(matches!(
            parse_plist(b"{ a = (((1))); }"),
            Err(DppError::InvalidPlist(_))
        ));
    }

    /// Valid XML constructs (PI, DOCTYPE with internal subset, comments, quoted
    /// `>` and `/`, self-closing tags) must pass the depth pre-check.
    #[test]
    fn check_xml_nesting_depth_accepts_valid_xml_constructs() {
        let xml = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\" ",
            "[ <!-- ]> --> <!ENTITY x \"y\"> ]>",
            "<!-- <array><array><array> -->",
            "<plist version=\"1.0\">",
            "<dict a=\">\" b=\"/\"><key>ok</key><true/><key>empty</key><array/></dict>",
            "</plist>",
        );
        check_xml_nesting_depth(xml.as_bytes(), MAX_PLIST_DEPTH).unwrap();
    }

    /// Repeated, overlapping, and over-fork-budget runs (including zero-sector
    /// runs) are rejected in every read path.
    #[test]
    fn repeated_and_overlapping_runs_are_rejected_in_every_path() {
        // Duplicate overlapping runs for ADC and Zlib.
        for (block_type, stored) in [
            (BlockType::Adc, adc_repeat_512(0xAB)),
            (BlockType::Zlib, zlib_compress(&[0xAB; 512])),
        ] {
            let len = stored.len() as u64;
            let runs = vec![run(block_type, 0, 1, 0, len), run(block_type, 0, 1, 0, len)];
            let mut dmg = reader_with(1, runs, stored);
            assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
            assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
            assert_bad_block_map(dmg.decompress_all().unwrap_err());
            #[cfg(feature = "parallel")]
            {
                assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
                assert_bad_block_map(
                    dmg.decompress_partition_to_parallel(0, &mut Vec::new())
                        .unwrap_err(),
                );
            }
        }

        // Non-overlapping runs pointing at the same stored extent so cumulative
        // stored bytes exceed the data fork.
        let stored = zlib_compress(&[0xCD; 512]);
        let len = stored.len() as u64;
        let runs = vec![
            run(BlockType::Zlib, 0, 1, 0, len),
            run(BlockType::Zlib, 1, 1, 0, len),
        ];
        let mut dmg = reader_with(2, runs, stored);
        assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
        assert_bad_block_map(dmg.decompress_all().unwrap_err());
        #[cfg(feature = "parallel")]
        {
            assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
            assert_bad_block_map(
                dmg.decompress_partition_to_parallel(0, &mut Vec::new())
                    .unwrap_err(),
            );
        }

        // Zero-sector compressed runs whose cumulative stored length exceeds
        // the data fork.
        let stored = zlib_compress(&[0xEF; 512]);
        let len = stored.len() as u64;
        let runs = vec![
            run(BlockType::Zlib, 0, 0, 0, len),
            run(BlockType::Zlib, 0, 0, 0, len),
        ];
        let mut dmg = reader_with(1, runs, stored);
        assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
        assert_bad_block_map(dmg.decompress_all().unwrap_err());
        #[cfg(feature = "parallel")]
        {
            assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
            assert_bad_block_map(
                dmg.decompress_partition_to_parallel(0, &mut Vec::new())
                    .unwrap_err(),
            );
        }
    }

    /// Overlapping partitions in `decompress_all` with distinct stored bytes
    /// are rejected once total decoded bytes exceed the image size.
    #[test]
    fn decompress_all_rejects_overlapping_partitions_exceeding_image_budget() {
        let first = zlib_compress(&[0xAA; 512]);
        let second = zlib_compress(&[0xBB; 512]);
        let first_len = first.len() as u64;
        let second_len = second.len() as u64;
        let mut data = first;
        data.extend_from_slice(&second);

        let mut dmg = reader_with(1, vec![run(BlockType::Zlib, 0, 1, 0, first_len)], data);
        let mut p2 = dmg.partitions[0].clone();
        p2.id = 1;
        p2.block_map.first_sector = 0;
        p2.block_map.sector_count = 1;
        p2.block_map.block_runs = vec![run(BlockType::Zlib, 0, 1, first_len, second_len)];
        dmg.partitions.push(p2);

        assert_bad_block_map(dmg.decompress_all().unwrap_err());
    }

    /// A length far beyond the input must fail promptly, not allocate it. If the
    /// bound were missing this would abort attempting a ~16 EiB allocation.
    #[test]
    fn read_exact_bounded_rejects_huge_len() {
        let mut cursor = Cursor::new(vec![1u8, 2, 3]);
        let err = read_exact_bounded(&mut cursor, u64::MAX).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn out_region_rejects_offsets_past_the_buffer() {
        assert!(out_region(8, 4, 8).is_err()); // starts at the end, 4 bytes past
        assert!(out_region(0, 16, 8).is_err()); // length past the buffer
        assert!(out_region(u64::MAX, 1, 8).is_err()); // offset not even addressable
        assert_eq!(out_region(2, 4, 8).unwrap(), 2..6); // valid window
    }

    #[test]
    fn block_buf_len_rejects_implausible_block_size() {
        assert!(block_buf_len(MAX_BLOCK_BYTES + 1).is_err());
        assert_eq!(block_buf_len(4096).unwrap(), 4096);
    }

    /// With a configured `max_in_memory`, a partition whose size exceeds it is
    /// rejected before the output buffer is allocated.
    #[test]
    fn decompress_partition_honors_in_memory_limit() {
        let mut koly_bytes = vec![0u8; 512];
        koly_bytes[0..4].copy_from_slice(b"koly");
        let koly = KolyHeader::read(&mut Cursor::new(koly_bytes)).unwrap();

        // mish declaring a huge sector_count (offset 16) and no block runs.
        let mut mish = vec![0u8; 204];
        mish[0..4].copy_from_slice(b"mish");
        mish[16..24].copy_from_slice(&(1u64 << 30).to_be_bytes());
        let block_map = MishHeader::from_bytes(&mish).unwrap();

        let mut dmg = DmgReader {
            reader: Cursor::new(Vec::new()),
            koly,
            partitions: vec![PartitionEntry {
                name: "p".into(),
                id: 0,
                attributes: 0,
                block_map,
            }],
            max_in_memory: Some(1024),
            max_output: None,
        };

        let err = dmg.decompress_partition(0).unwrap_err();
        assert!(matches!(err, DppError::OutputTooLarge { .. }), "{err:?}");
    }

    /// The default options bound in-memory decompression and streamed output.
    #[test]
    fn default_options_are_bounded() {
        let options = DmgReaderOptions::default();
        assert_eq!(options.max_in_memory, Some(DEFAULT_MAX_IN_MEMORY));
        assert_eq!(options.max_output, Some(DEFAULT_MAX_OUTPUT));
    }

    fn run(
        block_type: BlockType,
        sector_number: u64,
        sector_count: u64,
        compressed_offset: u64,
        compressed_length: u64,
    ) -> BlockRun {
        BlockRun {
            block_type,
            comment: 0,
            sector_number,
            sector_count,
            compressed_offset,
            compressed_length,
        }
    }

    /// A reader whose data fork is `data` (at file offset 0), holding one
    /// partition of `sectors` sectors made of `runs`, with default limits.
    fn reader_with(sectors: u64, runs: Vec<BlockRun>, data: Vec<u8>) -> DmgReader<Cursor<Vec<u8>>> {
        reader_with_data_offset(sectors, runs, data, 0)
    }

    /// As [`reader_with`], with the partition's mish `data_offset` set.
    fn reader_with_data_offset(
        sectors: u64,
        runs: Vec<BlockRun>,
        data: Vec<u8>,
        data_offset: u64,
    ) -> DmgReader<Cursor<Vec<u8>>> {
        let mut koly_bytes = vec![0u8; 512];
        koly_bytes[0..4].copy_from_slice(b"koly");
        let mut koly = KolyHeader::read(&mut Cursor::new(koly_bytes)).unwrap();
        koly.data_fork_offset = 0;
        koly.data_fork_length = data.len() as u64;

        let mut mish = vec![0u8; 204];
        mish[0..4].copy_from_slice(b"mish");
        let mut block_map = MishHeader::from_bytes(&mish).unwrap();
        block_map.sector_count = sectors;
        block_map.data_offset = data_offset;
        block_map.block_runs = runs;

        let options = DmgReaderOptions::default();
        DmgReader {
            reader: Cursor::new(data),
            koly,
            partitions: vec![PartitionEntry {
                name: "p".into(),
                id: 0,
                attributes: 0,
                block_map,
            }],
            max_in_memory: options.max_in_memory,
            max_output: options.max_output,
        }
    }

    /// A writer that fails once more than `cap` bytes reach it, so a test of
    /// an unbounded write fails fast instead of filling memory or a disk.
    struct CappedWriter {
        written: u64,
        cap: u64,
    }

    impl CappedWriter {
        fn new() -> Self {
            Self {
                written: 0,
                cap: 1 << 20,
            }
        }
    }

    impl Write for CappedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written += buf.len() as u64;
            if self.written > self.cap {
                return Err(std::io::Error::other("wrote past the test cap"));
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn assert_bad_block_map(err: DppError) {
        assert!(matches!(err, DppError::InvalidBlockMap(_)), "{err:?}");
    }

    /// A ZeroFill run far longer than its one-sector partition is rejected
    /// before anything is written.
    #[test]
    fn streaming_rejects_a_run_longer_than_the_partition() {
        let mut dmg = reader_with(1, vec![run(BlockType::ZeroFill, 0, 1 << 40, 0, 0)], vec![]);
        let mut out = CappedWriter::new();
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut out).unwrap_err());
        assert_eq!(out.written, 0);
    }

    /// A run starting far past the partition is rejected, rather than the gap
    /// before it being written as zeros.
    #[test]
    fn streaming_rejects_a_run_past_the_partition() {
        let mut dmg = reader_with(1, vec![run(BlockType::ZeroFill, 1 << 40, 1, 0, 0)], vec![]);
        let mut out = CappedWriter::new();
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut out).unwrap_err());
        assert_eq!(out.written, 0);
    }

    /// A partition declaring more than the output limit is refused before
    /// anything is written, even with no block runs at all.
    #[test]
    fn streaming_refuses_a_partition_over_the_output_limit() {
        let mut dmg = reader_with(1 << 50, vec![], vec![]);
        let mut out = CappedWriter::new();
        let err = dmg.decompress_partition_to(0, &mut out).unwrap_err();
        assert!(
            matches!(err, DppError::OutputTooLarge { size, limit }
                if size == 1 << 59 && limit == DEFAULT_MAX_OUTPUT),
            "{err:?}"
        );
        assert_eq!(out.written, 0);
    }

    /// Two runs writing the same sector would put the second one's bytes at
    /// the wrong offset in a stream.
    #[test]
    fn streaming_rejects_overlapping_runs() {
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::Raw, 0, 1, 0, 512),
        ];
        let mut dmg = reader_with(2, runs, vec![0xAB; 512]);
        let mut out = Vec::new();
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut out).unwrap_err());
    }

    /// A valid map with a gap and a ZeroFill run still streams in full.
    #[test]
    fn streaming_accepts_ordered_runs_with_a_gap() {
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::ZeroFill, 2, 1, 0, 0),
        ];
        let mut dmg = reader_with(4, runs, vec![0xAB; 512]);
        let mut out = Vec::new();
        assert_eq!(dmg.decompress_partition_to(0, &mut out).unwrap(), 2048);
        assert_eq!(&out[..512], &[0xAB; 512][..]);
        assert!(out[512..].iter().all(|&b| b == 0));
    }

    /// A run whose stored bytes lie outside the data fork is an error, in
    /// every path, rather than an overflowing offset (a panic in debug).
    #[test]
    fn a_run_outside_the_data_fork_is_an_error() {
        let runs = vec![run(BlockType::Zlib, 0, 1, u64::MAX - 1, 16)];
        let mut dmg = reader_with(1, runs, vec![0; 64]);
        dmg.koly.data_fork_offset = 16;
        assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
        assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
        #[cfg(feature = "parallel")]
        assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
    }

    /// A partition with a compressed run, a ZeroFill run, an uncompressed run
    /// and a trailing gap.
    fn mixed_partition() -> DmgReader<Cursor<Vec<u8>>> {
        let mut data = zlib_compress(&[0xAB; 512]);
        let zlib_len = data.len() as u64;
        data.extend_from_slice(&[0xCD; 512]);
        let runs = vec![
            run(BlockType::Zlib, 0, 1, 0, zlib_len),
            run(BlockType::ZeroFill, 1, 1, 0, 0),
            run(BlockType::Raw, 2, 1, zlib_len, 512),
        ];
        reader_with(4, runs, data)
    }

    /// [`mixed_partition`] with its runs stored `data_offset` bytes into the
    /// data fork, after filler a reader ignoring `data_offset` would read.
    fn mixed_partition_at(data_offset: usize) -> DmgReader<Cursor<Vec<u8>>> {
        let mut data = vec![0xEE; data_offset];
        let zlib = zlib_compress(&[0xAB; 512]);
        let zlib_len = zlib.len() as u64;
        data.extend_from_slice(&zlib);
        data.extend_from_slice(&[0xCD; 512]);
        let runs = vec![
            run(BlockType::Zlib, 0, 1, 0, zlib_len),
            run(BlockType::ZeroFill, 1, 1, 0, 0),
            run(BlockType::Raw, 2, 1, zlib_len, 512),
        ];
        reader_with_data_offset(4, runs, data, data_offset as u64)
    }

    /// Issue #30: run offsets are relative to the mish `data_offset`. Ignoring
    /// it failed zlib runs on a length mismatch, in every path.
    #[test]
    fn runs_are_read_from_the_mish_data_offset() {
        for data_offset in [22, 311] {
            let mut dmg = mixed_partition_at(data_offset);
            assert_mixed_partition(&dmg.decompress_partition(0).unwrap());
            let mut out = Vec::new();
            dmg.decompress_partition_to(0, &mut out).unwrap();
            assert_mixed_partition(&out);
            assert_mixed_partition(&dmg.decompress_all().unwrap());
            #[cfg(feature = "parallel")]
            {
                assert_mixed_partition(&dmg.decompress_partition_parallel(0).unwrap());
                let mut out = Vec::new();
                dmg.decompress_partition_to_parallel(0, &mut out).unwrap();
                assert_mixed_partition(&out);
            }
        }
    }

    /// Issue #30: ignoring `data_offset` copied a raw run from the wrong file
    /// offset without any error, since no checksum covers placement.
    #[test]
    fn raw_run_is_read_from_the_mish_data_offset() {
        let mut data = vec![0xEE; 22];
        data.extend_from_slice(&[0xCD; 512]);
        let runs = vec![run(BlockType::Raw, 0, 1, 0, 512)];
        let mut dmg = reader_with_data_offset(1, runs, data, 22);
        assert_eq!(dmg.decompress_partition(0).unwrap(), [0xCD; 512]);
        let mut out = Vec::new();
        dmg.decompress_partition_to(0, &mut out).unwrap();
        assert_eq!(out, [0xCD; 512]);
        #[cfg(feature = "parallel")]
        {
            assert_eq!(dmg.decompress_partition_parallel(0).unwrap(), [0xCD; 512]);
            let mut out = Vec::new();
            dmg.decompress_partition_to_parallel(0, &mut out).unwrap();
            assert_eq!(out, [0xCD; 512]);
        }
    }

    /// A `data_offset` that pushes a run past the data fork, or overflows when
    /// added, is an error in every path rather than a read elsewhere or a panic.
    #[test]
    fn data_offset_outside_the_data_fork_is_an_error() {
        for data_offset in [1, 1024, u64::MAX] {
            let runs = vec![run(BlockType::Raw, 0, 1, 0, 512)];
            let mut dmg = reader_with_data_offset(1, runs, vec![0xCD; 512], data_offset);
            assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
            assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
            assert_bad_block_map(dmg.decompress_all().unwrap_err());
            #[cfg(feature = "parallel")]
            {
                assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
                assert_bad_block_map(
                    dmg.decompress_partition_to_parallel(0, &mut Vec::new())
                        .unwrap_err(),
                );
            }
        }
    }

    fn assert_mixed_partition(out: &[u8]) {
        assert_eq!(out.len(), 4 * 512);
        assert_eq!(&out[..512], &[0xAB; 512][..]);
        assert!(out[512..1024].iter().all(|&b| b == 0));
        assert_eq!(&out[1024..1536], &[0xCD; 512][..]);
        assert!(out[1536..].iter().all(|&b| b == 0));
    }

    /// The writer-based auto path streams: a partition larger than the
    /// in-memory limit still goes through, bounded by `max_output` instead.
    #[test]
    fn auto_streaming_is_not_bound_by_the_in_memory_limit() {
        let mut dmg = mixed_partition();
        dmg.max_in_memory = Some(512);
        assert!(matches!(
            dmg.decompress_partition_auto(0).unwrap_err(),
            DppError::OutputTooLarge { .. }
        ));

        let mut out = Vec::new();
        assert_eq!(
            dmg.decompress_main_partition_to_auto(&mut out).unwrap(),
            2048
        );
        assert_mixed_partition(&out);

        dmg.max_output = Some(1024);
        let err = dmg
            .decompress_main_partition_to_auto(&mut Vec::new())
            .unwrap_err();
        assert!(matches!(err, DppError::OutputTooLarge { .. }), "{err:?}");
    }

    /// The parallel streaming path writes the same bytes as the sequential one
    /// and rejects what the sequential one rejects.
    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_streaming_matches_sequential_streaming() {
        let mut dmg = mixed_partition();
        let mut sequential = Vec::new();
        dmg.decompress_partition_to(0, &mut sequential).unwrap();
        let mut parallel = Vec::new();
        assert_eq!(
            dmg.decompress_partition_to_parallel(0, &mut parallel)
                .unwrap(),
            2048
        );
        assert_mixed_partition(&parallel);
        assert_eq!(parallel, sequential);

        let overlapping = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::Raw, 0, 1, 0, 512),
        ];
        let mut dmg = reader_with(2, overlapping, vec![0xAB; 512]);
        let mut out = CappedWriter::new();
        assert_bad_block_map(
            dmg.decompress_partition_to_parallel(0, &mut out)
                .unwrap_err(),
        );
        assert_eq!(out.written, 0);

        let mut dmg = reader_with(1 << 50, vec![], vec![]);
        let err = dmg
            .decompress_partition_to_parallel(0, &mut CappedWriter::new())
            .unwrap_err();
        assert!(matches!(err, DppError::OutputTooLarge { .. }), "{err:?}");
    }

    /// `decompress_all` sizes the image from its partitions, not the koly
    /// sector count (0 here), and places each partition at
    /// its first sector.
    #[test]
    fn decompress_all_spans_every_partition() {
        let mut data = vec![0xAB; 512];
        data.extend_from_slice(&[0xCD; 512]);
        let mut dmg = reader_with(2, vec![run(BlockType::Raw, 0, 1, 0, 512)], data);
        let mut second = dmg.partitions[0].clone();
        second.id = 1;
        second.block_map.first_sector = 2;
        second.block_map.block_runs = vec![run(BlockType::Raw, 1, 1, 512, 512)];
        dmg.partitions.push(second);
        assert_eq!(dmg.koly.sector_count, 0);

        let image = dmg.decompress_all().unwrap();
        assert_eq!(image.len(), 4 * 512);
        assert_eq!(&image[..512], &[0xAB; 512][..]);
        assert!(image[512..1536].iter().all(|&b| b == 0));
        assert_eq!(&image[1536..], &[0xCD; 512][..]);
    }

    /// An image whose partitions cover nothing is an error, not an empty image.
    #[test]
    fn decompress_all_with_nothing_to_cover_is_an_error() {
        let mut dmg = reader_with(0, vec![], vec![]);
        assert_bad_block_map(dmg.decompress_all().unwrap_err());
    }

    /// A compressed block over the per-block cap is rejected the same way in
    /// memory as when streamed, before it is decoded.
    #[test]
    fn oversize_block_is_rejected_in_every_path() {
        let sectors = MAX_BLOCK_BYTES / SECTOR_SIZE + 1;
        for (block_type, compressed) in [
            (BlockType::Zlib, zlib_compress(b"x")),
            (BlockType::Adc, adc_compress(b"x")),
        ] {
            let len = compressed.len() as u64;
            let mut dmg = reader_with(
                sectors,
                vec![run(block_type, 0, sectors, 0, len)],
                compressed,
            );
            assert_bad_block_map(dmg.decompress_partition(0).unwrap_err());
            assert_bad_block_map(dmg.decompress_partition_to(0, &mut Vec::new()).unwrap_err());
            assert_bad_block_map(dmg.decompress_all().unwrap_err());
            #[cfg(feature = "parallel")]
            {
                assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
                assert_bad_block_map(
                    dmg.decompress_partition_to_parallel(0, &mut Vec::new())
                        .unwrap_err(),
                );
            }
        }
    }

    /// A hand-built ADC stream of `byte` repeated 512 times: one literal, then
    /// long matches at distance 1 (seven of 67 bytes and one of 42).
    fn adc_repeat_512(byte: u8) -> Vec<u8> {
        let mut stream = vec![0x80, byte];
        for _ in 0..7 {
            stream.extend([0x7f, 0x00, 0x00]);
        }
        stream.extend([0x40 | (42 - 4), 0x00, 0x00]);
        stream
    }

    /// An ADC stream holding `data` as literals of up to 128 bytes.
    fn adc_compress(data: &[u8]) -> Vec<u8> {
        let mut stream = Vec::new();
        for chunk in data.chunks(128) {
            stream.push(0x80 | (chunk.len() - 1) as u8);
            stream.extend_from_slice(chunk);
        }
        stream
    }

    fn bzip2_compress(data: &[u8]) -> Vec<u8> {
        let mut encoder = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn xz_compress(data: &[u8]) -> Vec<u8> {
        use lzma_rust2::{XzOptions, XzWriter};
        let mut encoder = XzWriter::new(Vec::new(), XzOptions::with_preset(1)).unwrap();
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    const CODECS: [BlockType; 5] = [
        BlockType::Zlib,
        BlockType::Bzip2,
        BlockType::Lzfse,
        BlockType::Xz,
        BlockType::Adc,
    ];

    fn compress(codec: BlockType, data: &[u8]) -> Vec<u8> {
        match codec {
            BlockType::Zlib => zlib_compress(data),
            BlockType::Bzip2 => bzip2_compress(data),
            BlockType::Lzfse => lzfse_compress(data),
            BlockType::Xz => xz_compress(data),
            BlockType::Adc => adc_compress(data),
            other => panic!("{other:?} is not a codec"),
        }
    }

    /// Every codec decodes through `decode_run`, so a missing arm fails here.
    #[test]
    fn decode_run_decodes_every_codec() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i * 7 % 251) as u8).collect();
        for codec in CODECS {
            let stored = compress(codec, &data);
            let mut out = vec![0u8; data.len()];
            decode_run(codec, &stored, &mut out).unwrap_or_else(|e| panic!("{codec:?}: {e:?}"));
            assert!(out == data, "{codec:?} decoded the wrong bytes");
        }
    }

    /// Malformed streams, and streams shorter than the block, are errors for
    /// every codec.
    #[test]
    fn decode_run_rejects_malformed_and_short_streams() {
        for codec in CODECS {
            let mut out = vec![0u8; 512];
            assert!(
                decode_run(codec, &[0u8; 16], &mut out).is_err(),
                "{codec:?} accepted a malformed stream"
            );
            let short = compress(codec, &[0xCD; 256]);
            assert!(
                decode_run(codec, &short, &mut out).is_err(),
                "{codec:?} accepted a stream shorter than its block"
            );
        }
    }

    /// `is_compressed` and `decode_run` agree: exactly the compressed types
    /// fail to fill a block from no stored bytes.
    #[test]
    fn is_compressed_matches_decode_run() {
        let all = [
            BlockType::ZeroFill,
            BlockType::Raw,
            BlockType::Ignore,
            BlockType::Adc,
            BlockType::Zlib,
            BlockType::Bzip2,
            BlockType::Lzfse,
            BlockType::Xz,
            BlockType::Comment,
            BlockType::End,
        ];
        for block_type in all {
            assert_eq!(
                block_type.is_compressed(),
                decode_run(block_type, &[], &mut [0u8; 1]).is_err(),
                "{block_type:?}"
            );
            assert_eq!(block_type.is_compressed(), CODECS.contains(&block_type));
        }
    }

    /// An ADC partition (ADC run, ZeroFill run, two-sector ADC run, trailing
    /// gap) decodes the same in every path.
    #[test]
    fn adc_partition_decodes_in_every_path() {
        let first = adc_repeat_512(0xAB);
        let patterned: Vec<u8> = (0..1024u32).map(|i| (i * 13 % 256) as u8).collect();
        let second = adc_compress(&patterned);
        let first_len = first.len() as u64;
        let second_len = second.len() as u64;
        let mut data = first;
        data.extend_from_slice(&second);
        let runs = vec![
            run(BlockType::Adc, 0, 1, 0, first_len),
            run(BlockType::ZeroFill, 1, 1, 0, 0),
            run(BlockType::Adc, 2, 2, first_len, second_len),
        ];
        let mut want = vec![0xAB; 512];
        want.extend_from_slice(&[0; 512]);
        want.extend_from_slice(&patterned);
        want.extend_from_slice(&[0; 512]);

        let mut dmg = reader_with(5, runs, data);
        assert!(dmg.decompress_partition(0).unwrap() == want);
        let mut out = Vec::new();
        assert_eq!(dmg.decompress_partition_to(0, &mut out).unwrap(), 5 * 512);
        assert!(out == want);
        assert!(dmg.decompress_all().unwrap() == want);
        #[cfg(feature = "parallel")]
        {
            assert!(dmg.decompress_partition_parallel(0).unwrap() == want);
            let mut out = Vec::new();
            assert_eq!(
                dmg.decompress_partition_to_parallel(0, &mut out).unwrap(),
                5 * 512
            );
            assert!(out == want);
        }
    }

    /// The parallel path rejects overlapping runs instead of laying the second
    /// one down after the first.
    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_rejects_overlapping_runs() {
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::Raw, 0, 1, 0, 512),
        ];
        let mut dmg = reader_with(2, runs, vec![0xAB; 512]);
        assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
    }

    /// Runs that each lie inside the data fork but together store more than it
    /// holds (here, two runs reading the same extent) are rejected before any
    /// of them is read.
    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_rejects_runs_storing_more_than_the_data_fork() {
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::Raw, 1, 1, 0, 512),
        ];
        let mut dmg = reader_with(2, runs, vec![0xAB; 512]);
        assert_bad_block_map(dmg.decompress_partition_parallel(0).unwrap_err());
    }

    /// The parallel path still assembles a valid map, across batches.
    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_accepts_ordered_runs_with_a_gap() {
        let mut data = vec![0xAB; 512];
        data.extend_from_slice(&[0xCD; 512]);
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, 512),
            run(BlockType::ZeroFill, 1, 1, 0, 0),
            run(BlockType::Raw, 3, 1, 512, 512),
        ];
        let mut dmg = reader_with(4, runs, data);
        let out = dmg.decompress_partition_parallel(0).unwrap();
        assert_eq!(out.len(), 2048);
        assert_eq!(&out[..512], &[0xAB; 512][..]);
        assert!(out[512..1536].iter().all(|&b| b == 0));
        assert_eq!(&out[1536..], &[0xCD; 512][..]);
    }

    /// An LZFSE stream inflating far past its block's declared size is
    /// rejected; decoding stops one byte past the declared size.
    #[test]
    fn lzfse_bomb_is_rejected() {
        let compressed = lzfse_compress(&vec![0u8; 8 << 20]);
        let mut block = vec![0u8; 512];
        let err = decode_lzfse_exact(&compressed, &mut block).unwrap_err();
        assert!(matches!(err, DppError::Decompression(_)), "{err:?}");
    }

    /// One byte too many is enough to reject an LZFSE block.
    #[test]
    fn lzfse_one_byte_over_is_rejected() {
        let compressed = lzfse_compress(&[0xCD; 513]);
        let mut block = vec![0u8; 512];
        assert!(decode_lzfse_exact(&compressed, &mut block).is_err());
    }

    fn koly_with_crc(crc: u32, data_fork_length: u64) -> KolyHeader {
        let mut koly_bytes = vec![0u8; 512];
        koly_bytes[0..4].copy_from_slice(b"koly");
        let mut koly = KolyHeader::read(&mut Cursor::new(koly_bytes)).unwrap();
        koly.data_fork_length = data_fork_length;
        koly.data_checksum_type = crate::checksum::CHECKSUM_TYPE_CRC32;
        koly.data_checksum = crate::checksum::create_checksum_array(crc);
        koly
    }

    /// The streamed data-fork CRC matches the known value, and a mismatch
    /// reports both values.
    #[test]
    fn data_fork_checksum_is_verified_while_streaming() {
        type Reader = DmgReader<Cursor<&'static [u8]>>;
        let data: &'static [u8] = b"123456789";

        let koly = koly_with_crc(0xCBF4_3926, 9);
        Reader::verify_data_fork_checksum(&mut Cursor::new(data), &koly).unwrap();

        let koly = koly_with_crc(0x1234_5678, 9);
        let err = Reader::verify_data_fork_checksum(&mut Cursor::new(data), &koly).unwrap_err();
        assert!(
            matches!(
                err,
                DppError::ChecksumMismatch {
                    expected: 0x1234_5678,
                    actual: 0xCBF4_3926
                }
            ),
            "{err:?}"
        );

        // A data fork declared longer than the file fails rather than
        // allocating its declared length.
        let koly = koly_with_crc(0xCBF4_3926, u64::MAX);
        assert!(Reader::verify_data_fork_checksum(&mut Cursor::new(data), &koly).is_err());
    }

    /// Size helpers saturate instead of overflowing (a panic in debug, a
    /// wrapped small size in release).
    #[test]
    fn size_helpers_saturate() {
        let runs = vec![
            run(BlockType::Raw, 0, 1, 0, u64::MAX),
            run(BlockType::Raw, 1, 1, 0, u64::MAX),
        ];
        let dmg = reader_with(u64::MAX, runs, vec![]);
        let block_map = &dmg.partitions[0].block_map;
        assert_eq!(block_map.uncompressed_size(), u64::MAX);
        assert_eq!(block_map.compressed_size(), u64::MAX);
        let stats = dmg.stats();
        assert_eq!(stats.total_uncompressed, u64::MAX);
        assert_eq!(stats.total_compressed, u64::MAX);
    }

    /// With no in-memory limit, a crafted `sector_count` whose byte size the
    /// allocator cannot provide is an error, not a process abort.
    #[test]
    fn decompress_partition_unbounded_huge_size_is_an_error() {
        let mut koly_bytes = vec![0u8; 512];
        koly_bytes[0..4].copy_from_slice(b"koly");
        let koly = KolyHeader::read(&mut Cursor::new(koly_bytes)).unwrap();

        // 2^53 sectors = 2^62 bytes: a valid Vec length, but no allocator can
        // provide it, so `try_reserve_exact` fails without allocating.
        let mut mish = vec![0u8; 204];
        mish[0..4].copy_from_slice(b"mish");
        mish[16..24].copy_from_slice(&(1u64 << 53).to_be_bytes());
        let block_map = MishHeader::from_bytes(&mish).unwrap();

        let mut dmg = DmgReader {
            reader: Cursor::new(Vec::new()),
            koly,
            partitions: vec![PartitionEntry {
                name: "p".into(),
                id: 0,
                attributes: 0,
                block_map,
            }],
            max_in_memory: None,
            max_output: None,
        };

        let err = dmg.decompress_partition(0).unwrap_err();
        assert!(
            matches!(&err, DppError::Io(e) if e.kind() == std::io::ErrorKind::OutOfMemory),
            "{err:?}"
        );
        #[cfg(feature = "parallel")]
        {
            let err = dmg.decompress_partition_parallel(0).unwrap_err();
            assert!(
                matches!(&err, DppError::Io(e) if e.kind() == std::io::ErrorKind::OutOfMemory),
                "{err:?}"
            );
        }
    }

    fn zlib_compress(data: &[u8]) -> Vec<u8> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn lzfse_compress(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        lzfse_rust::encode_bytes(data, &mut out).unwrap();
        out
    }

    #[test]
    fn test_decode_lzfse_exact_accepts_a_full_block() {
        let compressed = lzfse_compress(&[0xCD; 512]);
        let mut output = vec![0u8; 512];

        decode_lzfse_exact(&compressed, &mut output).unwrap();

        assert_eq!(output, vec![0xCD; 512]);
    }

    #[test]
    fn test_decode_lzfse_exact_rejects_a_short_block() {
        // Decodes to 256 bytes while the block map claims 512. The tail used to
        // be left zeroed and returned as if it were recovered data.
        let compressed = lzfse_compress(&[0xCD; 256]);
        let mut output = vec![0u8; 512];

        let err = decode_lzfse_exact(&compressed, &mut output).unwrap_err();

        assert!(matches!(err, DppError::Decompression(_)), "got {err:?}");
    }

    #[test]
    fn test_decode_exact_accepts_a_full_block() {
        let compressed = zlib_compress(&[0xAB; 64]);
        let mut decoder = flate2::read::ZlibDecoder::new(Cursor::new(compressed));
        let mut output = [0u8; 64];

        decode_exact(&mut decoder, &mut output, "zlib").unwrap();

        assert_eq!(output, [0xAB; 64]);
    }

    #[test]
    fn decompress_all_to_matches_decompress_all_mixed_image() {
        let zlib_data: Vec<u8> = (0..512u32).map(|i| (i * 3) as u8).collect();
        let bzip2_data: Vec<u8> = (0..512u32).map(|i| (i * 5 + 1) as u8).collect();
        let lzfse_data: Vec<u8> = (0..512u32).map(|i| (i * 7 + 2) as u8).collect();
        let xz_data: Vec<u8> = (0..512u32).map(|i| (i * 11 + 3) as u8).collect();
        let adc_data = vec![0xA5u8; 512];
        let raw_full: Vec<u8> = (0..512u32).map(|i| (i * 13 + 4) as u8).collect();
        let raw_short: Vec<u8> = (0..200u32).map(|i| (i * 17 + 5) as u8).collect();
        let ignore_short: Vec<u8> = (0..123u32).map(|i| (i * 19 + 6) as u8).collect();
        let raw_large_len = RAW_COPY_BUF_BYTES * 2 + 123;
        let raw_large_sectors = (raw_large_len as u64).div_ceil(SECTOR_SIZE);
        let raw_large: Vec<u8> = (0..raw_large_len)
            .map(|i| (i.wrapping_mul(29) & 0xFF) as u8)
            .collect();

        let p0_offset = 17usize;
        let p1_offset = 33usize;
        let mut fork = vec![0xEEu8; p0_offset];
        let mut append = |bytes: &[u8], base: usize| -> (u64, u64) {
            let rel = (fork.len() - base) as u64;
            fork.extend_from_slice(bytes);
            (rel, bytes.len() as u64)
        };

        let z = append(&zlib_compress(&zlib_data), p0_offset);
        let b = append(&bzip2_compress(&bzip2_data), p0_offset);
        let l = append(&lzfse_compress(&lzfse_data), p0_offset);
        let x = append(&xz_compress(&xz_data), p0_offset);
        let a = append(&adc_repeat_512(0xA5), p0_offset);
        let p0_runs = vec![
            run(BlockType::Zlib, 0, 1, z.0, z.1),
            run(BlockType::Bzip2, 1, 1, b.0, b.1),
            run(BlockType::Lzfse, 2, 1, l.0, l.1),
            run(BlockType::Xz, 3, 1, x.0, x.1),
            run(BlockType::Adc, 4, 1, a.0, a.1),
            run(BlockType::ZeroFill, 5, 1, 0, 0),
            // Out-of-bounds run skipped just as in `decompress_all`.
            run(BlockType::ZeroFill, 100, 1, 0, 0),
        ];

        // Put partition 1's stored runs after filler starting past p1_offset.
        let _ = append(&[0xDD; 19], p1_offset);
        let rf = append(&raw_full, p1_offset);
        let rs = append(&raw_short, p1_offset);
        let ig = append(&ignore_short, p1_offset);
        let rl = append(&raw_large, p1_offset);
        let p1_runs = vec![
            run(BlockType::Raw, 0, 1, rf.0, rf.1),
            run(BlockType::Raw, 1, 1, rs.0, rs.1),
            run(BlockType::Ignore, 2, 1, ig.0, ig.1),
            run(BlockType::Ignore, 3, 1, 0, 0),
            // Sector 4 is an unmapped gap.
            run(BlockType::Raw, 5, raw_large_sectors, rl.0, rl.1),
            // Trailing ZeroFill forces sparse length extension.
            run(BlockType::ZeroFill, 5 + raw_large_sectors, 2, 0, 0),
        ];

        let mut dmg = reader_with_data_offset(6, p0_runs, fork, p0_offset as u64);
        let mut p1 = dmg.partitions[0].clone();
        p1.id = 1;
        p1.block_map.first_sector = 8; // Leaves a 2-sector inter-partition gap.
        p1.block_map.sector_count = 7 + raw_large_sectors;
        p1.block_map.data_offset = p1_offset as u64;
        p1.block_map.block_runs = p1_runs;
        dmg.partitions.push(p1);

        let expected = dmg.decompress_all().unwrap();
        let expected_len = expected.len() as u64;
        assert_eq!(&expected[4 * 512..5 * 512], &adc_data[..]);

        // Fresh cursor from position 0.
        let mut streamed = Cursor::new(Vec::new());
        let written = dmg.decompress_all_to(&mut streamed).unwrap();
        assert_eq!(written, expected_len);
        assert_eq!(streamed.position(), expected_len);
        assert_eq!(streamed.into_inner(), expected);

        // Non-zero initial writer position preserves prefix bytes.
        let prefix = b"HEADER_123456789";
        let mut with_prefix = Cursor::new(prefix.to_vec());
        with_prefix.seek(SeekFrom::End(0)).unwrap();
        let written = dmg.decompress_all_to(&mut with_prefix).unwrap();
        assert_eq!(written, expected_len);
        assert_eq!(with_prefix.position(), prefix.len() as u64 + expected_len);
        let buf = with_prefix.into_inner();
        assert_eq!(&buf[..prefix.len()], prefix);
        assert_eq!(&buf[prefix.len()..], &expected[..]);

        // Reversed partition order leaves writer_pos < end_pos with max_end == total_bytes.
        let mut reversed_data = vec![0x11u8; 512];
        reversed_data.extend_from_slice(&[0x22u8; 512]);
        let mut rev = reader_with(1, vec![run(BlockType::Raw, 0, 1, 0, 512)], reversed_data);
        rev.partitions[0].block_map.first_sector = 1;
        let mut front = rev.partitions[0].clone();
        front.id = 1;
        front.block_map.first_sector = 0;
        front.block_map.block_runs = vec![run(BlockType::Raw, 0, 1, 512, 512)];
        rev.partitions.push(front);

        let rev_expected = rev.decompress_all().unwrap();
        let mut rev_out = Cursor::new(Vec::new());
        assert_eq!(rev.decompress_all_to(&mut rev_out).unwrap(), 1024);
        assert_eq!(rev_out.position(), 1024);
        assert_eq!(rev_out.into_inner(), rev_expected);
    }

    #[test]
    fn decompress_all_to_bypasses_in_memory_and_enforces_output_limit() {
        let mut dmg = mixed_partition();
        dmg.max_in_memory = Some(512);
        assert!(matches!(
            dmg.decompress_all().unwrap_err(),
            DppError::OutputTooLarge { .. }
        ));

        let mut out = Cursor::new(Vec::new());
        assert_eq!(dmg.decompress_all_to(&mut out).unwrap(), 2048);
        assert_mixed_partition(&out.into_inner());

        dmg.max_output = Some(1024);
        let mut out = Cursor::new(Vec::new());
        let err = dmg.decompress_all_to(&mut out).unwrap_err();
        assert!(
            matches!(
                err,
                DppError::OutputTooLarge {
                    size: 2048,
                    limit: 1024
                }
            ),
            "{err:?}"
        );
        assert!(out.into_inner().is_empty());
    }

    #[test]
    fn decompress_all_to_validation_parity() {
        // Empty / zero-sector image.
        let mut empty = reader_with(0, vec![], vec![]);
        assert_bad_block_map(
            empty
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Overlapping runs in a partition.
        let mut overlap = reader_with(
            2,
            vec![
                run(BlockType::Raw, 0, 1, 0, 512),
                run(BlockType::Raw, 0, 1, 0, 512),
            ],
            vec![0xAB; 512],
        );
        assert_bad_block_map(
            overlap
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Raw run declaring fewer bytes than it stores.
        let mut oversized_raw =
            reader_with(1, vec![run(BlockType::Raw, 0, 1, 0, 513)], vec![0xAB; 513]);
        assert_bad_block_map(
            oversized_raw
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Raw run past data fork.
        let mut raw_past_fork = reader_with_data_offset(
            1,
            vec![run(BlockType::Raw, 0, 1, 0, 512)],
            vec![0xAB; 512],
            1,
        );
        assert_bad_block_map(
            raw_past_fork
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Stored bytes budget exceeded (including zero-sector compressed runs).
        let stored = zlib_compress(&[0xEF; 512]);
        let len = stored.len() as u64;
        let mut stored_budget = reader_with(
            1,
            vec![
                run(BlockType::Zlib, 0, 0, 0, len),
                run(BlockType::Zlib, 0, 0, 0, len),
            ],
            stored,
        );
        assert_bad_block_map(
            stored_budget
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Decoded bytes budget exceeded across overlapping partitions.
        let first = zlib_compress(&[0xAA; 512]);
        let second = zlib_compress(&[0xBB; 512]);
        let first_len = first.len() as u64;
        let second_len = second.len() as u64;
        let mut data = first;
        data.extend_from_slice(&second);
        let mut decoded_budget =
            reader_with(1, vec![run(BlockType::Zlib, 0, 1, 0, first_len)], data);
        let mut p2 = decoded_budget.partitions[0].clone();
        p2.id = 1;
        p2.block_map.first_sector = 0;
        p2.block_map.sector_count = 1;
        p2.block_map.block_runs = vec![run(BlockType::Zlib, 0, 1, first_len, second_len)];
        decoded_budget.partitions.push(p2);
        assert_bad_block_map(
            decoded_budget
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Compressed block over MAX_BLOCK_BYTES.
        let sectors = MAX_BLOCK_BYTES / SECTOR_SIZE + 1;
        let compressed = zlib_compress(b"x");
        let len = compressed.len() as u64;
        let mut big_block = reader_with(
            sectors,
            vec![run(BlockType::Zlib, 0, sectors, 0, len)],
            compressed,
        );
        assert_bad_block_map(
            big_block
                .decompress_all_to(&mut Cursor::new(Vec::new()))
                .unwrap_err(),
        );

        // Writer starting near u64::MAX rejects overflow before writing.
        struct NearEndWriter {
            pos: u64,
            wrote: bool,
        }
        impl Write for NearEndWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.wrote = true;
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Seek for NearEndWriter {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                match pos {
                    SeekFrom::Current(0) => Ok(self.pos),
                    _ => Err(std::io::Error::other("unexpected seek")),
                }
            }
        }
        let mut dmg = mixed_partition();
        let mut near_end = NearEndWriter {
            pos: u64::MAX - 10,
            wrote: false,
        };
        let err = dmg.decompress_all_to(&mut near_end).unwrap_err();
        assert!(
            matches!(&err, DppError::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{err:?}"
        );
        assert!(!near_end.wrote);
    }

    #[test]
    fn test_decode_exact_rejects_a_short_block() {
        // Decodes to 32 bytes while the block map claims 64. The trailing 32
        // bytes used to stay zeroed and were handed back as recovered data.
        let compressed = zlib_compress(&[0xAB; 32]);
        let mut decoder = flate2::read::ZlibDecoder::new(Cursor::new(compressed));
        let mut output = [0u8; 64];

        let err = decode_exact(&mut decoder, &mut output, "zlib").unwrap_err();

        assert!(matches!(err, DppError::Decompression(_)), "got {err:?}");
    }
}
