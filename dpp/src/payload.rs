//! Opening a component payload (PBZX- or gzip-compressed CPIO) under a size
//! limit.

use std::io::{BufRead, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{DppError, Result};

/// Sum of the chunk sizes a PBZX stream declares, rejecting it when a limit is
/// set and the total — or any single chunk — exceeds it.
///
/// Reads only the chunk headers. Decoding stops each chunk at its declared
/// size, so the declared total bounds what decompression can produce, and
/// checking it here refuses a payload before any of it is decompressed.
fn check_declared_size<R: Read + Seek>(
    reader: &mut R,
    limit: Option<u64>,
    what: &'static str,
) -> Result<u64> {
    let start = reader.stream_position()?;
    let chunks = pbzx::PbzxReader::new(&mut *reader)?.chunk_info()?;
    reader.seek(SeekFrom::Start(start))?;

    let mut total = 0u64;
    for chunk in &chunks {
        total = total.saturating_add(chunk.uncompressed_size);
    }
    if let Some(limit) = limit
        && total > limit
    {
        return Err(DppError::LimitExceeded {
            what,
            size: total,
            limit,
        });
    }
    Ok(total)
}

/// Decompress a PBZX stream into memory, refusing one that declares more than
/// `limit` bytes before decoding any of it.
pub fn pbzx_archive<R: Read + Seek>(mut reader: R, limit: Option<u64>) -> Result<pbzx::Archive> {
    check_declared_size(&mut reader, limit, "payload")?;
    Ok(pbzx::Archive::from_reader(reader)?)
}

/// How a component payload is encoded.
///
/// Current installers use PBZX, but older and simpler packages (Apple's font
/// installers among them) carry gzip-compressed CPIO, and a payload can also
/// be bare CPIO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Pbzx,
    Gzip,
    Cpio,
}

/// Identify a payload's encoding from its first bytes, leaving the reader
/// where it was. Anything unrecognised is treated as PBZX, so it fails with
/// PBZX's magic error.
fn sniff<R: Read + Seek>(reader: &mut R) -> Result<Encoding> {
    let start = reader.stream_position()?;
    let mut magic = Vec::with_capacity(6);
    (&mut *reader).take(6).read_to_end(&mut magic)?;
    reader.seek(SeekFrom::Start(start))?;

    Ok(if magic.starts_with(&[0x1f, 0x8b]) {
        Encoding::Gzip
    } else if matches!(&magic[..], b"070701" | b"070702" | b"070707") {
        Encoding::Cpio
    } else {
        Encoding::Pbzx
    })
}

/// An error from decoding gzip, as opposed to one from writing the output.
///
/// `io::copy` returns both kinds as `io::Error`; the decoder's is wrapped in
/// this so [`classify`] can tell damaged input from a failing disk.
#[derive(Debug)]
struct CorruptGzip(String);

impl std::fmt::Display for CorruptGzip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CorruptGzip {}

/// A gzip decoder whose "the data is damaged" errors are marked as such.
struct GzipReader<R>(flate2::bufread::MultiGzDecoder<R>);

impl<R: BufRead> Read for GzipReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::io::ErrorKind::{InvalidData, InvalidInput, UnexpectedEof};
        self.0.read(buf).map_err(|e| match e.kind() {
            InvalidInput | InvalidData | UnexpectedEof => {
                std::io::Error::new(e.kind(), CorruptGzip(e.to_string()))
            }
            _ => e,
        })
    }
}

/// An error from copying a payload: damaged gzip is a decompression error,
/// like the PBZX path's, and anything else stays an I/O error.
fn classify(err: std::io::Error) -> DppError {
    match err
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<CorruptGzip>())
    {
        Some(CorruptGzip(message)) => DppError::Pbzx(pbzx::PbzxError::Decompression(format!(
            "corrupt gzip payload: {message}"
        ))),
        None => DppError::Io(err),
    }
}

/// A reader yielding the CPIO archive of a gzip or bare-CPIO payload.
///
/// Takes a buffered reader so the gzip decoder reads from its buffer rather
/// than adding one of its own.
fn cpio_stream<'a, R: BufRead + 'a>(encoding: Encoding, reader: R) -> Box<dyn Read + 'a> {
    match encoding {
        Encoding::Gzip => Box::new(GzipReader(flate2::bufread::MultiGzDecoder::new(reader))),
        Encoding::Cpio | Encoding::Pbzx => Box::new(reader),
    }
}

