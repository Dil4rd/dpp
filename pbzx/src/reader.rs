//! PBZX archive reader implementation.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

use byteorder::{BigEndian, ReadBytesExt};

#[cfg(feature = "parallel")]
use rayon::prelude::*;

use crate::codec::decode_chunk;
use crate::error::{PbzxError, Result};
use crate::format::{CHUNK_HEADER_SIZE, ChunkHeader, Codec, HEADER_SIZE, PBZX_MAGIC, PbzxHeader};
use crate::read_exact_bounded;

/// Upper bound on the capacity pre-reserved for a decompressed chunk.
///
/// `uncompressed_size` is an untrusted chunk-header field, so it only hints the
/// reservation; the buffer still grows to whatever the decoder actually emits.
/// This keeps a crafted value from reserving gigabytes up front.
#[cfg(feature = "parallel")]
const MAX_DECOMPRESS_PREALLOC: usize = 16 * 1024 * 1024;

/// A reader for PBZX archives.
///
/// This struct provides methods to read and decompress PBZX archives.
/// It supports streaming decompression to minimize memory usage.
///
/// # Example
///
/// ```no_run
/// use pbzx::PbzxReader;
/// use std::fs::File;
/// use std::io::BufReader;
///
/// let file = File::open("Payload").unwrap();
/// let reader = BufReader::new(file);
/// let mut pbzx = PbzxReader::new(reader).unwrap();
///
/// // Decompress to a file
/// let mut output = File::create("output.cpio").unwrap();
/// pbzx.decompress_to(&mut output).unwrap();
/// ```
pub struct PbzxReader<R> {
    reader: R,
    header: PbzxHeader,
    codec: Codec,
    current_offset: u64,
    total_decompressed: u64,
}

impl<R: Read> PbzxReader<R> {
    /// Create a new PBZX reader from a Read source.
    ///
    /// This reads and validates the PBZX header. Any `pbz?` magic with a known
    /// [`Codec`] is accepted; anything else is [`PbzxError::InvalidMagic`].
    pub fn new(mut reader: R) -> Result<Self> {
        let header = Self::read_header(&mut reader)?;

        let Some(codec) = header.codec() else {
            return Err(PbzxError::InvalidMagic(header.magic));
        };

        Ok(Self {
            reader,
            header,
            codec,
            current_offset: HEADER_SIZE as u64,
            total_decompressed: 0,
        })
    }

    /// Get the PBZX header.
    pub fn header(&self) -> &PbzxHeader {
        &self.header
    }

    /// The codec the header's magic selects.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    /// Turn the reader into a [`Read`] over the decompressed stream.
    ///
    /// Chunks are decoded one at a time as the stream is read, so memory is
    /// bounded by one chunk rather than the whole payload.
    pub fn into_stream(self) -> ChunkStream<R> {
        ChunkStream {
            inner: self,
            buf: Vec::new(),
            pos: 0,
            done: false,
        }
    }

    /// Uncompressed chunk size declared by the header.
    pub fn chunk_size(&self) -> u64 {
        self.header.chunk_size
    }

    /// Get the total bytes decompressed so far.
    pub fn total_decompressed(&self) -> u64 {
        self.total_decompressed
    }

    fn read_header(reader: &mut R) -> Result<PbzxHeader> {
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;

        let chunk_size = reader.read_u64::<BigEndian>()?;

        Ok(PbzxHeader { magic, chunk_size })
    }

    /// Read the next chunk header, if any.
    fn read_chunk_header(&mut self) -> Result<Option<ChunkHeader>> {
        let uncompressed_size = match self.reader.read_u64::<BigEndian>() {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e.into()),
        };

        let compressed_size = self.reader.read_u64::<BigEndian>()?;

        self.current_offset += CHUNK_HEADER_SIZE as u64;

        // DELIBERATE(fatal): chunk sizes are the stream position, so this one
        // cannot be relaxed into a recoverable deviation.
        //
        // A zero-length chunk header is only ever a terminator. Apple's own
        // payloads simply run to EOF instead -- the fixture has 255 chunks and
        // no marker -- so one appearing with data behind it is corruption, and
        // treating it as a clean end would silently truncate the archive.
        if uncompressed_size == 0 && compressed_size == 0 {
            let mut probe = [0u8; 1];
            return match self.reader.read(&mut probe) {
                Ok(0) => Ok(None),
                Ok(_) => Err(PbzxError::InvalidChunk {
                    offset: self.current_offset - CHUNK_HEADER_SIZE as u64,
                    message: "zero-length chunk header followed by more data".to_string(),
                }),
                Err(e) => Err(e.into()),
            };
        }

