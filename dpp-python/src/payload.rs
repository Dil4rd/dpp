use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::error::to_pyerr;
use crate::types::*;

// ── Archive (PBZX/CPIO reader) ──────────────────────────────────────────

/// PBZX/CPIO payload archive.
///
/// Provides access to the decompressed CPIO contents of a PBZX payload.
///
/// Use as a context manager::
///
///     with pkg.payload("component.pkg") as payload:
///         for f in payload.list():
///             print(f.path, f.size)
///         data = payload.extract_file("./usr/bin/tool")
#[pyclass(name = "Archive")]
pub struct PyArchive {
    inner: Option<dpp::pbzx::Archive>,
}

impl PyArchive {
    pub fn from_archive(archive: dpp::pbzx::Archive) -> Self {
        PyArchive {
            inner: Some(archive),
        }
    }

    fn archive(&self) -> PyResult<&dpp::pbzx::Archive> {
        self.inner
            .as_ref()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("Archive is closed"))
    }
}

#[pymethods]
impl PyArchive {
    /// Open a PBZX file from disk and decompress it into memory.
    ///
    /// Args:
    ///     path: Path to the PBZX file.
    ///     max_size: Largest decompressed size, in bytes (default
    ///         ``DEFAULT_MAX_PAYLOAD``, 2 GiB). A file declaring more raises
    ///         ``LimitExceededError`` before decompressing. ``None`` removes
    ///         the limit.
    #[staticmethod]
    #[pyo3(signature = (path, max_size = Some(dpp::DEFAULT_MAX_PAYLOAD)))]
    fn open(py: Python<'_>, path: &str, max_size: Option<u64>) -> PyResult<Self> {
        let path = path.to_string();
        let archive = py
            .detach(|| {
                let file = std::fs::File::open(&path)?;
                dpp::pbzx_archive(std::io::BufReader::new(file), max_size)
            })
            .map_err(to_pyerr)?;
        Ok(PyArchive {
            inner: Some(archive),
        })
    }

    /// Create an Archive from raw CPIO data.
    #[staticmethod]
    fn from_cpio(data: &[u8]) -> PyResult<Self> {
        let archive =
            dpp::pbzx::Archive::from_cpio(data).map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(PyArchive {
            inner: Some(archive),
        })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_exc_type=None, _exc_val=None, _exc_tb=None))]
    fn __exit__(
        &mut self,
        _exc_type: Option<&Bound<'_, PyAny>>,
        _exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> bool {
        self.inner.take();
        false
    }

    /// List all file entries in the archive.
    fn list(&self) -> PyResult<Vec<PyFileEntry>> {
        let archive = self.archive()?;
        let entries = archive
            .list()
            .map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(entries.iter().map(PyFileEntry::from).collect())
    }

    /// Extract a single file by path, returning its contents as bytes.
    fn extract_file<'py>(&self, py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyBytes>> {
        let archive = self.archive()?;
        let data = archive
            .extract_file(path)
            .map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(PyBytes::new(py, &data))
    }

    /// Extract all files to a directory on disk.
    fn extract_all(&mut self, py: Python<'_>, dest: &str) -> PyResult<PyExtractStats> {
        let dest = dest.to_string();
        let archive = self
            .inner
            .take()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("Archive is closed"))?;
        let result = py.detach(|| archive.extract_all(&dest));
        self.inner = Some(archive);
        let stats = result.map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(PyExtractStats::from(stats))
    }

    /// Extract files under a base path to a directory on disk.
    /// The base prefix is stripped from output paths.
    fn extract_path(
        &mut self,
        py: Python<'_>,
        base_path: &str,
        dest: &str,
    ) -> PyResult<PyExtractStats> {
        let base_path = base_path.to_string();
        let dest = dest.to_string();
        let archive = self
            .inner
            .take()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("Archive is closed"))?;
        let result = py.detach(|| archive.extract_path(&base_path, &dest));
        self.inner = Some(archive);
        let stats = result.map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(PyExtractStats::from(stats))
    }

    /// Size of the decompressed CPIO data.
    #[getter]
    fn decompressed_size(&self) -> PyResult<usize> {
        Ok(self.archive()?.decompressed_size())
    }

    /// Get the raw decompressed CPIO data.
    fn cpio_data<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let archive = self.archive()?;
        Ok(PyBytes::new(py, archive.cpio_data()))
    }

    fn __repr__(&self) -> String {
        match &self.inner {
            Some(a) => format!("Archive(size={})", a.decompressed_size()),
            None => "Archive(closed)".to_string(),
        }
    }
}