/// Copy `reader` into `writer`, refusing to write more than `limit` bytes.
///
/// Gzip declares no trustworthy uncompressed size, so the limit is enforced
/// while decoding. When it is exceeded, the `size` reported is `limit + 1`:
/// how much more there was is never decoded.
fn copy_limited<R: Read, W: Write>(
    mut reader: R,
    writer: &mut W,
    limit: Option<u64>,
    what: &'static str,
) -> Result<u64> {
    let Some(limit) = limit else {
        return std::io::copy(&mut reader, writer).map_err(classify);
    };
    let n = std::io::copy(&mut reader.take(limit.saturating_add(1)), writer).map_err(classify)?;
    if n > limit {
        return Err(DppError::LimitExceeded {
            what,
            size: n,
            limit,
        });
    }
    Ok(n)
}

/// Decompress a component's payload into memory.
///
/// Handles PBZX, gzip and bare CPIO payloads. The compressed payload is read
/// under the package's file limit, and the decompressed size under `limit`
/// (normally [`crate::Limits::payload`]). For payloads too large to hold, use
/// [`open_payload_streaming`].
///
/// How early a payload over `limit` is refused depends on its encoding. A PBZX
/// payload declares its size, so it is refused from its chunk headers before
/// any of it is decoded. A gzip payload declares no usable size: decoding stops
/// once it passes `limit`, and the error reports `limit + 1`. A bare CPIO
/// payload is refused by its length.
pub fn open_payload<R: Read + Seek>(
    pkg: &mut xara::PkgReader<R>,
    component: &str,
    limit: Option<u64>,
) -> Result<pbzx::Archive> {
    payload_archive(pkg.payload(component)?, limit)
}

/// The most a deflate stream can expand, about 1032 to 1.
const MAX_GZIP_RATIO: u64 = 1032;

/// How much to reserve before decoding a gzip payload.
///
/// The trailer's `ISIZE` is the decoded length modulo 2^32, written by
/// whoever made the file, so it is only a hint: it is held to what the
/// compressed length could possibly expand to, and to `limit`. A wrong hint
/// costs a reallocation, never more than the limit allows.
fn gzip_capacity_hint(data: &[u8], limit: Option<u64>) -> u64 {
    // A gzip member is at least a 10-byte header and an 8-byte trailer.
    if data.len() < 18 {
        return 0;
    }
    let Some(tail) = data.last_chunk::<4>() else {
        return 0;
    };
    let declared = u64::from(u32::from_le_bytes(*tail));
    let possible = (data.len() as u64).saturating_mul(MAX_GZIP_RATIO);
    let hint = declared.min(possible);
    limit.map_or(hint, |limit| hint.min(limit))
}

/// Decode a PBZX, gzip or bare CPIO payload into memory under `limit`.
///
/// Takes the payload by value so a bare CPIO one is adopted as it is, and a
/// gzip one is dropped as soon as it has been decoded.
pub(crate) fn payload_archive(data: Vec<u8>, limit: Option<u64>) -> Result<pbzx::Archive> {
    match sniff(&mut Cursor::new(&data[..]))? {
        Encoding::Pbzx => pbzx_archive(Cursor::new(data), limit),
        Encoding::Cpio => {
            let size = data.len() as u64;
            if let Some(limit) = limit
                && size > limit
            {
                return Err(DppError::LimitExceeded {
                    what: "payload",
                    size,
                    limit,
                });
            }
            Ok(pbzx::Archive::from_cpio_vec(data)?)
        }
        Encoding::Gzip => {
            let mut cpio = Vec::new();
            // Only a hint: if the reservation fails the Vec grows as it fills.
            let hint = usize::try_from(gzip_capacity_hint(&data, limit)).unwrap_or(0);
            let _ = cpio.try_reserve_exact(hint);
            copy_limited(
                cpio_stream(Encoding::Gzip, &data[..]),
                &mut cpio,
                limit,
                "payload",
            )?;
            drop(data);
            Ok(pbzx::Archive::from_cpio_vec(cpio)?)
        }
    }
}

