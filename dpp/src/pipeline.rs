use std::io::{BufReader, BufWriter, Cursor, Seek};
use std::path::Path;

use crate::error::Result;
use crate::limits::Limits;
use apfs::XattrKind;

/// Statistics returned after extraction.
///
/// Shared by filesystem and Apple Archive extraction. The last two counts
/// exist only in Apple Archives and stay zero for a filesystem.
#[cfg(feature = "extract")]
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct ExtractStats {
    /// Number of regular files extracted
    pub files: u64,
    /// Number of directories created
    pub dirs: u64,
    /// Number of symlinks skipped (symlinks are never created during extraction)
    pub symlinks_skipped: u64,
    /// Total bytes written to disk
    pub bytes: u64,
    /// Apple Archive metadata (`M`) entries, which describe the archive and
    /// have nothing to write.
    pub metadata_skipped: u64,
    /// Apple Archive entries not written: FIFOs, devices, sockets, and entry
    /// types `apple-aar` does not model.
    pub special_skipped: u64,
}

/// Options for [`FilesystemHandle::extract_path_with`].
#[cfg(feature = "extract")]
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct ExtractOptions {
    /// Replace files and reuse directories already in the destination.
    ///
    /// Only what was there before the extraction is replaced. Two entries of
    /// the image that map to one host name still fail, as does a symlink at
    /// a file's destination, so the flag cannot cause silent data loss.
    pub overwrite: bool,
}

#[cfg(feature = "extract")]
impl ExtractOptions {
    /// Set [`ExtractOptions::overwrite`].
    #[must_use]
    pub fn overwrite(mut self, overwrite: bool) -> Self {
        self.overwrite = overwrite;
        self
    }
}

/// Host files and directories created by one extraction, so that
/// [`ExtractOptions::overwrite`] replaces only what was there before.
///
/// Identity is the inode on Unix, so a case-insensitive host (macOS by
/// default) still sees two case variants as one file. Windows has no stable
/// file ID in `std`; its default filesystems are case-insensitive, so the
/// lowercased path stands in.
#[cfg(feature = "extract")]
#[derive(Default)]
pub(crate) struct CreatedSet {
    #[cfg(unix)]
    ids: std::collections::HashSet<(u64, u64)>,
    #[cfg(not(unix))]
    ids: std::collections::HashSet<String>,
}

#[cfg(feature = "extract")]
impl CreatedSet {
    #[cfg(unix)]
    fn key(path: &Path) -> std::io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path)?;
        Ok((m.dev(), m.ino()))
    }

    #[cfg(not(unix))]
    fn key(path: &Path) -> std::io::Result<String> {
        Ok(path.to_string_lossy().to_lowercase())
    }

    fn insert(&mut self, path: &Path) -> std::io::Result<()> {
        self.ids.insert(Self::key(path)?);
        Ok(())
    }

    fn contains(&self, path: &Path) -> std::io::Result<bool> {
        Ok(self.ids.contains(&Self::key(path)?))
    }
}

/// The error for a host path that already exists. Nothing an extraction
/// wrote is ever overwritten: two entries can map to one host name
/// (case-insensitive hosts, or the SFM mapping on Windows), and overwriting
/// would silently keep only the last one. [`ExtractOptions::overwrite`]
/// covers only what was there before.
#[cfg(feature = "extract")]
fn taken(dest_path: &Path, entry: &str, e: std::io::Error) -> crate::error::DppError {
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        crate::error::DppError::InvalidPath(format!(
            "{} already exists; {entry} would overwrite it (another entry \
             maps to the same host name, or the destination is not empty)",
            dest_path.display()
        ))
    } else {
        e.into()
    }
}

/// Create the directory `dest_path` for the archive entry `entry`, under the
/// no-overwrite rules of [`taken`].
#[cfg(feature = "extract")]
pub(crate) fn create_extracted_dir(
    dest_path: &Path,
    entry: &str,
    options: ExtractOptions,
    created: &mut CreatedSet,
) -> Result<()> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::create_dir(dest_path) {
        Ok(()) => {}
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && options.overwrite
                && std::fs::symlink_metadata(dest_path)?.is_dir()
                && !created.contains(dest_path)? => {}
        Err(e) => return Err(taken(dest_path, entry, e)),
    }
    created.insert(dest_path)?;
    Ok(())
}

/// Create the file `dest_path` for the archive entry `entry`, under the
/// no-overwrite rules of [`taken`]. With [`ExtractOptions::overwrite`], only
/// a pre-existing regular file is replaced: a symlink is never followed out
/// of the destination.
#[cfg(feature = "extract")]
pub(crate) fn create_extracted_file(
    dest_path: &Path,
    entry: &str,
    options: ExtractOptions,
    created: &mut CreatedSet,
) -> Result<std::fs::File> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest_path)
    {
        Ok(f) => f,
        Err(e)
            if e.kind() == std::io::ErrorKind::AlreadyExists
                && options.overwrite
                && std::fs::symlink_metadata(dest_path)?.is_file()
                && !created.contains(dest_path)? =>
        {
            std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(dest_path)?
        }
        Err(e) => return Err(taken(dest_path, entry, e)),
    };
    created.insert(dest_path)?;
    Ok(file)
}

/// Extraction mode for partition data
#[derive(Debug, Clone, Copy, Default)]
pub enum ExtractMode {
    /// Stream to temp file on disk (low memory). Default.
    #[default]
    TempFile,
    /// Buffer entire partition in memory. Fast for small DMGs.
    InMemory,
}

/// Where an opened package's bytes live: in memory or in a temp file.
/// Returned inside the reader from [`FilesystemHandle::open_pkg_with_mode`].
pub enum PkgSource {
    /// Read into memory, under the file limit.
    Memory(Cursor<Vec<u8>>),
    /// Copied to a temp file.
    File(BufReader<std::fs::File>),
}

impl std::io::Read for PkgSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            PkgSource::Memory(r) => r.read(buf),
            PkgSource::File(r) => r.read(buf),
        }
    }
}

impl Seek for PkgSource {
    fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
        match self {
            PkgSource::Memory(r) => r.seek(pos),
            PkgSource::File(r) => r.seek(pos),
        }
    }
}

/// Main pipeline entry point: DMG → HFS+/APFS → PKG → PBZX
pub struct DmgPipeline {
    archive: udif::DmgArchive,
    limits: Limits,
    /// Applied to every APFS volume opened; see [`Self::set_verify_seal`].
    verify_seal: bool,
}