// ── CpioBuilder ─────────────────────────────────────────────────────────

/// Builder for creating CPIO archives.
///
/// Example::
///
///     cpio = dpp.CpioBuilder()
///     cpio.add_directory("./usr/bin", mode=0o755)
///     cpio.add_file("./usr/bin/tool", tool_data, mode=0o755)
///     cpio_bytes = cpio.finish()
#[pyclass(name = "CpioBuilder")]
pub struct PyCpioBuilder {
    inner: Option<dpp::pbzx::CpioBuilder>,
}

impl PyCpioBuilder {
    fn builder(&mut self) -> PyResult<&mut dpp::pbzx::CpioBuilder> {
        self.inner.as_mut().ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err("CpioBuilder already finished")
        })
    }
}

#[pymethods]
impl PyCpioBuilder {
    #[new]
    fn new() -> Self {
        PyCpioBuilder {
            inner: Some(dpp::pbzx::CpioBuilder::new()),
        }
    }

    /// Add a file to the archive.
    ///
    /// Args:
    ///     path: File path within the archive (e.g. "./usr/bin/tool").
    ///     content: File content as bytes.
    ///     mode: Unix file mode (default: 0o644).
    #[pyo3(signature = (path, content, mode=0o644))]
    fn add_file(&mut self, path: &str, content: &[u8], mode: u32) -> PyResult<()> {
        self.builder()?.add_file(path, content, mode);
        Ok(())
    }

    /// Add a directory to the archive.
    ///
    /// Args:
    ///     path: Directory path within the archive (e.g. "./usr/bin").
    ///     mode: Unix directory mode (default: 0o755).
    #[pyo3(signature = (path, mode=0o755))]
    fn add_directory(&mut self, path: &str, mode: u32) -> PyResult<()> {
        self.builder()?.add_directory(path, mode);
        Ok(())
    }

    /// Add a symlink to the archive.
    ///
    /// Args:
    ///     path: Symlink path within the archive.
    ///     target: Symlink target path.
    ///     mode: Unix mode (default: 0o777).
    #[pyo3(signature = (path, target, mode=0o777))]
    fn add_symlink(&mut self, path: &str, target: &str, mode: u32) -> PyResult<()> {
        self.builder()?.add_symlink(path, target, mode);
        Ok(())
    }

    /// Finalize and return the CPIO archive data.
    fn finish<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let builder = self.inner.take().ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err("CpioBuilder already finished")
        })?;
        let data = builder.finish();
        Ok(PyBytes::new(py, &data))
    }

    /// Number of bytes written so far.
    #[getter]
    fn len(&mut self) -> PyResult<usize> {
        Ok(self.builder()?.len())
    }

    fn __repr__(&self) -> String {
        match &self.inner {
            Some(b) => format!("CpioBuilder(len={})", b.len()),
            None => "CpioBuilder(finished)".to_string(),
        }
    }
}

// ── PbzxWriter ──────────────────────────────────────────────────────────

/// PBZX archive writer.
///
/// Example::
///
///     writer = dpp.PbzxWriter("output.pbzx")
///     writer.write_cpio(cpio_data)
///     writer.finish()
#[pyclass(name = "PbzxWriter")]
pub struct PyPbzxWriter {
    inner: Option<dpp::pbzx::PbzxWriter<std::io::BufWriter<std::fs::File>>>,
}