/// Decompress a component's payload into a temporary file and read it from
/// there, holding none of it in memory.
///
/// `max_output` (normally [`crate::Limits::output`]) bounds what is written
/// to disk. A PBZX payload declaring more is refused from its chunk headers
/// before anything is written. A gzip payload declares no usable size, so it is
/// refused once decoding passes the limit, after up to `max_output` bytes have
/// been written to a temporary file (removed on return); keep the limit low
/// when reading untrusted packages. A bare CPIO payload is refused by its
/// length.
pub fn open_payload_streaming<R: Read + Seek>(
    pkg: &mut xara::PkgReader<R>,
    component: &str,
    max_output: Option<u64>,
) -> Result<StreamedPayload> {
    let mut compressed = tempfile::tempfile()?;
    {
        let mut writer = BufWriter::new(&mut compressed);
        pkg.payload_to(component, &mut writer)?;
        writer.flush()?;
    }
    compressed.seek(SeekFrom::Start(0))?;
    streamed_payload(BufReader::new(compressed), max_output)
}

/// Decode a PBZX, gzip or bare CPIO payload into a temporary file under
/// `max_output`. A bare CPIO payload is already plain CPIO, so its file is
/// read as it is instead of being copied to a second one.
fn streamed_payload(
    mut compressed: BufReader<std::fs::File>,
    max_output: Option<u64>,
) -> Result<StreamedPayload> {
    let encoding = sniff(&mut compressed)?;
    if encoding == Encoding::Cpio {
        let size = compressed.seek(SeekFrom::End(0))?;
        if let Some(limit) = max_output
            && size > limit
        {
            return Err(DppError::LimitExceeded {
                what: "payload output",
                size,
                limit,
            });
        }
        compressed.seek(SeekFrom::Start(0))?;
        return Ok(StreamedPayload {
            cpio: pbzx::CpioReader::new(compressed),
            size,
        });
    }
    if encoding == Encoding::Pbzx {
        check_declared_size(&mut compressed, max_output, "payload output")?;
    }

    let mut cpio = tempfile::tempfile()?;
    let size = {
        let mut writer = BufWriter::new(&mut cpio);
        let n = match encoding {
            Encoding::Pbzx => pbzx::PbzxReader::new(compressed)?.decompress_to(&mut writer)?,
            _ => copy_limited(
                cpio_stream(encoding, compressed),
                &mut writer,
                max_output,
                "payload output",
            )?,
        };
        writer.flush()?;
        n
    };
    cpio.seek(SeekFrom::Start(0))?;

    Ok(StreamedPayload {
        cpio: pbzx::CpioReader::new(BufReader::new(cpio)),
        size,
    })
}

/// A payload decompressed to a temporary file, read with a
/// [`pbzx::CpioReader`]. Returned by [`open_payload_streaming`].
pub struct StreamedPayload {
    cpio: pbzx::CpioReader<BufReader<std::fs::File>>,
    size: u64,
}

impl StreamedPayload {
    /// Decompressed (CPIO) size in bytes.
    pub fn decompressed_size(&self) -> u64 {
        self.size
    }

    /// List every entry.
    pub fn list(&mut self) -> Result<Vec<pbzx::FileEntry>> {
        Ok(self.cpio.list()?)
    }

    /// Read one file into memory.
    pub fn extract_file(&mut self, path: &str) -> Result<Vec<u8>> {
        Ok(self.cpio.extract_file(path)?)
    }

    /// Extract every entry under `dest`.
    pub fn extract_all<P: AsRef<Path>>(&mut self, dest: P) -> Result<pbzx::ExtractStats> {
        Ok(self.cpio.extract_all(dest)?)
    }

    /// Extract the entries under `base_path` into `dest`.
    pub fn extract_path<P: AsRef<Path>>(
        &mut self,
        base_path: &str,
        dest: P,
    ) -> Result<pbzx::ExtractStats> {
        Ok(self.cpio.extract_path(base_path, dest)?)
    }

