pub mod error;
pub mod header;
pub mod heap;
pub mod pkg;
pub mod toc;

pub use error::{Result, XarError};
pub use header::XarHeader;
pub use pkg::PkgReader;
pub use toc::{XarFile, XarFileData, XarFileType};

#[cfg(feature = "extract")]
mod extract;
#[cfg(feature = "extract")]
pub use extract::ExtractStats;

use std::io::{Read, Seek, Write};

/// Default for [`XarArchive::set_max_file_size`]: the largest entry
/// [`XarArchive::read_file`] buffers in memory unless the caller raises or
/// disables the limit. Generous for real payloads, but a bound against a
/// decompression bomb that declares a huge uncompressed size.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 4 << 30; // 4 GiB

/// XAR archive reader
pub struct XarArchive<R: Read + Seek> {
    reader: R,
    pub(crate) header: XarHeader,
    pub(crate) files: Vec<XarFile>,
    pub(crate) heap_offset: u64,
    /// Largest entry [`Self::read_file`] will buffer in memory; `None` is
    /// unbounded. Does not affect [`Self::read_file_to`], which streams.
    /// Starts at [`DEFAULT_MAX_FILE_SIZE`].
    max_file_size: Option<u64>,
}

impl<R: Read + Seek> XarArchive<R> {
    /// Open and parse a XAR archive
    pub fn open(mut reader: R) -> Result<Self> {
        let header = header::parse_header(&mut reader)?;
        let (files, heap_offset) = toc::parse_toc(&mut reader, &header)?;
        Ok(XarArchive {
            reader,
            header,
            files,
            heap_offset,
            max_file_size: Some(DEFAULT_MAX_FILE_SIZE),
        })
    }

    /// Set the largest entry [`Self::read_file`] will buffer in memory, or
    /// `None` for unbounded. Defaults to [`DEFAULT_MAX_FILE_SIZE`].
    pub fn set_max_file_size(&mut self, max: Option<u64>) {
        self.max_file_size = max;
    }

    /// The current [`Self::set_max_file_size`] limit.
    pub fn max_file_size(&self) -> Option<u64> {
        self.max_file_size
    }

    /// Access the parsed header
    pub fn header(&self) -> &XarHeader {
        &self.header
    }

    /// Get all files in the archive
    pub fn files(&self) -> &[XarFile] {
        &self.files
    }

    /// Find a file by path
    pub fn find(&self, path: &str) -> Option<&XarFile> {
        toc::find_by_path(&self.files, path)
    }

    /// Read a file entry into memory.
    ///
    /// Rejects an entry whose declared uncompressed size exceeds the limit set
    /// by [`Self::set_max_file_size`] ([`DEFAULT_MAX_FILE_SIZE`] unless
    /// changed), before the heap is read. Use [`Self::read_file_to`] to stream
    /// without buffering.
    pub fn read_file(&mut self, file: &XarFile) -> Result<Vec<u8>> {
        self.read_file_within(file, self.max_file_size)
    }

    /// [`Self::read_file`] against an explicit limit instead of the archive's.
    pub(crate) fn read_file_within(
        &mut self,
        file: &XarFile,
        limit: Option<u64>,
    ) -> Result<Vec<u8>> {
        if let Some(limit) = limit
            && let Some(data) = &file.data
            && data.size > limit
        {
            return Err(XarError::OutputTooLarge {
                size: data.size,
                limit,
            });
        }
        let mut buf = Vec::new();
        self.read_file_to(file, &mut buf)?;
        Ok(buf)
    }

    /// Stream a file entry to a writer
    pub fn read_file_to<W: Write>(&mut self, file: &XarFile, writer: W) -> Result<u64> {
        heap::read_entry(&mut self.reader, self.heap_offset, file, writer)
    }

    /// Extract all files to a directory.
    ///
    /// Returns statistics about what was extracted. Symlinks are skipped
    /// (counted in [`ExtractStats::symlinks_skipped`]).
    #[cfg(feature = "extract")]
    pub fn extract_all<P: AsRef<std::path::Path>>(&mut self, dest: P) -> Result<ExtractStats> {
        self.extract_path("/", dest)
    }