impl DmgPipeline {
    /// Open a DMG file under the default [`Limits`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_limits(path, Limits::default())
    }

    /// Open a DMG file under the given limits. Volumes and packages opened
    /// from the pipeline inherit them.
    pub fn open_with_limits(path: impl AsRef<Path>, limits: Limits) -> Result<Self> {
        let archive = udif::DmgArchive::open_with_options(path, limits.dmg_options())?;
        Ok(DmgPipeline {
            archive,
            limits,
            verify_seal: true,
        })
    }

    /// The limits this pipeline applies.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Whether APFS volumes opened from this pipeline verify a sealed volume
    /// against its seal. On by default.
    ///
    /// With it off, data read from a sealed volume is **unverified**; see
    /// [`apfs::ApfsVolume::set_verify_seal`]. Change it on an open handle
    /// with [`ApfsHandle::set_verify_seal`].
    pub fn set_verify_seal(&mut self, verify: bool) {
        self.verify_seal = verify;
    }

    /// Whether APFS volumes opened from this pipeline verify their seal.
    pub fn verify_seal(&self) -> bool {
        self.verify_seal
    }

    /// List partitions in the DMG
    pub fn partitions(&self) -> Vec<udif::PartitionInfo> {
        self.archive.partitions()
    }

    /// Extract the main HFS+ partition and open as a volume.
    /// Uses TempFile mode by default.
    pub fn open_hfs(&mut self) -> Result<HfsHandle> {
        self.open_hfs_with_mode(ExtractMode::default())
    }

    /// Extract with explicit mode
    pub fn open_hfs_with_mode(&mut self, mode: ExtractMode) -> Result<HfsHandle> {
        let partition_id = self
            .archive
            .hfs_partition_id()
            .map_err(|_| crate::error::DppError::NoHfsPartition)?;

        match mode {
            ExtractMode::TempFile => {
                // Stream partition directly to temp file — never holds full partition in RAM
                let mut tmp = tempfile::tempfile()?;
                {
                    let mut writer = BufWriter::new(&mut tmp);
                    self.archive
                        .extract_partition_to(partition_id, &mut writer)?;
                }
                tmp.seek(std::io::SeekFrom::Start(0))?;
                let reader = BufReader::new(tmp);
                let mut volume = hfsplus::HfsVolume::open(reader)?;
                volume.set_max_in_memory(self.limits.file);
                Ok(HfsHandle {
                    name: volume.volume_name().ok(),
                    inner: HfsHandleInner::File(volume),
                    limits: self.limits,
                })
            }
            ExtractMode::InMemory => {
                let partition_data = self.archive.extract_partition(partition_id)?;
                let cursor = Cursor::new(partition_data);
                let mut volume = hfsplus::HfsVolume::open(cursor)?;
                volume.set_max_in_memory(self.limits.file);
                Ok(HfsHandle {
                    name: volume.volume_name().ok(),
                    inner: HfsHandleInner::Memory(volume),
                    limits: self.limits,
                })
            }
        }
    }

    /// Extract the main APFS partition and open as a volume.
    /// Uses TempFile mode by default.
    pub fn open_apfs(&mut self) -> Result<ApfsHandle> {
        self.open_apfs_with_mode(ExtractMode::default())
    }

    /// Extract APFS with explicit mode
    pub fn open_apfs_with_mode(&mut self, mode: ExtractMode) -> Result<ApfsHandle> {
        let partition_id = self.apfs_partition_id()?;

        match mode {
            ExtractMode::TempFile => {
                let mut tmp = tempfile::tempfile()?;
                {
                    let mut writer = BufWriter::new(&mut tmp);
                    self.archive
                        .extract_partition_to(partition_id, &mut writer)?;
                }
                tmp.seek(std::io::SeekFrom::Start(0))?;
                let reader = BufReader::new(tmp);
                let mut volume = apfs::ApfsVolume::open(reader)?;
                volume.set_max_in_memory(self.limits.file);
                volume.set_verify_seal(self.verify_seal);
                Ok(ApfsHandle {
                    inner: ApfsHandleInner::File(volume),
                    limits: self.limits,
                })
            }
            ExtractMode::InMemory => {
                let partition_data = self.archive.extract_partition(partition_id)?;
                let cursor = Cursor::new(partition_data);
                let mut volume = apfs::ApfsVolume::open(cursor)?;
                volume.set_max_in_memory(self.limits.file);
                volume.set_verify_seal(self.verify_seal);
                Ok(ApfsHandle {
                    inner: ApfsHandleInner::Memory(volume),
                    limits: self.limits,
                })
            }
        }
    }

    /// Auto-detect and open the filesystem partition (HFS+ or APFS).
    /// Uses TempFile mode by default.
    pub fn open_filesystem(&mut self) -> Result<FilesystemHandle> {
        self.open_filesystem_with_mode(ExtractMode::default())
    }

    /// Auto-detect and open the filesystem partition with explicit mode.
    /// Uses partition metadata for upfront detection instead of try-then-fallback.
    pub fn open_filesystem_with_mode(&mut self, mode: ExtractMode) -> Result<FilesystemHandle> {
        let partitions = self.archive.partitions();

        // Check for HFS+/HFSX partition first (preserves current priority)
        let has_hfs = partitions.iter().any(|p| {
            matches!(
                p.partition_type,
                udif::PartitionType::Hfs | udif::PartitionType::Hfsx
            )
        });

        if has_hfs {
            return self
                .open_hfs_with_mode(mode)
                .map(|h| FilesystemHandle::Hfs(Box::new(h)));
        }

        let has_apfs = partitions
            .iter()
            .any(|p| p.partition_type == udif::PartitionType::Apfs);

        if has_apfs {
            return self
                .open_apfs_with_mode(mode)
                .map(|h| FilesystemHandle::Apfs(Box::new(h)));
        }

        Err(crate::error::DppError::NoFilesystemPartition)
    }

    /// Find the partition ID of the APFS partition.
    fn apfs_partition_id(&self) -> Result<i32> {
        let partitions = self.archive.partitions();
        let partition = partitions
            .iter()
            .filter(|p| p.partition_type == udif::PartitionType::Apfs)
            .max_by_key(|p| p.size)
            .ok_or(crate::error::DppError::NoApfsPartition)?;
        Ok(partition.id)
    }
}

// ── HFS+ Handle ─────────────────────────────────────────────────────────

