use std::io::BufReader;

use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::error::to_pyerr;
use crate::types::*;

// ── HfsVolume ───────────────────────────────────────────────────────────

/// Standalone HFS+ volume reader for raw partition images.
///
/// Use as a context manager::
///
///     with dpp.HfsVolume.open("/path/to/partition.img") as vol:
///         for entry in vol.list_directory("/"):
///             print(entry.name)
///         data = vol.read_file("/some/file")
#[pyclass(name = "HfsVolume")]
pub struct PyHfsVolume {
    inner: Option<dpp::hfsplus::HfsVolume<BufReader<std::fs::File>>>,
}

impl PyHfsVolume {
    fn vol(&mut self) -> PyResult<&mut dpp::hfsplus::HfsVolume<BufReader<std::fs::File>>> {
        self.inner
            .as_mut()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("HfsVolume is closed"))
    }
}

#[pymethods]
impl PyHfsVolume {
    /// Open an HFS+ volume from a raw partition image.
    ///
    /// Args:
    ///     path: Path to the raw partition image.
    ///     max_in_memory: Largest file or extended attribute read into
    ///         memory, in bytes (default ``DEFAULT_MAX_IN_MEMORY``). ``None``
    ///         removes the limit.
    #[staticmethod]
    #[pyo3(signature = (path, max_in_memory = Some(dpp::DEFAULT_MAX_IN_MEMORY)))]
    fn open(path: &str, max_in_memory: Option<u64>) -> PyResult<Self> {
        let file = std::fs::File::open(path).map_err(|e| to_pyerr(dpp::DppError::Io(e)))?;
        let reader = BufReader::new(file);
        let mut volume =
            dpp::hfsplus::HfsVolume::open(reader).map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        volume.set_max_in_memory(max_in_memory);
        Ok(PyHfsVolume {
            inner: Some(volume),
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

    /// The volume name, from the root folder's thread record, as stored.
    ///
    /// Raises ``InvalidFormatError`` when the name is not valid UTF-16 or the
    /// root folder's records are damaged.
    fn volume_name(&mut self) -> PyResult<String> {
        let vol = self.vol()?;
        vol.volume_name()
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))
    }

    /// List entries in a directory.
    fn list_directory(&mut self, path: &str) -> PyResult<Vec<PyDirEntry>> {
        let vol = self.vol()?;
        let entries = vol
            .list_directory(path)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| PyDirEntry::from(&dpp::FsDirEntry::from(e)))
            .collect())
    }

    /// List entries in the folder with catalog node ID `id`.
    fn list_directory_by_id(&mut self, id: u64) -> PyResult<Vec<PyDirEntry>> {
        let cnid = u32::try_from(id).map_err(|_| {
            to_pyerr(dpp::DppError::Hfs(
                dpp::hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")),
            ))
        })?;
        let vol = self.vol()?;
        let entries = vol
            .list_directory_by_id(cnid)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| PyDirEntry::from(&dpp::FsDirEntry::from(e)))
            .collect())
    }

    /// Read a file into bytes.
    fn read_file<'py>(&mut self, py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyBytes>> {
        let vol = self.vol()?;
        let data = vol
            .read_file(path)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        Ok(PyBytes::new(py, &data))
    }

    /// Read the file with catalog node ID `id` into bytes.
    fn read_file_by_id<'py>(&mut self, py: Python<'py>, id: u64) -> PyResult<Bound<'py, PyBytes>> {
        let cnid = u32::try_from(id).map_err(|_| {
            to_pyerr(dpp::DppError::Hfs(
                dpp::hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")),
            ))
        })?;
        let vol = self.vol()?;
        let data = vol
            .read_file_by_id(cnid)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        Ok(PyBytes::new(py, &data))
    }

    /// Get file metadata.
    fn stat(&mut self, path: &str) -> PyResult<PyFileStat> {
        let vol = self.vol()?;
        let stat = vol
            .stat(path)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        let fs_stat = dpp::FsFileStat::from(&stat);
        Ok(PyFileStat::from(&fs_stat))
    }

    /// Get metadata for the entry with catalog node ID `id`.
    fn stat_by_id(&mut self, id: u64) -> PyResult<PyFileStat> {
        let cnid = u32::try_from(id).map_err(|_| {
            to_pyerr(dpp::DppError::Hfs(
                dpp::hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")),
            ))
        })?;
        let vol = self.vol()?;
        let stat = vol
            .stat_by_id(cnid)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        let fs_stat = dpp::FsFileStat::from(&stat);
        Ok(PyFileStat::from(&fs_stat))
    }

    /// Walk all entries in the volume.
    fn walk(&mut self) -> PyResult<Vec<PyWalkEntry>> {
        let vol = self.vol()?;
        let entries = vol.walk().map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| {
                let fs_walk = dpp::FsWalkEntry::from(e);
                PyWalkEntry::from(&fs_walk)
            })
            .collect())
    }

    /// Check if a path exists.
    fn exists(&mut self, path: &str) -> PyResult<bool> {
        let vol = self.vol()?;
        vol.exists(path)
            .map_err(|e| to_pyerr(dpp::DppError::Hfs(e)))
    }

    fn __repr__(&self) -> String {
        if self.inner.is_some() {
            "HfsVolume(open)".to_string()
        } else {
            "HfsVolume(closed)".to_string()
        }
    }
}

// ── ApfsVolume ──────────────────────────────────────────────────────────

