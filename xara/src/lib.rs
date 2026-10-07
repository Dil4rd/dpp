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

/// Suggested value for [`XarArchive::set_max_file_size`] when reading untrusted
/// archives: generous for real payloads, but a bound against a decompression
/// bomb that declares a huge uncompressed size.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 1 << 30; // 1 GiB

/// XAR archive reader
pub struct XarArchive<R: Read + Seek> {
    reader: R,
    pub(crate) header: XarHeader,
    pub(crate) files: Vec<XarFile>,
    pub(crate) heap_offset: u64,
    /// Largest entry [`Self::read_file`] will buffer in memory; `None` is
    /// unbounded. Does not affect [`Self::read_file_to`], which streams.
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
            max_file_size: None,
        })
    }

    /// Set the largest entry [`Self::read_file`] will buffer in memory, or
    /// `None` for unbounded (the default). See [`DEFAULT_MAX_FILE_SIZE`].
    pub fn set_max_file_size(&mut self, max: Option<u64>) {
        self.max_file_size = max;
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
    /// by [`Self::set_max_file_size`] (unbounded by default), before the heap
    /// is read. Use [`Self::read_file_to`] to stream without buffering.
    pub fn read_file(&mut self, file: &XarFile) -> Result<Vec<u8>> {
        if let Some(limit) = self.max_file_size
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
}