/// Handle to an opened HFS+ volume.
/// Type-erased over the underlying reader (temp file vs in-memory).
pub struct HfsHandle {
    inner: HfsHandleInner,
    limits: Limits,
    /// The volume name read at open, for [`FilesystemHandle::volume_info`];
    /// `None` when it could not be read. A damaged root thread must not fail
    /// the open, and [`HfsHandle::volume_name`] reports why.
    name: Option<String>,
}

enum HfsHandleInner {
    File(hfsplus::HfsVolume<BufReader<std::fs::File>>),
    Memory(hfsplus::HfsVolume<Cursor<Vec<u8>>>),
}

// Macro to dispatch to the inner volume
macro_rules! dispatch {
    ($self:expr, $method:ident $(, $arg:expr)*) => {
        match &mut $self.inner {
            HfsHandleInner::File(vol) => vol.$method($($arg),*),
            HfsHandleInner::Memory(vol) => vol.$method($($arg),*),
        }
    };
}

impl HfsHandle {
    /// List a directory
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<hfsplus::DirEntry>> {
        Ok(dispatch!(self, list_directory, path)?)
    }

    /// List the folder with catalog node ID `cnid`; see
    /// [`hfsplus::HfsVolume::list_directory_by_id`].
    pub fn list_directory_by_id(&mut self, cnid: u32) -> Result<Vec<hfsplus::DirEntry>> {
        Ok(dispatch!(self, list_directory_by_id, cnid)?)
    }

    /// Read a file into memory
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        Ok(dispatch!(self, read_file, path)?)
    }

    /// Read the file with catalog node ID `cnid` into memory; see
    /// [`hfsplus::HfsVolume::read_file_by_id`].
    pub fn read_file_by_id(&mut self, cnid: u32) -> Result<Vec<u8>> {
        Ok(dispatch!(self, read_file_by_id, cnid)?)
    }

    /// Stream the file with catalog node ID `cnid` to a writer; see
    /// [`hfsplus::HfsVolume::read_file_to_by_id`].
    pub fn read_file_to_by_id<W: std::io::Write>(
        &mut self,
        cnid: u32,
        writer: &mut W,
    ) -> Result<u64> {
        Ok(dispatch!(self, read_file_to_by_id, cnid, writer)?)
    }

    /// Stream a file to a writer (low memory)
    pub fn read_file_to<W: std::io::Write>(&mut self, path: &str, writer: &mut W) -> Result<u64> {
        Ok(dispatch!(self, read_file_to, path, writer)?)
    }

    /// Get file metadata
    pub fn stat(&mut self, path: &str) -> Result<hfsplus::FileStat> {
        Ok(dispatch!(self, stat, path)?)
    }

    /// Get metadata for the entry with catalog node ID `cnid`.
    pub fn stat_by_id(&mut self, cnid: u32) -> Result<hfsplus::FileStat> {
        Ok(dispatch!(self, stat_by_id, cnid)?)
    }

    /// Read one extended attribute
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(dispatch!(self, get_xattr, path, name)?)
    }

    /// Read one extended attribute for the entry with catalog node ID `cnid`.
    pub fn get_xattr_by_id(&mut self, cnid: u32, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(dispatch!(self, get_xattr_by_id, cnid, name)?)
    }

    /// List a file's extended attributes, classified
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<hfsplus::XattrEntry>> {
        Ok(dispatch!(self, list_xattrs, path)?)
    }

    /// List extended attributes for the entry with catalog node ID `cnid`.
    pub fn list_xattrs_by_id(&mut self, cnid: u32) -> Result<Vec<hfsplus::XattrEntry>> {
        Ok(dispatch!(self, list_xattrs_by_id, cnid)?)
    }

    /// Walk all files
    pub fn walk(&mut self) -> Result<Vec<hfsplus::WalkEntry>> {
        Ok(dispatch!(self, walk)?)
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        Ok(dispatch!(self, exists, path)?)
    }

    /// Open a .pkg file found on the HFS+ volume (reads into memory)
    pub fn open_pkg(&mut self, pkg_path: &str) -> Result<xara::PkgReader<Cursor<Vec<u8>>>> {
        let data = dispatch!(self, read_file, pkg_path)?;
        let cursor = Cursor::new(data);
        let mut pkg = xara::PkgReader::open(cursor)?;
        pkg.xar_mut().set_max_file_size(self.limits.file);
        Ok(pkg)
    }

    /// Open a .pkg file by streaming to a temp file (low memory)
    pub fn open_pkg_streaming(
        &mut self,
        pkg_path: &str,
    ) -> Result<xara::PkgReader<BufReader<std::fs::File>>> {
        let mut tmp = tempfile::tempfile()?;
        {
            let mut writer = BufWriter::new(&mut tmp);
            dispatch!(self, read_file_to, pkg_path, &mut writer)?;
        }
        tmp.seek(std::io::SeekFrom::Start(0))?;
        let reader = BufReader::new(tmp);
        let mut pkg = xara::PkgReader::open(reader)?;
        pkg.xar_mut().set_max_file_size(self.limits.file);
        Ok(pkg)
    }

    /// The limits this handle applies.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Access volume header info
    pub fn volume_header(&self) -> &hfsplus::VolumeHeader {
        match &self.inner {
            HfsHandleInner::File(vol) => vol.volume_header(),
            HfsHandleInner::Memory(vol) => vol.volume_header(),
        }
    }

    /// The volume name; see [`hfsplus::HfsVolume::volume_name`].
    pub fn volume_name(&mut self) -> Result<String> {
        Ok(dispatch!(self, volume_name)?)
    }
}

// ── APFS Handle ─────────────────────────────────────────────────────────

/// Handle to an opened APFS volume.
/// Type-erased over the underlying reader (temp file vs in-memory).
pub struct ApfsHandle {
    inner: ApfsHandleInner,
    limits: Limits,
}

enum ApfsHandleInner {
    File(apfs::ApfsVolume<BufReader<std::fs::File>>),
    Memory(apfs::ApfsVolume<Cursor<Vec<u8>>>),
}

macro_rules! dispatch_apfs {
    ($self:expr, $method:ident $(, $arg:expr)*) => {
        match &mut $self.inner {
            ApfsHandleInner::File(vol) => vol.$method($($arg),*),
            ApfsHandleInner::Memory(vol) => vol.$method($($arg),*),
        }
    };
}

impl ApfsHandle {
    /// List a directory
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<apfs::DirEntry>> {
        Ok(dispatch_apfs!(self, list_directory, path)?)
    }