impl PyPbzxWriter {
    fn writer(
        &mut self,
    ) -> PyResult<&mut dpp::pbzx::PbzxWriter<std::io::BufWriter<std::fs::File>>> {
        self.inner
            .as_mut()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("PbzxWriter already finished"))
    }
}

#[pymethods]
impl PyPbzxWriter {
    /// Create a new PBZX writer targeting the given file path.
    ///
    /// Args:
    ///     path: Output file path.
    ///     chunk_size: Chunk size in bytes (default: 16MB).
    ///     compression_level: XZ compression level 0-9 (default: 6).
    #[new]
    #[pyo3(signature = (path, chunk_size=None, compression_level=None))]
    fn new(
        path: &str,
        chunk_size: Option<usize>,
        compression_level: Option<u32>,
    ) -> PyResult<Self> {
        let file = std::fs::File::create(path).map_err(|e| to_pyerr(dpp::DppError::Io(e)))?;
        let writer = std::io::BufWriter::new(file);
        let mut pbzx = dpp::pbzx::PbzxWriter::new(writer);
        if let Some(cs) = chunk_size {
            pbzx = pbzx.chunk_size(cs);
        }
        if let Some(cl) = compression_level {
            pbzx = pbzx.compression_level(cl);
        }
        Ok(PyPbzxWriter { inner: Some(pbzx) })
    }

    /// Write CPIO data to the PBZX archive.
    fn write_cpio(&mut self, data: &[u8]) -> PyResult<()> {
        self.writer()?
            .write_cpio(data)
            .map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))
    }

    /// Total bytes written so far.
    #[getter]
    fn total_written(&mut self) -> PyResult<u64> {
        Ok(self.writer()?.total_written())
    }

    /// Finalize the PBZX archive. Must be called when done writing.
    fn finish(&mut self) -> PyResult<()> {
        let writer = self.inner.take().ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err("PbzxWriter already finished")
        })?;
        writer
            .finish()
            .map_err(|e| to_pyerr(dpp::DppError::Pbzx(e)))?;
        Ok(())
    }

    fn __repr__(&self) -> String {
        if self.inner.is_some() {
            "PbzxWriter(open)".to_string()
        } else {
            "PbzxWriter(finished)".to_string()
        }
    }
}

// ── AppleArchive ────────────────────────────────────────────────────────

type AarFile = dpp::AppleArchive<std::io::BufReader<std::fs::File>>;

/// Apple Archive (``.aar``, or an OTA ``payloadv2`` chunk), bare or in any
/// ``pbz?`` container. Streamed: every call reads the file again from the
/// start, holding only the current entry in memory.
///
/// File data is checked against the digests its header carries (``CKS``,
/// ``SH1``, ``SH2``...) when it is extracted, not when it is listed.
///
/// Use as a context manager::
///
///     with dpp.AppleArchive.open("archive.aar") as aar:
///         for line in aar.list_lines():
///             print(line)          # exactly `aa list -v`
///         stats = aar.extract_all("out")
#[pyclass(name = "AppleArchive")]
pub struct PyAppleArchive {
    inner: Option<AarFile>,
}

impl PyAppleArchive {
    fn archive(&mut self) -> PyResult<&mut AarFile> {
        self.inner
            .as_mut()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("AppleArchive is closed"))
    }
}