        Ok(Some(ChunkHeader {
            uncompressed_size,
            compressed_size,
        }))
    }

    /// Read the next chunk's header and data, if any.
    fn read_chunk(&mut self) -> Result<Option<ReadChunk>> {
        let Some(header) = self.read_chunk_header()? else {
            return Ok(None);
        };
        let offset = self.current_offset;
        let data = read_exact_bounded(&mut self.reader, header.compressed_size)?;
        self.current_offset += header.compressed_size;
        Ok(Some(ReadChunk {
            header,
            offset,
            data,
        }))
    }

    /// Decompress the next chunk to `writer`, returning its size, or `None`
    /// once the chunks run out.
    fn decompress_next<W: Write>(&mut self, writer: &mut W) -> Result<Option<u64>> {
        let Some(chunk) = self.read_chunk()? else {
            return Ok(None);
        };
        let n = if chunk.header.is_uncompressed() {
            writer.write_all(&chunk.data)?;
            chunk.data.len() as u64
        } else {
            decode_chunk(
                self.codec,
                &chunk.data,
                chunk.header.uncompressed_size,
                chunk.offset,
                writer,
            )?
        };
        self.total_decompressed += n;
        Ok(Some(n))
    }

    /// Decompress the entire PBZX archive to a writer.
    ///
    /// Returns the total number of bytes written.
    pub fn decompress_to<W: Write>(&mut self, writer: &mut W) -> Result<u64> {
        let start = self.total_decompressed;
        while self.decompress_next(writer)?.is_some() {}
        Ok(self.total_decompressed - start)
    }

    /// Decompress to a `Vec<u8>`.
    ///
    /// Note: This loads the entire decompressed content into memory.
    /// For large archives, prefer `decompress_to` with a file writer.
    pub fn decompress(&mut self) -> Result<Vec<u8>> {
        let mut output = Vec::new();
        self.decompress_to(&mut output)?;
        Ok(output)
    }
}

/// A streaming [`Read`] over a pbz? container's decompressed bytes, from
/// [`PbzxReader::into_stream`].
///
/// A decode error surfaces as an [`io::Error`] whose inner error is the
/// [`PbzxError`]; I/O errors pass through unchanged. After an error the stream
/// returns end of file.
pub struct ChunkStream<R> {
    inner: PbzxReader<R>,
    buf: Vec<u8>,
    pos: usize,
    done: bool,
}

impl<R> ChunkStream<R> {
    /// The container header.
    pub fn header(&self) -> &PbzxHeader {
        &self.inner.header
    }

    /// The codec the header's magic selects.
    pub fn codec(&self) -> Codec {
        self.inner.codec
    }
}

impl<R: Read> Read for ChunkStream<R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.buf.len() {
            if self.done || dst.is_empty() {
                return Ok(0);
            }
            self.buf.clear();
            self.pos = 0;
            match self.inner.decompress_next(&mut self.buf) {
                Ok(Some(_)) => {}
                Ok(None) => self.done = true,
                Err(e) => {
                    self.done = true;
                    return Err(match e {
                        PbzxError::Io(e) => e,
                        other => io::Error::new(io::ErrorKind::InvalidData, other),
                    });
                }
            }
        }
        let n = dst.len().min(self.buf.len() - self.pos);
        dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// A chunk read from the archive, ready for decompression.
struct ReadChunk {
    /// The chunk header
    header: ChunkHeader,
    /// Offset of this chunk in the file (for error reporting)
    offset: u64,
    /// The raw (possibly compressed) data
    data: Vec<u8>,
}

#[cfg(feature = "parallel")]
impl<R: Read> PbzxReader<R> {
    /// Read all chunks into memory sequentially.
    fn read_all_chunks(&mut self) -> Result<Vec<ReadChunk>> {
        let mut chunks = Vec::new();
        while let Some(chunk) = self.read_chunk()? {
            chunks.push(chunk);
        }
        Ok(chunks)
    }

    /// Decompress the entire PBZX archive using parallel decompression.
    ///
    /// Uses rayon to decompress all chunks in parallel across multiple
    /// threads, then concatenates results in chunk order.
    ///
    /// Returns the total number of bytes written.
    pub fn decompress_parallel_to<W: Write>(&mut self, writer: &mut W) -> Result<u64> {
        let output = self.decompress_parallel()?;
        let len = output.len() as u64;
        writer.write_all(&output)?;
        Ok(len)
    }