    /// Read a file into memory
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        Ok(dispatch_apfs!(self, read_file, path)?)
    }

    /// Read the file with OID `oid` into memory; see
    /// [`apfs::ApfsVolume::read_file_by_oid`].
    pub fn read_file_by_oid(&mut self, oid: u64) -> Result<Vec<u8>> {
        Ok(dispatch_apfs!(self, read_file_by_oid, oid)?)
    }

    /// Stream a file to a writer (low memory)
    pub fn read_file_to<W: std::io::Write>(&mut self, path: &str, writer: &mut W) -> Result<u64> {
        Ok(dispatch_apfs!(self, read_file_to, path, writer)?)
    }

    /// List the directory with OID `oid`; see
    /// [`apfs::ApfsVolume::list_directory_by_oid`].
    pub fn list_directory_by_oid(&mut self, oid: u64) -> Result<Vec<apfs::DirEntry>> {
        Ok(dispatch_apfs!(self, list_directory_by_oid, oid)?)
    }

    /// Stream the file with OID `oid` to a writer; see
    /// [`apfs::ApfsVolume::read_file_to_by_oid`].
    pub fn read_file_to_by_oid<W: std::io::Write>(
        &mut self,
        oid: u64,
        writer: &mut W,
    ) -> Result<u64> {
        Ok(dispatch_apfs!(self, read_file_to_by_oid, oid, writer)?)
    }

    /// Get file metadata
    pub fn stat(&mut self, path: &str) -> Result<apfs::FileStat> {
        Ok(dispatch_apfs!(self, stat, path)?)
    }

    /// Get metadata for the entry with OID `oid`.
    pub fn stat_by_oid(&mut self, oid: u64) -> Result<apfs::FileStat> {
        Ok(dispatch_apfs!(self, stat_by_oid, oid)?)
    }

    /// Read one extended attribute
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(dispatch_apfs!(self, get_xattr, path, name)?)
    }

    /// Read one extended attribute for the entry with OID `oid`.
    pub fn get_xattr_by_oid(&mut self, oid: u64, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(dispatch_apfs!(self, get_xattr_by_oid, oid, name)?)
    }

    /// List a file's extended attributes, classified
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<apfs::XattrEntry>> {
        Ok(dispatch_apfs!(self, list_xattrs, path)?)
    }

    /// List extended attributes for the entry with OID `oid`.
    pub fn list_xattrs_by_oid(&mut self, oid: u64) -> Result<Vec<apfs::XattrEntry>> {
        Ok(dispatch_apfs!(self, list_xattrs_by_oid, oid)?)
    }

    /// Walk all files
    pub fn walk(&mut self) -> Result<Vec<apfs::WalkEntry>> {
        Ok(dispatch_apfs!(self, walk)?)
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        Ok(dispatch_apfs!(self, exists, path)?)
    }

    /// The limits this handle applies.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Whether a sealed volume is verified against its seal; see
    /// [`apfs::ApfsVolume::set_verify_seal`]. With it off, data read is
    /// **unverified**.
    pub fn set_verify_seal(&mut self, verify: bool) {
        dispatch_apfs!(self, set_verify_seal, verify)
    }

    /// Whether a sealed volume is verified against its seal.
    pub fn verify_seal(&self) -> bool {
        match &self.inner {
            ApfsHandleInner::File(vol) => vol.verify_seal(),
            ApfsHandleInner::Memory(vol) => vol.verify_seal(),
        }
    }

    /// Get volume information
    pub fn volume_info(&self) -> &apfs::VolumeInfo {
        match &self.inner {
            ApfsHandleInner::File(vol) => vol.volume_info(),
            ApfsHandleInner::Memory(vol) => vol.volume_info(),
        }
    }

    /// Open a .pkg file found on the APFS volume (reads into memory)
    pub fn open_pkg(&mut self, pkg_path: &str) -> Result<xara::PkgReader<Cursor<Vec<u8>>>> {
        let data = dispatch_apfs!(self, read_file, pkg_path)?;
        let cursor = Cursor::new(data);
        let mut pkg = xara::PkgReader::open(cursor)?;
        pkg.xar_mut().set_max_file_size(self.limits.file);
        Ok(pkg)
    }

    /// Open a .pkg file by streaming to a temp file (low memory)
    pub fn open_pkg_streaming(
        &mut self,
        pkg_path: &str,
    ) -> Result<xara::PkgReader<BufReader<std::fs::File>>> {
        let mut tmp = tempfile::tempfile()?;
        {
            let mut writer = BufWriter::new(&mut tmp);
            dispatch_apfs!(self, read_file_to, pkg_path, &mut writer)?;
        }
        tmp.seek(std::io::SeekFrom::Start(0))?;
        let reader = BufReader::new(tmp);
        let mut pkg = xara::PkgReader::open(reader)?;
        pkg.xar_mut().set_max_file_size(self.limits.file);
        Ok(pkg)
    }
}

// ── Unified Filesystem Types ────────────────────────────────────────────

/// Entry kind for unified filesystem entries
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsEntryKind {
    File,
    Directory,
    Symlink,
}

impl From<hfsplus::EntryKind> for FsEntryKind {
    fn from(kind: hfsplus::EntryKind) -> Self {
        match kind {
            hfsplus::EntryKind::File => FsEntryKind::File,
            hfsplus::EntryKind::Directory => FsEntryKind::Directory,
            hfsplus::EntryKind::Symlink => FsEntryKind::Symlink,
        }
    }
}

impl From<apfs::EntryKind> for FsEntryKind {
    fn from(kind: apfs::EntryKind) -> Self {
        match kind {
            apfs::EntryKind::File => FsEntryKind::File,
            apfs::EntryKind::Directory => FsEntryKind::Directory,
            apfs::EntryKind::Symlink => FsEntryKind::Symlink,
        }
    }
}

/// A unified directory entry from either HFS+ or APFS
#[derive(Debug, Clone)]
pub struct FsDirEntry {
    /// Raw on-disk name. Use [`Self::name_str`] for strict decoding,
    /// [`crate::FsName::to_escaped_display`] for display, or [`Self::id`] for
    /// identity.
    pub name: crate::FsName,
    /// CNID (HFS+) or OID (APFS), for the `*_by_id` methods.
    pub id: u64,
    pub kind: FsEntryKind,
    pub size: u64,
}

impl FsDirEntry {
    /// Decode the stored name strictly as UTF-8 (APFS) or UTF-16 (HFS+).
    pub fn name_str(&self) -> Result<std::borrow::Cow<'_, str>> {
        self.name.to_str()
    }
}

