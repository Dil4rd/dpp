use pyo3::prelude::*;

mod dmg;
mod error;
mod filesystem;
mod payload;
mod pipeline;
mod pkg;
mod types;

/// Python module for parsing Apple DMG disk images, HFS+/APFS filesystems,
/// PKG installers, and PBZX/CPIO payloads.
#[pymodule]
fn _dpp(m: &Bound<'_, PyModule>) -> PyResult<()> {
    // Register exception types
    error::register(m)?;

    // Default size limits
    m.add("DEFAULT_MAX_IN_MEMORY", dpp::DEFAULT_MAX_IN_MEMORY)?;
    m.add("DEFAULT_MAX_PAYLOAD", dpp::DEFAULT_MAX_PAYLOAD)?;
    m.add("DEFAULT_MAX_OUTPUT", dpp::DEFAULT_MAX_OUTPUT)?;

    // Top-level convenience functions
    m.add_function(wrap_pyfunction!(py_open, m)?)?;
    m.add_function(wrap_pyfunction!(py_find_packages, m)?)?;
    m.add_function(wrap_pyfunction!(py_extract_pkg_payload, m)?)?;

    // Pipeline classes
    m.add_class::<pipeline::PyDmgPipeline>()?;
    m.add_class::<pipeline::PyFilesystemHandle>()?;

    // DMG classes
    m.add_class::<dmg::PyDmgArchive>()?;
    m.add_class::<dmg::PyDmgBuilder>()?;

    // PKG/XAR classes
    m.add_class::<pkg::PyPkgReader>()?;
    m.add_class::<pkg::PyXarArchive>()?;

    // Payload classes
    m.add_class::<payload::PyArchive>()?;
    m.add_class::<payload::PyCpioBuilder>()?;
    m.add_class::<payload::PyPbzxWriter>()?;
    m.add_class::<payload::PyAppleArchive>()?;

    // Filesystem classes
    m.add_class::<filesystem::PyHfsVolume>()?;
    m.add_class::<filesystem::PyApfsVolume>()?;

    // Data types
    m.add_class::<types::PyPartitionInfo>()?;
    m.add_class::<types::PyDirEntry>()?;
    m.add_class::<types::PyFileStat>()?;
    m.add_class::<types::PyXattr>()?;
    m.add_class::<types::PyVolumeInfo>()?;
    m.add_class::<types::PyWalkEntry>()?;
    m.add_class::<types::PyFileEntry>()?;
    m.add_class::<types::PyCompressionInfo>()?;
    m.add_class::<types::PyDmgStats>()?;
    m.add_class::<types::PyXarFile>()?;
    m.add_class::<types::PyChunkInfo>()?;
    m.add_class::<types::PyArchiveStats>()?;
    m.add_class::<types::PyExtractStats>()?;

    Ok(())
}

/// Limits from the Python keyword arguments.
pub(crate) fn limits(max_in_memory: Option<u64>, max_payload: Option<u64>) -> dpp::Limits {
    dpp::Limits::default()
        .with_in_memory(max_in_memory)
        .with_payload(max_payload)
}

/// Open a DMG file for reading. Use as a context manager.
///
/// Args:
///     path: Path to the DMG file.
///     max_in_memory: Largest partition or file held in memory, in bytes
///         (default ``DEFAULT_MAX_IN_MEMORY``, 4 GiB). ``None`` removes the
///         limit; use it only for trusted input.
///     max_payload: Largest payload decompressed in memory, in bytes
///         (default ``DEFAULT_MAX_PAYLOAD``, 2 GiB). ``None`` removes it.
///     verify_seal: Verify sealed APFS volumes against their seal (default
///         ``True``). With ``False``, data read from them is UNVERIFIED.
///
/// Returns:
///     A DmgPipeline instance.
#[pyfunction]
#[pyo3(name = "open")]
#[pyo3(signature = (
    path,
    max_in_memory = Some(dpp::DEFAULT_MAX_IN_MEMORY),
    max_payload = Some(dpp::DEFAULT_MAX_PAYLOAD),
    verify_seal = true,
))]
fn py_open(
    py: Python<'_>,
    path: &str,
    max_in_memory: Option<u64>,
    max_payload: Option<u64>,
    verify_seal: bool,
) -> PyResult<pipeline::PyDmgPipeline> {
    pipeline::PyDmgPipeline::new(py, path, max_in_memory, max_payload, verify_seal)
}

/// Find all .pkg files inside a DMG.
///
/// Args:
///     path: Path to the DMG file.
///     max_in_memory: Largest partition or file held in memory, in bytes
///         (default ``DEFAULT_MAX_IN_MEMORY``). ``None`` removes the limit.
///
/// Returns:
///     List of package file paths found in the DMG.
#[pyfunction]
#[pyo3(name = "find_packages")]
#[pyo3(signature = (path, max_in_memory = Some(dpp::DEFAULT_MAX_IN_MEMORY)))]
fn py_find_packages(path: &str, max_in_memory: Option<u64>) -> PyResult<Vec<String>> {
    let limits = dpp::Limits::default().with_in_memory(max_in_memory);
    dpp::pipeline::find_packages_with_limits(path, limits).map_err(error::to_pyerr)
}

/// Extract a PKG payload from a DMG in one call.
///
/// Args:
///     dmg_path: Path to the DMG file.
///     pkg_path: Path to the .pkg file inside the DMG filesystem.
///     component: Component name within the package.
///     max_in_memory: Largest partition or file held in memory, in bytes
///         (default ``DEFAULT_MAX_IN_MEMORY``, 4 GiB). ``None`` removes the
///         limit; use it only for trusted input.
///     max_payload: Largest payload decompressed in memory, in bytes
///         (default ``DEFAULT_MAX_PAYLOAD``, 2 GiB). ``None`` removes it.
///
/// Returns:
///     An Archive instance for reading the payload contents. The payload is
///     held in memory, so one larger than ``max_payload`` raises
///     ``LimitExceededError``.
#[pyfunction]
#[pyo3(name = "extract_pkg_payload")]
#[pyo3(signature = (
    dmg_path,
    pkg_path,
    component,
    max_in_memory = Some(dpp::DEFAULT_MAX_IN_MEMORY),
    max_payload = Some(dpp::DEFAULT_MAX_PAYLOAD),
))]
fn py_extract_pkg_payload(
    py: Python<'_>,
    dmg_path: &str,
    pkg_path: &str,
    component: &str,
    max_in_memory: Option<u64>,
    max_payload: Option<u64>,
) -> PyResult<payload::PyArchive> {
    let limits = limits(max_in_memory, max_payload);
    let archive = py
        .detach(|| {
            dpp::pipeline::extract_pkg_payload_with_limits(dmg_path, pkg_path, component, limits)
        })
        .map_err(error::to_pyerr)?;
    Ok(payload::PyArchive::from_archive(archive))
}