#[pymethods]
impl PyAppleArchive {
    /// Open an Apple Archive file.
    ///
    /// Args:
    ///     path: Path to the archive.
    ///     max_size: Largest file ``extract_file`` reads into memory, in
    ///         bytes (default ``DEFAULT_MAX_IN_MEMORY``). ``None`` removes it.
    ///     max_output: Largest total ``extract_all`` writes, in bytes
    ///         (default ``DEFAULT_MAX_OUTPUT``). ``None`` removes it.
    ///
    /// Raises:
    ///     UnsupportedError: for an encrypted archive (``AEA1``).
    ///     InvalidFormatError: for a file that is not an Apple Archive.
    #[staticmethod]
    #[pyo3(signature = (
        path,
        max_size = Some(dpp::DEFAULT_MAX_IN_MEMORY),
        max_output = Some(dpp::DEFAULT_MAX_OUTPUT),
    ))]
    fn open(
        py: Python<'_>,
        path: &str,
        max_size: Option<u64>,
        max_output: Option<u64>,
    ) -> PyResult<Self> {
        let limits = dpp::Limits::default()
            .with_file(max_size)
            .with_output(max_output);
        let archive = py
            .detach(|| dpp::AppleArchive::open(path, &limits))
            .map_err(to_pyerr)?;
        Ok(PyAppleArchive {
            inner: Some(archive),
        })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_exc_type=None, _exc_val=None, _exc_tb=None))]
    fn __exit__(
        &mut self,
        _exc_type: Option<&Bound<'_, PyAny>>,
        _exc_val: Option<&Bound<'_, PyAny>>,
        _exc_tb: Option<&Bound<'_, PyAny>>,
    ) -> bool {
        self.inner.take();
        false
    }

    /// The ``pbz?`` container's codec (``"lzma"``, ``"lzfse"``,
    /// ``"lzbitmap"``, ``"zlib"``, ``"lz4"``), or ``None`` for a bare
    /// entry stream.
    #[getter]
    fn codec(&mut self) -> PyResult<Option<&'static str>> {
        Ok(self.archive()?.codec().map(|c| c.name()))
    }

    /// The first entry's magic, ``"AA01"`` or ``"YAA1"`` (OTA payloads), or
    /// ``None`` for an archive without entries.
    #[getter]
    fn magic(&mut self) -> PyResult<Option<String>> {
        Ok(self
            .archive()?
            .magic()
            .map(|m| String::from_utf8_lossy(&m.bytes()).into_owned()))
    }

    /// Every entry, in archive order. Digests are not checked.
    fn list(&mut self, py: Python<'_>) -> PyResult<Vec<PyFileEntry>> {
        let archive = self.archive()?;
        let headers = py.detach(|| archive.list()).map_err(to_pyerr)?;
        Ok(headers
            .iter()
            .map(|h| PyFileEntry::from(&dpp::apple_archive::file_entry(h)))
            .collect())
    }

    /// Every entry as ``aa list -v`` prints it, one string per entry.
    fn list_lines(&mut self, py: Python<'_>) -> PyResult<Vec<String>> {
        let archive = self.archive()?;
        let headers = py.detach(|| archive.list()).map_err(to_pyerr)?;
        Ok(headers.iter().map(dpp::apple_aar::list_line).collect())
    }

    /// Read one regular file into memory, verified against its digests.
    fn extract_file<'py>(&mut self, py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyBytes>> {
        let archive = self.archive()?;
        let data = py.detach(|| archive.extract_file(path)).map_err(to_pyerr)?;
        Ok(PyBytes::new(py, &data))
    }

    /// Extract every entry under ``dest``.
    ///
    /// Nothing is overwritten unless ``overwrite`` is true, and never
    /// anything this extraction wrote. Symlinks are counted, not created;
    /// metadata and special entries are counted and skipped. A file whose
    /// data fails its digest, or ends early, is removed and raises an error
    /// naming the entry.
    #[pyo3(signature = (dest, overwrite = false))]
    fn extract_all(
        &mut self,
        py: Python<'_>,
        dest: &str,
        overwrite: bool,
    ) -> PyResult<PyExtractStats> {
        let archive = self.archive()?;
        let options = dpp::ExtractOptions::default().overwrite(overwrite);
        let stats = py
            .detach(|| archive.extract_all(dest, options))
            .map_err(to_pyerr)?;
        Ok(PyExtractStats::from(stats))
    }

    fn __repr__(&self) -> String {
        match &self.inner {
            Some(a) => format!(
                "AppleArchive(codec={}, magic={})",
                a.codec().map_or("None", |c| c.name()),
                a.magic()
                    .map_or("None".into(), |m| String::from_utf8_lossy(&m.bytes())
                        .into_owned())
            ),
            None => "AppleArchive(closed)".to_string(),
        }
    }
}