impl From<&hfsplus::DirEntry> for FsDirEntry {
    fn from(e: &hfsplus::DirEntry) -> Self {
        FsDirEntry {
            name: crate::FsName::Utf16(e.name.clone()),
            id: u64::from(e.cnid),
            kind: e.kind.into(),
            size: e.size,
        }
    }
}

impl From<&apfs::DirEntry> for FsDirEntry {
    fn from(e: &apfs::DirEntry) -> Self {
        FsDirEntry {
            name: crate::FsName::Bytes(e.name.clone()),
            id: e.oid,
            kind: e.kind.into(),
            size: e.size,
        }
    }
}

/// A walk entry with raw path components + directory entry
#[derive(Debug, Clone)]
pub struct FsWalkEntry {
    pub components: Vec<crate::FsName>,
    pub entry: FsDirEntry,
}

impl FsWalkEntry {
    /// Format the walked path strictly as a `/`-separated UTF-8 string.
    /// Fails loudly on invalid Unicode, or on `/` inside an APFS component.
    /// HFS+ components swap `/` for `:` per macOS convention.
    pub fn path_str(&self) -> Result<String> {
        let mut out = String::new();
        for comp in &self.components {
            let s = comp.to_str()?;
            match comp {
                crate::FsName::Bytes(_) => {
                    if s.contains('/') {
                        return Err(crate::DppError::InvalidPath(format!(
                            "entry ID {} has a path component containing '/': {s:?}",
                            self.entry.id
                        )));
                    }
                    out.push('/');
                    out.push_str(&s);
                }
                crate::FsName::Utf16(_) => {
                    out.push('/');
                    out.push_str(&hfsplus::catalog::name_to_path_component(&s));
                }
            }
        }
        Ok(out)
    }

    /// Injective `/`-separated path for display and host extraction.
    pub fn display_path(&self) -> String {
        let mut out = String::new();
        for comp in &self.components {
            out.push('/');
            out.push_str(&comp.to_escaped_path_component());
        }
        out
    }
}

impl From<&hfsplus::WalkEntry> for FsWalkEntry {
    fn from(e: &hfsplus::WalkEntry) -> Self {
        FsWalkEntry {
            components: e
                .components
                .iter()
                .map(|c| crate::FsName::Utf16(c.clone()))
                .collect(),
            entry: FsDirEntry::from(&e.entry),
        }
    }
}

impl From<&apfs::WalkEntry> for FsWalkEntry {
    fn from(e: &apfs::WalkEntry) -> Self {
        FsWalkEntry {
            components: e
                .components
                .iter()
                .map(|c| crate::FsName::Bytes(c.clone()))
                .collect(),
            entry: FsDirEntry::from(&e.entry),
        }
    }
}

// ── Filesystem Type Discriminant ─────────────────────────────────────────

/// Discriminant for HFS+ vs APFS filesystem type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsType {
    HfsPlus,
    Apfs,
}

// ── Unified Extended Attribute ──────────────────────────────────────────

/// An extended attribute name from either filesystem, classified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsXattr {
    /// Attribute name.
    pub name: String,
    /// Whether this is user data or transparent-compression machinery.
    pub kind: XattrKind,
}

// ── Unified File Stat ───────────────────────────────────────────────────

/// Unified file metadata from either HFS+ or APFS
#[derive(Debug, Clone)]
pub struct FsFileStat {
    pub fs_type: FsType,
    /// CNID (HFS+) or OID (APFS)
    pub id: u64,
    pub kind: FsEntryKind,
    pub size: u64,
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
    /// HFS+ timestamp (seconds since 1904) or APFS nanosecond timestamp
    pub create_time: i64,
    /// HFS+ timestamp (seconds since 1904) or APFS nanosecond timestamp
    pub modify_time: i64,
    /// Link count (APFS only)
    pub nlink: Option<u32>,
    /// Number of data fork extents (HFS+ only)
    pub data_fork_extents: Option<u32>,
    /// Resource fork size (HFS+ only, when > 0)
    pub resource_fork_size: Option<u64>,
    /// decmpfs compression type, when the file is transparently compressed.
    /// `size` above is then the decompressed size.
    pub compression_type: Option<u32>,
}

impl From<&hfsplus::FileStat> for FsFileStat {
    fn from(s: &hfsplus::FileStat) -> Self {
        FsFileStat {
            fs_type: FsType::HfsPlus,
            id: s.cnid as u64,
            kind: s.kind.into(),
            size: s.size,
            uid: s.permissions.owner_id,
            gid: s.permissions.group_id,
            mode: s.permissions.mode,
            create_time: s.create_date as i64,
            modify_time: s.modify_date as i64,
            nlink: None,
            data_fork_extents: Some(s.data_fork_extents),
            resource_fork_size: if s.resource_fork_size > 0 {
                Some(s.resource_fork_size)
            } else {
                None
            },
            compression_type: s.compression.map(|c| c.compression_type),
        }
    }
}

impl From<&apfs::FileStat> for FsFileStat {
    fn from(s: &apfs::FileStat) -> Self {
        FsFileStat {
            fs_type: FsType::Apfs,
            id: s.oid,
            kind: s.kind.into(),
            size: s.size,
            uid: s.uid,
            gid: s.gid,
            mode: s.mode,
            create_time: s.create_time,
            modify_time: s.modify_time,
            nlink: Some(s.nlink),
            data_fork_extents: None,
            resource_fork_size: None,
            compression_type: s.compression.map(|c| c.compression_type),
        }
    }
}

// ── Unified Volume Info ─────────────────────────────────────────────────

/// Unified volume metadata from either HFS+ or APFS
#[derive(Debug, Clone)]
pub struct FsVolumeInfo {
    pub fs_type: FsType,
    pub block_size: u32,
    pub file_count: u64,
    pub directory_count: u64,
    /// Volume name. `None` on HFS+ when the root folder's thread record could
    /// not be read; [`HfsHandle::volume_name`] returns the error.
    pub name: Option<String>,
    /// Symlink count (APFS only)
    pub symlink_count: Option<u64>,
    /// Total blocks (HFS+ only)
    pub total_blocks: Option<u32>,
    /// Free blocks (HFS+ only)
    pub free_blocks: Option<u32>,
    /// Volume version (HFS+ only)
    pub version: Option<u16>,
    /// Whether this is an HFSX (case-sensitive) volume (HFS+ only)
    pub is_hfsx: Option<bool>,
}

// ── Unified Filesystem Handle ───────────────────────────────────────────