    /// Extract files under `base_path` to a directory.
    ///
    /// Only entries whose path equals `base_path` or starts with
    /// `base_path/` are extracted. The `base_path` prefix is stripped from
    /// output paths so only the relative remainder appears under `dest`.
    /// Pass `"/"` to extract everything (no stripping).
    /// Symlinks are skipped (counted in [`ExtractStats::symlinks_skipped`]).
    #[cfg(feature = "extract")]
    pub fn extract_path<P: AsRef<std::path::Path>>(
        &mut self,
        base_path: &str,
        dest: P,
    ) -> Result<ExtractStats> {
        extract::extract_inner(self, base_path, dest.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::ChecksumAlgo;
    use std::io::Cursor;

    /// With a configured limit, an entry whose declared size exceeds it is
    /// rejected before the heap is touched.
    #[test]
    fn read_file_rejects_entry_over_configured_limit() {
        let mut archive = XarArchive {
            reader: Cursor::new(Vec::new()),
            header: XarHeader {
                magic: header::XAR_MAGIC,
                header_size: 28,
                version: 1,
                toc_compressed_len: 0,
                toc_uncompressed_len: 0,
                checksum_algo: ChecksumAlgo::None,
            },
            files: Vec::new(),
            heap_offset: 0,
            max_file_size: None,
        };
        archive.set_max_file_size(Some(1024));
        let file = XarFile {
            id: 1,
            name: "big".into(),
            path: "big".into(),
            file_type: XarFileType::File,
            link: None,
            data: Some(XarFileData {
                offset: 0,
                length: 10,
                size: 10_000,
                encoding: "application/octet-stream".into(),
                extracted_checksum: None,
                archived_checksum: None,
            }),
            children: Vec::new(),
            parent: None,
        };
        let err = archive.read_file(&file).unwrap_err();
        assert!(matches!(err, XarError::OutputTooLarge { .. }), "{err:?}");
    }

    /// A XAR with one top-level gzip entry per `(path, declared size)` and an
    /// empty heap: enough to reach the size checks, which run before any read.
    pub(crate) fn xar_declaring(entries: &[(&str, u64)]) -> Vec<u8> {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write as _;

        let mut toc = String::from("<?xml version=\"1.0\"?><xar><toc>");
        for (id, (name, size)) in entries.iter().enumerate() {
            toc.push_str(&format!(
                "<file id=\"{}\"><type>file</type><name>{name}</name><data>\
                 <offset>0</offset><length>1</length><size>{size}</size>\
                 <encoding style=\"application/x-gzip\"/></data></file>",
                id + 1
            ));
        }
        toc.push_str("</toc></xar>");

        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(toc.as_bytes()).unwrap();
        let compressed = zlib.finish().unwrap();

        let mut xar = Vec::new();
        xar.extend_from_slice(&header::XAR_MAGIC.to_be_bytes());
        xar.extend_from_slice(&28u16.to_be_bytes());
        xar.extend_from_slice(&1u16.to_be_bytes());
        xar.extend_from_slice(&(compressed.len() as u64).to_be_bytes());
        xar.extend_from_slice(&(toc.len() as u64).to_be_bytes());
        xar.extend_from_slice(&0u32.to_be_bytes()); // no checksum
        xar.extend_from_slice(&compressed);
        xar
    }

    #[test]
    fn open_starts_with_the_default_limit() {
        let xar = XarArchive::open(Cursor::new(xar_declaring(&[]))).unwrap();
        assert_eq!(xar.max_file_size(), Some(DEFAULT_MAX_FILE_SIZE));
    }

    #[test]
    fn default_limit_rejects_entry_over_it() {
        let over = DEFAULT_MAX_FILE_SIZE + 1;
        let mut xar = XarArchive::open(Cursor::new(xar_declaring(&[("big", over)]))).unwrap();
        let entry = xar.find("big").unwrap().clone();
        let err = xar.read_file(&entry).unwrap_err();
        assert!(
            matches!(err, XarError::OutputTooLarge { size, limit } if size == over && limit == DEFAULT_MAX_FILE_SIZE),
            "{err:?}"
        );
    }

    #[test]
    fn disabled_limit_reaches_the_heap() {
        let over = DEFAULT_MAX_FILE_SIZE + 1;
        let mut xar = XarArchive::open(Cursor::new(xar_declaring(&[("big", over)]))).unwrap();
        xar.set_max_file_size(None);
        let entry = xar.find("big").unwrap().clone();
        // The heap is empty, so the read fails, but past the size check.
        let err = xar.read_file(&entry).unwrap_err();
        assert!(!matches!(err, XarError::OutputTooLarge { .. }), "{err:?}");
    }
}