    /// Decompress the entire PBZX archive using parallel decompression.
    ///
    /// Uses rayon to decompress all chunks in parallel across multiple
    /// threads, whatever the codec, then concatenates results in chunk order.
    ///
    /// Returns the decompressed data as a `Vec<u8>`.
    pub fn decompress_parallel(&mut self) -> Result<Vec<u8>> {
        let chunks = self.read_all_chunks()?;
        let codec = self.codec;

        // Parallel decompress each chunk. Collecting into a `Result` stops
        // scheduling further chunks once one fails, rather than decoding the
        // rest of a corrupt archive only to discard it.
        let decoded: Vec<Vec<u8>> = chunks
            .into_par_iter()
            .map(|chunk| decompress_chunk(codec, chunk))
            .collect::<Result<_>>()?;

        // Concatenate in order
        let total_size = decoded.iter().map(Vec::len).sum();
        let mut output = Vec::with_capacity(total_size);
        for chunk in decoded {
            output.extend_from_slice(&chunk);
        }

        self.total_decompressed = output.len() as u64;
        Ok(output)
    }
}

/// Decompress a single chunk (used by parallel decompression).
#[cfg(feature = "parallel")]
fn decompress_chunk(codec: Codec, chunk: ReadChunk) -> Result<Vec<u8>> {
    if chunk.header.is_uncompressed() {
        return Ok(chunk.data);
    }

    let declared = chunk.header.uncompressed_size;
    let mut decompressed = Vec::with_capacity(
        usize::try_from(declared)
            .unwrap_or(usize::MAX)
            .min(MAX_DECOMPRESS_PREALLOC),
    );
    decode_chunk(
        codec,
        &chunk.data,
        declared,
        chunk.offset,
        &mut decompressed,
    )?;
    Ok(decompressed)
}

impl<R: Read + Seek> PbzxReader<R> {
    /// Reset the reader to the beginning of the chunks.
    pub fn reset(&mut self) -> Result<()> {
        self.reader.seek(SeekFrom::Start(HEADER_SIZE as u64))?;
        self.current_offset = HEADER_SIZE as u64;
        self.total_decompressed = 0;
        Ok(())
    }

    /// Get information about all chunks without decompressing.
    pub fn chunk_info(&mut self) -> Result<Vec<ChunkInfo>> {
        self.reset()?;
        let mut chunks = Vec::new();
        let mut index = 0;

        while let Some(header) = self.read_chunk_header()? {
            let offset = self.current_offset;

            chunks.push(ChunkInfo {
                index,
                offset,
                compressed_size: header.compressed_size,
                uncompressed_size: header.uncompressed_size,
                is_compressed: !header.is_uncompressed(),
            });

            // Skip the chunk data. `compressed_size` is untrusted: cast with
            // `as i64`, a value past i64::MAX became a backward seek that could
            // land on this same header and loop forever. Rejecting it keeps
            // every skip non-negative, so each pass moves past at least the
            // 16-byte header.
            let overflow = || PbzxError::InvalidChunk {
                offset,
                message: format!(
                    "compressed size {} exceeds any seekable stream",
                    header.compressed_size
                ),
            };
            let skip = i64::try_from(header.compressed_size).map_err(|_| overflow())?;
            self.reader.seek(SeekFrom::Current(skip))?;
            self.current_offset = self
                .current_offset
                .checked_add(header.compressed_size)
                .ok_or_else(overflow)?;
            index += 1;
        }

        self.reset()?;
        Ok(chunks)
    }
}

/// Information about a single chunk in the archive.
#[derive(Debug, Clone)]
pub struct ChunkInfo {
    /// Chunk index (0-based)
    pub index: usize,
    /// Offset of chunk data in the file
    pub offset: u64,
    /// Compressed size in bytes
    pub compressed_size: u64,
    /// Uncompressed size in bytes
    pub uncompressed_size: u64,
    /// Whether this chunk is compressed
    pub is_compressed: bool,
}

impl ChunkInfo {
    /// Get the compression ratio for this chunk.
    pub fn compression_ratio(&self) -> f64 {
        if self.uncompressed_size == 0 {
            1.0
        } else {
            self.compressed_size as f64 / self.uncompressed_size as f64
        }
    }
}

/// Open a PBZX file for reading.
///
/// This is a convenience function that opens a file and creates a PbzxReader.
///
/// # Example
///
/// ```no_run
/// use pbzx::open;
///
/// let mut reader = pbzx::open("Payload").unwrap();
/// let data = reader.decompress().unwrap();
/// ```
pub fn open<P: AsRef<Path>>(path: P) -> Result<PbzxReader<BufReader<File>>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    PbzxReader::new(reader)
}

/// Check if a file is a valid PBZX archive.
///
/// This only checks the magic bytes without reading the entire file. Only the
/// `pbzx` (LZMA) magic counts here, as it always has; use
/// [`Codec::from_magic`] to recognise the whole `pbz?` family.
pub fn is_pbzx<P: AsRef<Path>>(path: P) -> Result<bool> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 4];

    match file.read_exact(&mut magic) {
        Ok(()) => Ok(magic == PBZX_MAGIC),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[cfg(feature = "parallel")]
mod parallel_tests;