/// Unified handle to either an HFS+ or APFS volume.
/// Returned by `DmgPipeline::open_filesystem()`.
///
/// Both variants are boxed: the handles differ a lot in size and either may
/// grow, and a handle is opened once per volume, so the allocation is free.
pub enum FilesystemHandle {
    Hfs(Box<HfsHandle>),
    Apfs(Box<ApfsHandle>),
}

impl FilesystemHandle {
    /// The limits this handle applies.
    pub fn limits(&self) -> Limits {
        match self {
            FilesystemHandle::Hfs(h) => h.limits(),
            FilesystemHandle::Apfs(h) => h.limits(),
        }
    }

    /// Get the filesystem type
    pub fn fs_type(&self) -> FsType {
        match self {
            FilesystemHandle::Hfs(_) => FsType::HfsPlus,
            FilesystemHandle::Apfs(_) => FsType::Apfs,
        }
    }

    /// Get unified file metadata
    pub fn stat(&mut self, path: &str) -> Result<FsFileStat> {
        match self {
            FilesystemHandle::Hfs(h) => Ok(FsFileStat::from(&h.stat(path)?)),
            FilesystemHandle::Apfs(h) => Ok(FsFileStat::from(&h.stat(path)?)),
        }
    }

    /// Read one extended attribute, or `None` when there is no attribute of
    /// that name.
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        match self {
            FilesystemHandle::Hfs(h) => h.get_xattr(path, name),
            FilesystemHandle::Apfs(h) => h.get_xattr(path, name),
        }
    }

    /// List a file's extended attributes, classified.
    ///
    /// Nothing is filtered out. [`XattrKind::Compression`] marks the
    /// attributes macOS hides from userspace: `read_file` has already
    /// resolved them, and writing one onto an extracted file makes that file
    /// unreadable on macOS.
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<FsXattr>> {
        let entries = match self {
            FilesystemHandle::Hfs(h) => h
                .list_xattrs(path)?
                .into_iter()
                .map(|a| FsXattr {
                    name: a.name,
                    kind: a.kind,
                })
                .collect(),
            FilesystemHandle::Apfs(h) => h
                .list_xattrs(path)?
                .into_iter()
                .map(|a| FsXattr {
                    name: a.name,
                    kind: a.kind,
                })
                .collect(),
        };
        Ok(entries)
    }

    /// Get unified volume information
    pub fn volume_info(&self) -> FsVolumeInfo {
        match self {
            FilesystemHandle::Hfs(h) => {
                let vh = h.volume_header();
                FsVolumeInfo {
                    fs_type: FsType::HfsPlus,
                    block_size: vh.block_size,
                    file_count: vh.file_count as u64,
                    directory_count: vh.folder_count as u64,
                    name: h.name.clone(),
                    symlink_count: None,
                    total_blocks: Some(vh.total_blocks),
                    free_blocks: Some(vh.free_blocks),
                    version: Some(vh.version),
                    is_hfsx: Some(vh.is_hfsx),
                }
            }
            FilesystemHandle::Apfs(h) => {
                let vi = h.volume_info();
                FsVolumeInfo {
                    fs_type: FsType::Apfs,
                    block_size: vi.block_size,
                    file_count: vi.num_files,
                    directory_count: vi.num_directories,
                    name: Some(vi.name.clone()),
                    symlink_count: Some(vi.num_symlinks),
                    total_blocks: None,
                    free_blocks: None,
                    version: None,
                    is_hfsx: None,
                }
            }
        }
    }

    /// List a directory, returning unified entries
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<FsDirEntry>> {
        match self {
            FilesystemHandle::Hfs(h) => Ok(h
                .list_directory(path)?
                .iter()
                .map(FsDirEntry::from)
                .collect()),
            FilesystemHandle::Apfs(h) => Ok(h
                .list_directory(path)?
                .iter()
                .map(FsDirEntry::from)
                .collect()),
        }
    }

    /// List the directory with [`FsDirEntry::id`] `id`, returning unified
    /// entries. No path is involved.
    pub fn list_directory_by_id(&mut self, id: u64) -> Result<Vec<FsDirEntry>> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                Ok(h.list_directory_by_id(cnid)?
                    .iter()
                    .map(FsDirEntry::from)
                    .collect())
            }
            FilesystemHandle::Apfs(h) => Ok(h
                .list_directory_by_oid(id)?
                .iter()
                .map(FsDirEntry::from)
                .collect()),
        }
    }

    /// Read a file into memory
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        match self {
            FilesystemHandle::Hfs(h) => h.read_file(path),
            FilesystemHandle::Apfs(h) => h.read_file(path),
        }
    }

    /// Read the file with [`FsDirEntry::id`] `id` into memory.
    pub fn read_file_by_id(&mut self, id: u64) -> Result<Vec<u8>> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                h.read_file_by_id(cnid)
            }
            FilesystemHandle::Apfs(h) => h.read_file_by_oid(id),
        }
    }

    /// Get metadata for the entry with [`FsDirEntry::id`] `id`.
    pub fn stat_by_id(&mut self, id: u64) -> Result<FsFileStat> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                Ok(FsFileStat::from(&h.stat_by_id(cnid)?))
            }
            FilesystemHandle::Apfs(h) => Ok(FsFileStat::from(&h.stat_by_oid(id)?)),
        }
    }

    /// Read one extended attribute for the entry with [`FsDirEntry::id`] `id`.
    pub fn get_xattr_by_id(&mut self, id: u64, name: &str) -> Result<Option<Vec<u8>>> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                h.get_xattr_by_id(cnid, name)
            }
            FilesystemHandle::Apfs(h) => h.get_xattr_by_oid(id, name),
        }
    }

    /// List extended attributes for the entry with [`FsDirEntry::id`] `id`.
    pub fn list_xattrs_by_id(&mut self, id: u64) -> Result<Vec<FsXattr>> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                Ok(h.list_xattrs_by_id(cnid)?
                    .into_iter()
                    .map(|a| FsXattr {
                        name: a.name,
                        kind: a.kind,
                    })
                    .collect())
            }
            FilesystemHandle::Apfs(h) => Ok(h
                .list_xattrs_by_oid(id)?
                .into_iter()
                .map(|a| FsXattr {
                    name: a.name,
                    kind: a.kind,
                })
                .collect()),
        }
    }

    /// Stream a file to a writer
    pub fn read_file_to<W: std::io::Write>(&mut self, path: &str, writer: &mut W) -> Result<u64> {
        match self {
            FilesystemHandle::Hfs(h) => h.read_file_to(path, writer),
            FilesystemHandle::Apfs(h) => h.read_file_to(path, writer),
        }
    }

    /// Stream the file with [`FsDirEntry::id`] `id` to a writer. No path is
    /// involved, so this reads any listed file, whatever its name.
    pub fn read_file_to_by_id<W: std::io::Write>(
        &mut self,
        id: u64,
        writer: &mut W,
    ) -> Result<u64> {
        match self {
            FilesystemHandle::Hfs(h) => {
                let cnid = u32::try_from(id)
                    .map_err(|_| hfsplus::HfsPlusError::FileNotFound(format!("CNID {id}")))?;
                h.read_file_to_by_id(cnid, writer)
            }
            FilesystemHandle::Apfs(h) => h.read_file_to_by_oid(id, writer),
        }
    }

    /// Walk all files, returning unified entries
    pub fn walk(&mut self) -> Result<Vec<FsWalkEntry>> {
        match self {
            FilesystemHandle::Hfs(h) => Ok(h.walk()?.iter().map(FsWalkEntry::from).collect()),
            FilesystemHandle::Apfs(h) => Ok(h.walk()?.iter().map(FsWalkEntry::from).collect()),
        }
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        match self {
            FilesystemHandle::Hfs(h) => h.exists(path),
            FilesystemHandle::Apfs(h) => h.exists(path),
        }
    }

    /// Open a .pkg file (reads into memory)
    pub fn open_pkg(&mut self, pkg_path: &str) -> Result<xara::PkgReader<Cursor<Vec<u8>>>> {
        match self {
            FilesystemHandle::Hfs(h) => h.open_pkg(pkg_path),
            FilesystemHandle::Apfs(h) => h.open_pkg(pkg_path),
        }
    }

    /// Open a .pkg file by streaming to a temp file (low memory)
    pub fn open_pkg_streaming(
        &mut self,
        pkg_path: &str,
    ) -> Result<xara::PkgReader<BufReader<std::fs::File>>> {
        match self {
            FilesystemHandle::Hfs(h) => h.open_pkg_streaming(pkg_path),
            FilesystemHandle::Apfs(h) => h.open_pkg_streaming(pkg_path),
        }
    }

    /// Open a .pkg file into memory ([`ExtractMode::InMemory`]) or via a temp
    /// file ([`ExtractMode::TempFile`]), behind one reader type.
    pub fn open_pkg_with_mode(
        &mut self,
        pkg_path: &str,
        mode: ExtractMode,
    ) -> Result<xara::PkgReader<PkgSource>> {
        let source = match mode {
            ExtractMode::InMemory => PkgSource::Memory(Cursor::new(self.read_file(pkg_path)?)),
            ExtractMode::TempFile => {
                let mut tmp = tempfile::tempfile()?;
                {
                    let mut writer = BufWriter::new(&mut tmp);
                    self.read_file_to(pkg_path, &mut writer)?;
                    std::io::Write::flush(&mut writer)?;
                }
                tmp.seek(std::io::SeekFrom::Start(0))?;
                PkgSource::File(BufReader::new(tmp))
            }
        };
        let mut pkg = xara::PkgReader::open(source)?;
        pkg.xar_mut().set_max_file_size(self.limits().file);
        Ok(pkg)
    }

    /// Decompress a package component's payload into memory, under this
    /// handle's payload limit. See [`crate::open_payload`].
    pub fn open_payload<R: std::io::Read + Seek>(
        &self,
        pkg: &mut xara::PkgReader<R>,
        component: &str,
    ) -> Result<pbzx::Archive> {
        crate::payload::open_payload(pkg, component, self.limits().payload)
    }

    /// Decompress a package component's payload to a temp file, under this
    /// handle's output limit. See [`crate::open_payload_streaming`].
    pub fn open_payload_streaming<R: std::io::Read + Seek>(
        &self,
        pkg: &mut xara::PkgReader<R>,
        component: &str,
    ) -> Result<crate::payload::StreamedPayload> {
        crate::payload::open_payload_streaming(pkg, component, self.limits().output)
    }

    /// Access the inner HFS+ handle, if this is an HFS+ volume
    pub fn as_hfs(&self) -> Option<&HfsHandle> {
        match self {
            FilesystemHandle::Hfs(h) => Some(h),
            _ => None,
        }
    }

    /// Access the inner APFS handle, if this is an APFS volume
    pub fn as_apfs(&self) -> Option<&ApfsHandle> {
        match self {
            FilesystemHandle::Apfs(h) => Some(h),
            _ => None,
        }
    }

    /// Mutable access to the inner HFS+ handle
    pub fn as_hfs_mut(&mut self) -> Option<&mut HfsHandle> {
        match self {
            FilesystemHandle::Hfs(h) => Some(h),
            _ => None,
        }
    }

    /// Mutable access to the inner APFS handle
    pub fn as_apfs_mut(&mut self) -> Option<&mut ApfsHandle> {
        match self {
            FilesystemHandle::Apfs(h) => Some(h),
            _ => None,
        }
    }

    /// Extract all files to a directory.
    ///
    /// Returns statistics about what was extracted. Symlinks are skipped
    /// (counted in [`ExtractStats::symlinks_skipped`]).
    #[cfg(feature = "extract")]
    pub fn extract_all<P: AsRef<Path>>(&mut self, dest: P) -> Result<ExtractStats> {
        self.extract_path("/", dest)
    }

    /// Extract files under `base_path` to a directory.
    ///
    /// Only entries whose path starts with `base_path` are extracted.
    /// The `base_path` prefix is stripped from output paths so only the
    /// relative remainder appears under `dest`.
    /// Pass `"/"` to extract everything (no stripping).
    /// Symlinks are skipped (counted in [`ExtractStats::symlinks_skipped`]).
    ///
    /// Nothing is overwritten: an entry whose host path already exists fails
    /// with [`crate::DppError::InvalidPath`], whether the destination was not
    /// empty or two entries map to one host name. On Windows, characters NTFS
    /// forbids are written as their Services for Macintosh code points, as
    /// macOS writes them over SMB (`:` becomes U+F022), and device names such
    /// as `CON` fail. A `.` or `..` name fails everywhere.
    /// [`FilesystemHandle::extract_path_with`] can replace what is already
    /// there.
    #[cfg(feature = "extract")]
    pub fn extract_path<P: AsRef<Path>>(
        &mut self,
        base_path: &str,
        dest: P,
    ) -> Result<ExtractStats> {
        self.extract_path_with(base_path, dest, ExtractOptions::default())
    }

    /// [`FilesystemHandle::extract_path`] with [`ExtractOptions`].
    #[cfg(feature = "extract")]
    pub fn extract_path_with<P: AsRef<Path>>(
        &mut self,
        base_path: &str,
        dest: P,
        options: ExtractOptions,
    ) -> Result<ExtractStats> {
        let dest = dest.as_ref();

        let is_root = base_path == "/";
        let normalized_base = if is_root {
            String::new()
        } else {
            let b = base_path.strip_prefix('/').unwrap_or(base_path);
            b.trim_end_matches('/').to_string()
        };

        let base_components: Vec<&str> = if is_root {
            Vec::new()
        } else {
            normalized_base
                .split('/')
                .filter(|s| !s.is_empty())
                .collect()
        };

        // Files are read by CNID (HFS+) or OID (APFS) rather than by
        // re-resolving a path, so the bytes always belong to the entry the
        // walk reported. Host paths are built injectively from raw components.
        let entries = self.walk()?;
        let matching: Vec<FsWalkEntry> = entries
            .into_iter()
            .filter(|entry| {
                if base_components.is_empty() {
                    return true;
                }
                if entry.components.len() < base_components.len() {
                    return false;
                }
                entry
                    .components
                    .iter()
                    .zip(&base_components)
                    .all(|(raw, want)| match raw {
                        crate::FsName::Bytes(b) => b.as_slice() == want.as_bytes(),
                        crate::FsName::Utf16(u) => {
                            String::from_utf16(u)
                                .ok()
                                .map(|s| hfsplus::catalog::name_to_path_component(&s))
                                .as_deref()
                                == Some(*want)
                        }
                    })
            })
            .collect();

        if matching.is_empty() {
            return Err(crate::error::DppError::NoEntriesFound(
                base_path.to_string(),
            ));
        }

        std::fs::create_dir_all(dest)?;

        let mut stats = ExtractStats::default();
        let host = crate::host_path::HostOs::current();
        let mut created = CreatedSet::default();

        for entry in &matching {
            let rel_components = &entry.components[base_components.len()..];
            if rel_components.is_empty() {
                if entry.entry.kind == FsEntryKind::Directory {
                    stats.dirs += 1;
                }
                continue;
            }

            let display = entry.display_path();
            let dest_path = dest.join(crate::host_path::host_relative_components(
                rel_components,
                host,
            )?);
            let kind = entry.entry.kind;
            let size = entry.entry.size;
            match kind {
                FsEntryKind::Directory => {
                    create_extracted_dir(&dest_path, &display, options, &mut created)?;
                    stats.dirs += 1;
                }
                FsEntryKind::File => {
                    let mut file =
                        create_extracted_file(&dest_path, &display, options, &mut created)?;
                    let read = self.read_file_to_by_id(entry.entry.id, &mut file);
                    // `read_file_to` returns what it recovered, which is short
                    // when a file's extents end early. A short file must not
                    // pass as extracted, nor stay behind looking complete.
                    let n = match read {
                        Ok(n) if n == size => n,
                        outcome => {
                            drop(file);
                            let _ = std::fs::remove_file(&dest_path);
                            let n = outcome?;
                            let msg = format!(
                                "{display}: recovered {n} of {size} bytes; extraction stopped"
                            );
                            return Err(match self {
                                FilesystemHandle::Hfs(_) => {
                                    hfsplus::HfsPlusError::CorruptedData(msg).into()
                                }
                                FilesystemHandle::Apfs(_) => {
                                    apfs::ApfsError::CorruptedData(msg).into()
                                }
                            });
                        }
                    };
                    stats.bytes += n;
                    stats.files += 1;
                }
                FsEntryKind::Symlink => {
                    stats.symlinks_skipped += 1;
                }
            }
        }

        Ok(stats)
    }
}