    /// The underlying CPIO reader.
    pub fn cpio_mut(&mut self) -> &mut pbzx::CpioReader<BufReader<std::fs::File>> {
        &mut self.cpio
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pbzx_of(cpio: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer = pbzx::PbzxWriter::new(&mut out).compression_level(0);
        writer.write_cpio(cpio).unwrap();
        writer.finish().unwrap();
        out
    }

    fn sample_cpio(size: usize) -> Vec<u8> {
        let mut builder = pbzx::CpioBuilder::new();
        builder.add_file("blob", &vec![7u8; size], 0o644);
        builder.finish()
    }

    #[test]
    fn payload_within_the_limit_decodes() {
        let cpio = sample_cpio(4096);
        let archive = pbzx_archive(Cursor::new(pbzx_of(&cpio)), Some(1 << 20)).unwrap();
        assert_eq!(archive.cpio_data(), &cpio[..]);
    }

    #[test]
    fn payload_over_the_limit_is_refused_before_decoding() {
        let cpio = sample_cpio(64 * 1024);
        let Err(err) = pbzx_archive(Cursor::new(pbzx_of(&cpio)), Some(1024)) else {
            panic!("a payload over the limit must be refused");
        };
        assert!(
            matches!(
                err,
                DppError::LimitExceeded {
                    what: "payload",
                    limit: 1024,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(err.limit_exceeded().map(|(_, l)| l), Some(1024));
    }

    #[test]
    fn no_limit_means_unbounded() {
        let cpio = sample_cpio(64 * 1024);
        assert!(pbzx_archive(Cursor::new(pbzx_of(&cpio)), None).is_ok());
    }

    /// A chunk that declares far more than the limit is refused from its
    /// header, so even the parallel decoder never buffers it.
    #[test]
    fn huge_declared_chunk_is_refused_from_its_header() {
        let mut data = b"pbzx".to_vec();
        data.extend_from_slice(&(16u64 << 20).to_be_bytes());
        data.extend_from_slice(&(1u64 << 40).to_be_bytes()); // declared output
        data.extend_from_slice(&8u64.to_be_bytes()); // compressed length
        data.extend_from_slice(&[0u8; 8]);
        let Err(err) = pbzx_archive(Cursor::new(data), Some(DEFAULT)) else {
            panic!("a chunk declaring 1 TiB must be refused");
        };
        assert_eq!(err.limit_exceeded(), Some((1 << 40, DEFAULT)));
    }

    fn gzip_of(cpio: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(cpio).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn encodings_are_sniffed_from_the_magic() {
        let cpio = sample_cpio(16);
        let sniffed = |data: Vec<u8>| sniff(&mut Cursor::new(data)).unwrap();
        assert_eq!(sniffed(pbzx_of(&cpio)), Encoding::Pbzx);
        assert_eq!(sniffed(gzip_of(&cpio)), Encoding::Gzip);
        assert_eq!(sniffed(cpio.clone()), Encoding::Cpio);
        assert_eq!(sniffed(Vec::new()), Encoding::Pbzx);
    }

    #[test]
    fn gzip_payload_decodes() {
        let cpio = sample_cpio(4096);
        let archive = payload_archive(gzip_of(&cpio), Some(1 << 20)).unwrap();
        assert_eq!(archive.cpio_data(), &cpio[..]);
        assert_eq!(archive.extract_file("blob").unwrap(), vec![7u8; 4096]);
    }

    #[test]
    fn bare_cpio_payload_decodes() {
        let cpio = sample_cpio(4096);
        let archive = payload_archive(cpio.clone(), None).unwrap();
        assert_eq!(archive.cpio_data(), &cpio[..]);
    }

    #[test]
    fn pbzx_payload_still_decodes() {
        let cpio = sample_cpio(4096);
        let archive = payload_archive(pbzx_of(&cpio), None).unwrap();
        assert_eq!(archive.cpio_data(), &cpio[..]);
    }

    /// Gzip declares no usable size, so the limit stops decoding part-way.
    #[test]
    fn gzip_payload_over_the_limit_is_refused() {
        let cpio = sample_cpio(64 * 1024);
        let Err(err) = payload_archive(gzip_of(&cpio), Some(1024)) else {
            panic!("a gzip payload over the limit must be refused");
        };
        assert_eq!(err.limit_exceeded(), Some((1025, 1024)));
    }

    #[test]
    fn gzip_payload_exactly_at_the_limit_decodes() {
        let cpio = sample_cpio(1000);
        let limit = cpio.len() as u64;
        assert!(payload_archive(gzip_of(&cpio), Some(limit)).is_ok());
    }

    /// A temporary file holding `bytes`, rewound, as `open_payload_streaming`
    /// hands to `streamed_payload`.
    fn tempfile_with(bytes: &[u8]) -> BufReader<std::fs::File> {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        BufReader::new(file)
    }

    /// Stream `payload` to a temporary file and check it holds `cpio`.
    fn assert_streams(payload: Vec<u8>, cpio: &[u8]) {
        let mut streamed = streamed_payload(tempfile_with(&payload), Some(1 << 20)).unwrap();
        assert_eq!(streamed.decompressed_size(), cpio.len() as u64);
        assert_eq!(streamed.extract_file("blob").unwrap(), vec![7u8; 4096]);
    }

    #[test]
    fn gzip_payload_streams() {
        let cpio = sample_cpio(4096);
        assert_streams(gzip_of(&cpio), &cpio);
    }

    #[test]
    fn bare_cpio_payload_streams() {
        let cpio = sample_cpio(4096);
        assert_streams(cpio.clone(), &cpio);
    }

    #[test]
    fn pbzx_payload_streams() {
        let cpio = sample_cpio(4096);
        assert_streams(pbzx_of(&cpio), &cpio);
    }

    #[test]
    fn gzip_payload_over_the_output_limit_is_refused_while_streaming() {
        let cpio = sample_cpio(64 * 1024);
        let Err(err) = streamed_payload(tempfile_with(&gzip_of(&cpio)), Some(1024)) else {
            panic!("a gzip payload over the output limit must be refused");
        };
        assert_eq!(err.limit_exceeded(), Some((1025, 1024)));
    }

    #[test]
    fn pbzx_payload_over_the_output_limit_is_refused_while_streaming() {
        let cpio = sample_cpio(64 * 1024);
        let Err(err) = streamed_payload(tempfile_with(&pbzx_of(&cpio)), Some(1024)) else {
            panic!("a PBZX payload over the output limit must be refused");
        };
        assert_eq!(
            err.limit_exceeded(),
            Some((cpio.len() as u64, 1024)),
            "{err:?}"
        );
    }

    #[test]
    fn gzip_capacity_hint_follows_the_trailer_within_bounds() {
        let cpio = sample_cpio(64 * 1024);
        let gz = gzip_of(&cpio);
        // An honest trailer is used as it is.
        assert_eq!(gzip_capacity_hint(&gz, None), cpio.len() as u64);
        // The limit caps it.
        assert_eq!(gzip_capacity_hint(&gz, Some(1000)), 1000);
        // A trailer claiming 4 GiB of output for a tiny file is held to what
        // the compressed length could expand to.
        let mut lying = gzip_of(b"tiny");
        let at = lying.len() - 4;
        lying[at..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            gzip_capacity_hint(&lying, None),
            lying.len() as u64 * MAX_GZIP_RATIO
        );
        // Too short to be a gzip member: no hint.
        assert_eq!(gzip_capacity_hint(&[0x1f, 0x8b, 8], None), 0);
        assert_eq!(gzip_capacity_hint(&[], None), 0);
    }

    /// A bare CPIO payload is adopted, not copied.
    #[test]
    fn bare_cpio_payload_is_not_copied() {
        let cpio = sample_cpio(4096);
        let ptr = cpio.as_ptr();
        let archive = payload_archive(cpio, None).unwrap();
        assert_eq!(archive.cpio_data().as_ptr(), ptr);
    }

    #[test]
    fn bare_cpio_payload_over_the_limit_reports_its_size() {
        let cpio = sample_cpio(64 * 1024);
        let size = cpio.len() as u64;
        let Err(err) = payload_archive(cpio, Some(1024)) else {
            panic!("a bare CPIO payload over the limit must be refused");
        };
        assert_eq!(err.limit_exceeded(), Some((size, 1024)));
    }

    #[test]
    fn bare_cpio_payload_streams_under_the_output_limit() {
        let cpio = sample_cpio(4096);
        let mut streamed = streamed_payload(tempfile_with(&cpio), Some(cpio.len() as u64)).unwrap();
        assert_eq!(streamed.decompressed_size(), cpio.len() as u64);
        assert_eq!(streamed.extract_file("blob").unwrap(), vec![7u8; 4096]);

        let Err(err) = streamed_payload(tempfile_with(&cpio), Some(cpio.len() as u64 - 1)) else {
            panic!("a bare CPIO payload one byte over the output limit must be refused");
        };
        assert_eq!(
            err.limit_exceeded(),
            Some((cpio.len() as u64, cpio.len() as u64 - 1))
        );
    }

    /// The limit counts every gzip member together, so splitting a payload
    /// into small members does not get it past the cap.
    #[test]
    fn gzip_members_count_together_against_the_limit() {
        let mut two_members = gzip_of(&[1u8; 1000]);
        two_members.extend_from_slice(&gzip_of(&[2u8; 1000]));

        let Err(err) = payload_archive(two_members.clone(), Some(1999)) else {
            panic!("two 1000-byte members must not fit a 1999-byte limit");
        };
        assert_eq!(err.limit_exceeded(), Some((2000, 1999)));

        let archive = payload_archive(two_members, Some(2000)).unwrap();
        assert_eq!(archive.cpio_data().len(), 2000);
    }

    /// A stream that expands a thousandfold stops at the limit instead of
    /// being inflated.
    #[test]
    fn gzip_bomb_stops_at_the_limit() {
        let bomb = gzip_of(&vec![0u8; 16 << 20]);
        assert!(bomb.len() < 64 * 1024, "the bomb should compress well");
        let limit = 1 << 20;
        let Err(err) = payload_archive(bomb.clone(), Some(limit)) else {
            panic!("a 16 MiB payload must not fit a 1 MiB limit");
        };
        assert_eq!(err.limit_exceeded(), Some((limit + 1, limit)));

        let Err(err) = streamed_payload(tempfile_with(&bomb), Some(limit)) else {
            panic!("a 16 MiB payload must not fit a 1 MiB output limit");
        };
        assert_eq!(err.limit_exceeded(), Some((limit + 1, limit)));
    }

    /// Damaged gzip is a decompression error, as for PBZX, not a panic, a
    /// short archive or an I/O error.
    #[test]
    fn malformed_gzip_is_a_decompression_error() {
        let gz = gzip_of(&sample_cpio(64 * 1024));
        let truncated = gz[..gz.len() / 2].to_vec();
        let mut bad_method = vec![0x1f, 0x8b, 9, 0, 0, 0, 0, 0, 0, 0];
        bad_method.extend_from_slice(&[0u8; 16]);
        for bad in [
            truncated,
            vec![0x1f, 0x8b],
            vec![0x1f, 0x8b, 8, 0, 0, 0],
            bad_method,
        ] {
            let decompression =
                |err: &DppError| matches!(err, DppError::Pbzx(pbzx::PbzxError::Decompression(_)));
            let Err(err) = payload_archive(bad.clone(), None) else {
                panic!("malformed gzip must be refused in memory");
            };
            assert!(decompression(&err), "{err:?}");
            let Err(err) = streamed_payload(tempfile_with(&bad), None) else {
                panic!("malformed gzip must be refused streaming");
            };
            assert!(decompression(&err), "{err:?}");
        }
    }

    /// Only decoder errors are reclassified: a failing write stays an I/O
    /// error, as does anything else the reader reports.
    #[test]
    fn other_io_errors_stay_io_errors() {
        let disk = std::io::Error::new(std::io::ErrorKind::StorageFull, "disk full");
        assert!(matches!(classify(disk), DppError::Io(_)));
        let invalid_data = std::io::Error::new(std::io::ErrorKind::InvalidData, "not gzip's");
        assert!(matches!(classify(invalid_data), DppError::Io(_)));
    }

    #[test]
    fn gzip_payload_streams_exactly_at_the_output_limit() {
        let cpio = sample_cpio(1000);
        let limit = cpio.len() as u64;
        let streamed = streamed_payload(tempfile_with(&gzip_of(&cpio)), Some(limit)).unwrap();
        assert_eq!(streamed.decompressed_size(), limit);

        let Err(err) = streamed_payload(tempfile_with(&gzip_of(&cpio)), Some(limit - 1)) else {
            panic!("one byte over the output limit must be refused");
        };
        assert_eq!(err.limit_exceeded(), Some((limit, limit - 1)));
    }

    const DEFAULT: u64 = crate::DEFAULT_MAX_PAYLOAD;
}