/// Standalone APFS volume reader for raw partition images.
///
/// Use as a context manager::
///
///     with dpp.ApfsVolume.open("/path/to/partition.img") as vol:
///         for entry in vol.list_directory("/"):
///             print(entry.name)
///         data = vol.read_file("/some/file")
#[pyclass(name = "ApfsVolume")]
pub struct PyApfsVolume {
    inner: Option<dpp::apfs::ApfsVolume<BufReader<std::fs::File>>>,
}

impl PyApfsVolume {
    fn vol(&mut self) -> PyResult<&mut dpp::apfs::ApfsVolume<BufReader<std::fs::File>>> {
        self.inner
            .as_mut()
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("ApfsVolume is closed"))
    }
}

#[pymethods]
impl PyApfsVolume {
    /// Open an APFS volume from a raw partition image.
    ///
    /// Args:
    ///     path: Path to the raw partition image.
    ///     max_in_memory: Largest file or extended attribute read into
    ///         memory, in bytes (default ``DEFAULT_MAX_IN_MEMORY``). ``None``
    ///         removes the limit.
    ///     verify_seal: Verify a sealed volume against its seal (default
    ///         ``True``). With ``False``, data read is UNVERIFIED: for damaged
    ///         or tampered evidence, or raw resource forks.
    #[staticmethod]
    #[pyo3(signature = (
        path,
        max_in_memory = Some(dpp::DEFAULT_MAX_IN_MEMORY),
        verify_seal = true,
    ))]
    fn open(path: &str, max_in_memory: Option<u64>, verify_seal: bool) -> PyResult<Self> {
        let file = std::fs::File::open(path).map_err(|e| to_pyerr(dpp::DppError::Io(e)))?;
        let reader = BufReader::new(file);
        let mut volume =
            dpp::apfs::ApfsVolume::open(reader).map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        volume.set_max_in_memory(max_in_memory);
        volume.set_verify_seal(verify_seal);
        Ok(PyApfsVolume {
            inner: Some(volume),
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

    /// Volume metadata.
    #[getter]
    fn volume_info(&mut self) -> PyResult<PyVolumeInfo> {
        let vol = self.vol()?;
        let info = vol.volume_info();
        Ok(PyVolumeInfo {
            fs_type: "apfs".to_string(),
            block_size: info.block_size,
            file_count: info.num_files,
            directory_count: info.num_directories,
            name: Some(info.name.clone()),
            symlink_count: Some(info.num_symlinks),
            total_blocks: None,
            free_blocks: None,
            version: None,
            is_hfsx: None,
        })
    }

    /// List entries in a directory.
    fn list_directory(&mut self, path: &str) -> PyResult<Vec<PyDirEntry>> {
        let vol = self.vol()?;
        let entries = vol
            .list_directory(path)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| PyDirEntry::from(&dpp::FsDirEntry::from(e)))
            .collect())
    }

    /// List entries in the directory with OID `id`.
    fn list_directory_by_id(&mut self, id: u64) -> PyResult<Vec<PyDirEntry>> {
        let vol = self.vol()?;
        let entries = vol
            .list_directory_by_oid(id)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| PyDirEntry::from(&dpp::FsDirEntry::from(e)))
            .collect())
    }

    /// Read a file into bytes.
    fn read_file<'py>(&mut self, py: Python<'py>, path: &str) -> PyResult<Bound<'py, PyBytes>> {
        let vol = self.vol()?;
        let data = vol
            .read_file(path)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        Ok(PyBytes::new(py, &data))
    }

    /// Read the file with OID `id` into bytes.
    fn read_file_by_id<'py>(&mut self, py: Python<'py>, id: u64) -> PyResult<Bound<'py, PyBytes>> {
        let vol = self.vol()?;
        let data = vol
            .read_file_by_oid(id)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        Ok(PyBytes::new(py, &data))
    }

    /// Get file metadata.
    fn stat(&mut self, path: &str) -> PyResult<PyFileStat> {
        let vol = self.vol()?;
        let stat = vol
            .stat(path)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        let fs_stat = dpp::FsFileStat::from(&stat);
        Ok(PyFileStat::from(&fs_stat))
    }

    /// Get metadata for the entry with OID `id`.
    fn stat_by_id(&mut self, id: u64) -> PyResult<PyFileStat> {
        let vol = self.vol()?;
        let stat = vol
            .stat_by_oid(id)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        let fs_stat = dpp::FsFileStat::from(&stat);
        Ok(PyFileStat::from(&fs_stat))
    }

    /// Walk all entries in the volume.
    fn walk(&mut self) -> PyResult<Vec<PyWalkEntry>> {
        let vol = self.vol()?;
        let entries = vol.walk().map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))?;
        Ok(entries
            .iter()
            .map(|e| {
                let fs_walk = dpp::FsWalkEntry::from(e);
                PyWalkEntry::from(&fs_walk)
            })
            .collect())
    }

    /// Check if a path exists.
    fn exists(&mut self, path: &str) -> PyResult<bool> {
        let vol = self.vol()?;
        vol.exists(path)
            .map_err(|e| to_pyerr(dpp::DppError::Apfs(e)))
    }

    fn __repr__(&self) -> String {
        if self.inner.is_some() {
            "ApfsVolume(open)".to_string()
        } else {
            "ApfsVolume(closed)".to_string()
        }
    }
}