/// Convenience: walk a DMG and list all .pkg files found
pub fn find_packages(dmg_path: impl AsRef<Path>) -> Result<Vec<String>> {
    find_packages_with_limits(dmg_path, Limits::default())
}

/// [`find_packages`] under the given limits.
pub fn find_packages_with_limits(
    dmg_path: impl AsRef<Path>,
    limits: Limits,
) -> Result<Vec<String>> {
    let mut pipeline = DmgPipeline::open_with_limits(dmg_path, limits)?;
    let mut fs = pipeline.open_filesystem()?;

    let entries = fs.walk()?;
    let pkgs: Vec<String> = entries
        .into_iter()
        .filter(|e| e.entry.kind == FsEntryKind::File)
        .filter_map(|e| e.path_str().ok().filter(|p| p.ends_with(".pkg")))
        .collect();

    Ok(pkgs)
}

/// Convenience: extract a PKG payload from a DMG in one call, into memory.
///
/// Uses the default [`Limits`], so a payload over
/// [`crate::DEFAULT_MAX_PAYLOAD`] is refused; see
/// [`extract_pkg_payload_with_limits`].
pub fn extract_pkg_payload(
    dmg_path: impl AsRef<Path>,
    pkg_path: &str,
    component: &str,
) -> Result<pbzx::Archive> {
    extract_pkg_payload_with_limits(dmg_path, pkg_path, component, Limits::default())
}

/// [`extract_pkg_payload`] under the given limits.
pub fn extract_pkg_payload_with_limits(
    dmg_path: impl AsRef<Path>,
    pkg_path: &str,
    component: &str,
    limits: Limits,
) -> Result<pbzx::Archive> {
    let mut pipeline = DmgPipeline::open_with_limits(dmg_path, limits)?;
    let mut fs = pipeline.open_filesystem()?;
    let mut pkg = fs.open_pkg_streaming(pkg_path)?;
    fs.open_payload(&mut pkg, component)
}

#[cfg(all(test, feature = "extract", unix))]
mod created_set_tests {
    use super::CreatedSet;

    /// Two host names for one file count as the same entry, so `overwrite`
    /// cannot replace a file this extraction wrote. A hard link stands in on
    /// every host; on a case-insensitive host (macOS by default) the case
    /// variant itself is checked too.
    #[test]
    fn aliases_of_a_created_file_are_recognised() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("Name");
        let alias = dir.path().join("alias");
        std::fs::write(&a, b"x").unwrap();
        std::fs::hard_link(&a, &alias).unwrap();
        let other = dir.path().join("other");
        std::fs::write(&other, b"y").unwrap();

        let mut created = CreatedSet::default();
        created.insert(&a).unwrap();
        assert!(created.contains(&alias).unwrap());
        assert!(!created.contains(&other).unwrap());

        let variant = dir.path().join("name");
        if variant.exists() {
            assert!(created.contains(&variant).unwrap());
        }
    }
}
