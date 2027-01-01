#![forbid(unsafe_code)]

pub mod attributes;
pub mod btree;
pub mod catalog;
pub mod error;
mod extent_map;
pub mod extents;
pub mod unicode;
pub mod volume;

#[cfg(any(test, feature = "testutil"))]
pub mod testutil;

pub use error::{HfsPlusError, Result};
pub use volume::{JournalState, VolumeAttributes, VolumeHeader};

/// Failure while decoding a transparently compressed file.
#[cfg(feature = "decmpfs")]
pub use cmpfs::CmpfsError as CompressionError;
/// `com.apple.decmpfs` header of a transparently compressed file.
#[cfg(feature = "decmpfs")]
pub use cmpfs::Header as CompressionHeader;
/// Where a compressed file's payload lives.
#[cfg(feature = "decmpfs")]
pub use cmpfs::Storage as CompressionStorage;
/// Whether an extended attribute is user data or compression machinery.
#[cfg(feature = "decmpfs")]
pub use cmpfs::XattrKind;

use std::collections::HashSet;
use std::io::{Read, Seek, Write};

/// Deepest folder nesting [`HfsVolume::walk`] follows. Every level repeats
/// its ancestors' path, so an unbounded depth costs quadratic memory in a
/// crafted tree; real volumes stay far shallower.
pub const MAX_WALK_DEPTH: usize = 1024;

/// Largest cumulative path bytes [`HfsVolume::walk`] will retain across all
/// entries. Each entry carries its full path, so a deep tree with many leaves
/// can amplify a small catalog into gigabytes even under [`MAX_WALK_DEPTH`].
pub const MAX_WALK_PATH_BYTES: usize = 128 << 20; // 128 MiB

/// Largest `com.apple.decmpfs` extended attribute value this reader will
/// buffer. macOS caps inline `decmpfs` attributes at 3802 bytes
/// (`MAX_DECMPFS_XATTR_SIZE`); 64 KiB leaves wide headroom while stopping a
/// crafted fork-type `com.apple.decmpfs` attribute from buffering gigabytes
/// during listings or decompression.
#[cfg(feature = "decmpfs")]
pub const MAX_DECMPFS_XATTR_BYTES: u64 = 64 << 10;

/// Extended attribute name macOS maps to a file's resource fork
/// (`XATTR_RESOURCEFORK_NAME` in `core/hfs_xattr.c:403`).
pub const RESOURCE_FORK_XATTR_NAME: &str = "com.apple.ResourceFork";

/// Fixed `com.apple.decmpfs` header length (`magic`, `compression_type`,
/// `uncompressed_size`).
#[cfg(feature = "decmpfs")]
const DECMPFS_HEADER_BYTES: u64 = 16;

/// Entry kind in the filesystem
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
}

/// A directory entry returned by list_directory
#[derive(Debug, Clone)]
pub struct DirEntry {
    /// Raw UTF-16 code units as stored in the catalog key. Use
    /// [`Self::name_str`] for strict UTF-16 decoding or [`Self::cnid`] as the
    /// catalog identity.
    pub name: Vec<u16>,
    /// Catalog Node ID
    pub cnid: u32,
    /// Entry type
    pub kind: EntryKind,
    /// Data fork logical size (0 for directories)
    pub size: u64,
    /// HFS+ creation date (seconds since 1904-01-01)
    pub create_date: u32,
    /// HFS+ modification date
    pub modify_date: u32,
}

impl DirEntry {
    /// Decode the stored UTF-16 name strictly, failing loudly if it contains
    /// unpaired surrogates.
    pub fn name_str(&self) -> Result<String> {
        String::from_utf16(&self.name).map_err(|_| {
            HfsPlusError::CorruptedData(format!(
                "entry CNID {} has invalid UTF-16 name: {:04X?}",
                self.cnid, self.name
            ))
        })
    }
}

/// HFS+ permissions (BSD-style)
#[derive(Debug, Clone)]
pub struct HfsPermissions {
    pub owner_id: u32,
    pub group_id: u32,
    pub mode: u16,
}

/// Detailed file/directory metadata
#[derive(Debug, Clone)]
pub struct FileStat {
    pub cnid: u32,
    pub kind: EntryKind,
    pub size: u64,
    pub create_date: u32,
    pub modify_date: u32,
    pub permissions: HfsPermissions,
    /// Raw catalog record `flags` (`kHFS*Mask`, `core/hfs_format.h`).
    pub flags: u16,
    pub data_fork_extents: u32,
    pub resource_fork_size: u64,
    /// Present when the file is transparently compressed. `size` above is then
    /// the decompressed size; the data fork is empty.
    ///
    /// Also the signal that the file's compression is already resolved: the
    /// attributes listed as `XattrKind::Compression` must not be replicated
    /// onto an extracted copy.
    #[cfg(feature = "decmpfs")]
    pub compression: Option<CompressionHeader>,
}

impl FileStat {
    /// Whether [`catalog::FLAG_FILE_LOCKED`] is set on a non-directory entry.
    ///
    /// Returns `false` for [`EntryKind::Directory`] because macOS exempts
    /// folders from `kHFSFileLockedMask`. Callers wanting the raw bit on a
    /// folder should read [`Self::flags`] directly.
    pub fn is_locked(&self) -> bool {
        self.kind != EntryKind::Directory && self.flags & catalog::FLAG_FILE_LOCKED != 0
    }

    /// Whether [`catalog::FLAG_HAS_ATTRIBUTES`] is set on the catalog record.
    pub fn has_attributes(&self) -> bool {
        self.flags & catalog::FLAG_HAS_ATTRIBUTES != 0
    }

    /// Whether [`catalog::FLAG_HAS_SECURITY`] is set on the catalog record.
    pub fn has_security(&self) -> bool {
        self.flags & catalog::FLAG_HAS_SECURITY != 0
    }

    /// Whether [`catalog::FLAG_HAS_DATE_ADDED`] is set on the catalog record.
    pub fn has_date_added(&self) -> bool {
        self.flags & catalog::FLAG_HAS_DATE_ADDED != 0
    }
}

/// An extended attribute name, classified so a caller replicating metadata can
/// skip compression machinery.
#[cfg(feature = "decmpfs")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XattrEntry {
    /// Attribute name.
    pub name: String,
    /// Whether this is user data or transparent-compression machinery.
    pub kind: XattrKind,
}

/// Entry from walk() — includes raw UTF-16 path components
#[derive(Debug, Clone)]
pub struct WalkEntry {
    /// Raw UTF-16 code units of each path component from the volume root.
    pub components: Vec<Vec<u16>>,
    pub entry: DirEntry,
}

impl WalkEntry {
    /// Format the walked path strictly as a `/`-separated UTF-8 string
    /// (swapping `/` inside a component to `:`, as macOS does). Fails loudly
    /// if any component contains unpaired UTF-16 surrogates.
    pub fn path_str(&self) -> Result<String> {
        let mut out = String::new();
        for comp in &self.components {
            let s = String::from_utf16(comp).map_err(|_| {
                HfsPlusError::CorruptedData(format!(
                    "entry CNID {} has invalid UTF-16 path component: {:04X?}",
                    self.entry.cnid, comp
                ))
            })?;
            out.push('/');
            out.push_str(&catalog::name_to_path_component(&s));
        }
        Ok(out)
    }
}

fn is_symlink_mode(mode: u16) -> bool {
    mode & 0o170000 == 0o120000
}

/// Pair each attribute name with its kind.
///
/// Matches Apple's `hfs_hides_xattr` (`core/hfs_vnops.c:447`) and
/// `decmpfs_hides_xattr` (`bsd/kern/decmpfs.c:1071`): the file counts as
/// compressed only when both `UF_COMPRESSED` and `com.apple.decmpfs` are
/// present, which is the same condition `read_file` decompresses on. When
/// `UF_COMPRESSED` is clear, macOS exposes a leftover `com.apple.decmpfs`
/// attribute as an ordinary user attribute rather than hiding it (whereas
/// `cmpfs::classify_xattr` treats the header name as machinery on its own).
#[cfg(feature = "decmpfs")]
fn classify(names: Vec<String>, has_compressed_flag: bool) -> Vec<XattrEntry> {
    let compressed = has_compressed_flag && names.iter().any(|name| name == cmpfs::XATTR_NAME);
    names
        .into_iter()
        .map(|name| XattrEntry {
            kind: if compressed {
                cmpfs::classify_xattr(&name, true)
            } else {
                XattrKind::User
            },
            name,
        })
        .collect()
}

/// Whether an optional system B-tree fork (`extents_file` or
/// `attributes_file`) is absent.
///
/// In Apple's xnu (`core/hfs_vfsutils.c:376-411`) and Linux
/// (`fs/hfsplus/super.c:764`), `extentsFile` is mandatory; for optional
/// B-trees (`attributesFile`, `startupFile`), xnu
/// (`hfs_vfsutils.c:494,546`), `fsck_hfs` (`SVerify1.c:730`), and Linux
/// (`super.c:775`) all gate presence on `totalBlocks != 0`. Once opened,
/// `BTOpenPath` (`core/BTree.c:203`) fails if `logicalSize < 512`.
///
/// Matching `total_blocks == 0` here accepts volumes macOS mounts normally
/// (including a stale non-zero `logical_size` when `total_blocks == 0`),
/// while `total_blocks > 0` with `logical_size < 512` still fails in
/// `read_btree_header` with `InvalidBTree`.
fn is_empty_btree_fork(fork: &volume::ForkData) -> bool {
    fork.total_blocks == 0
}

fn load_extents_btree<'a, R: Read + Seek>(
    reader: &mut R,
    extents_file: &volume::ForkData,
    block_size: u32,
    slot: &'a mut Option<Option<btree::BTreeHeaderRecord>>,
) -> Result<Option<&'a btree::BTreeHeaderRecord>> {
    if slot.is_none() {
        let header = if is_empty_btree_fork(extents_file) {
            None
        } else {
            Some(btree::read_btree_header(reader, extents_file, block_size)?)
        };
        *slot = Some(header);
    }
    Ok(slot.as_ref().and_then(|opt| opt.as_ref()))
}

/// High-level HFS+/HFSX volume reader
pub struct HfsVolume<R: Read + Seek> {
    reader: R,
    pub(crate) header: VolumeHeader,
    pub(crate) catalog_btree_header: btree::BTreeHeaderRecord,
    /// Extents Overflow B-tree header, read on first overflow lookup.
    /// `Some(None)` records a volume with no extents file. Loading it lazily
    /// matches `attributes_btree_header` and keeps a missing or damaged extents
    /// tree from failing `open` or inline-extent reads.
    extents_btree_header: Option<Option<btree::BTreeHeaderRecord>>,
    /// Attributes B-tree header, read on first use. `Some(None)` records a
    /// volume with no attributes file. Loading it lazily keeps a damaged
    /// attributes tree from failing `open` for callers that never ask for an
    /// extended attribute.
    attributes_btree_header: Option<Option<btree::BTreeHeaderRecord>>,
    /// Largest fork, attribute or decompressed file buffered in memory;
    /// `None` is unbounded. See [`HfsVolume::set_max_in_memory`].
    max_in_memory: Option<u64>,
}

/// The in-memory limit every volume opens with: generous for real files, but
/// a bound against one that declares a huge size. See
/// [`HfsVolume::set_max_in_memory`].
pub const DEFAULT_MAX_IN_MEMORY: u64 = 4 << 30; // 4 GiB

impl<R: Read + Seek> HfsVolume<R> {
    /// Open and validate an HFS+/HFSX volume
    pub fn open(mut reader: R) -> Result<Self> {
        let header = volume::VolumeHeader::parse(&mut reader)?;

        // Read catalog B-tree header
        let catalog_btree_header =
            btree::read_btree_header(&mut reader, &header.catalog_file, header.block_size)?;
        if catalog_btree_header.root_node == 0 {
            return Err(HfsPlusError::InvalidBTree(
                "catalog B-tree header has root_node 0".into(),
            ));
        }

        Ok(HfsVolume {
            reader,
            header,
            catalog_btree_header,
            extents_btree_header: None,
            attributes_btree_header: None,
            max_in_memory: Some(DEFAULT_MAX_IN_MEMORY),
        })
    }

    /// Set the most the volume buffers in memory for one read, or `None` for
    /// no limit. Volumes open with [`DEFAULT_MAX_IN_MEMORY`].
    ///
    /// Applies to [`Self::read_file`], to [`Self::get_xattr`] and the
    /// `com.apple.decmpfs` attribute read behind [`Self::stat`] and
    /// directory listings, and to a compressed file's resource fork and
    /// decompressed contents — including in [`Self::read_file_to`], which
    /// must decompress a compressed file whole. A read over the limit fails
    /// with [`HfsPlusError::OutputTooLarge`] before it is buffered. Streaming
    /// an uncompressed file with [`Self::read_file_to`] or
    /// [`Self::open_file`] buffers nothing and is not limited.
    pub fn set_max_in_memory(&mut self, max: Option<u64>) {
        self.max_in_memory = max;
    }

    /// The current in-memory limit; see [`Self::set_max_in_memory`].
    pub fn max_in_memory(&self) -> Option<u64> {
        self.max_in_memory
    }

    /// Access the parsed volume header
    pub fn volume_header(&self) -> &VolumeHeader {
        &self.header
    }

    /// Journal state derived solely from the volume header (no extra I/O);
    /// see [`VolumeHeader::journal_state`].
    ///
    /// [`Self::open`] intentionally remains non-fatal on dirty journaled
    /// volumes so forensic callers can inspect pre-replay home blocks.
    pub fn journal_state(&self) -> JournalState {
        self.header.journal_state()
    }

    fn resolve_catalog_overflow(&mut self) -> Result<()> {
        let extents_btree = load_extents_btree(
            &mut self.reader,
            &self.header.extents_file,
            self.header.block_size,
            &mut self.extents_btree_header,
        )?;
        self.catalog_btree_header.resolve_overflow_extents(
            &mut self.reader,
            extents_btree,
            catalog::CNID_CATALOG_FILE,
        )
    }

    fn with_catalog_btree<T>(
        &mut self,
        mut f: impl FnMut(&mut R, &VolumeHeader, &btree::BTreeHeaderRecord) -> Result<T>,
    ) -> Result<T> {
        match f(&mut self.reader, &self.header, &self.catalog_btree_header) {
            Err(err) if self.catalog_btree_header.can_resolve_overflow(&err) => {
                self.resolve_catalog_overflow()?;
                f(&mut self.reader, &self.header, &self.catalog_btree_header)
            }
            other => other,
        }
    }

    /// The volume name, from the root folder's thread record; see
    /// [`catalog::volume_name`].
    ///
    /// Returned as stored: a `/` in it is not swapped for `:`. Fails with
    /// [`HfsPlusError::CorruptedData`] when the name is not valid UTF-16 or the
    /// root folder's thread and folder records disagree.
    pub fn volume_name(&mut self) -> Result<String> {
        self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::volume_name(reader, header, catalog_btree)
        })
    }

    /// List entries in a directory by path.
    ///
    /// Paths here and in every other path-taking method follow macOS's
    /// convention: a `:` in a component stands for a `/` in the on-disk
    /// name. See [`catalog::resolve_path`].
    ///
    /// Fails with [`HfsPlusError::CorruptedData`] when two entries would share
    /// a path; see [`Self::walk`].
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let cnid = self.resolve_path_to_cnid(path)?;
        self.list_folder(cnid)
    }

    /// [`Self::list_directory`] for the folder with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it. No path is involved, so this lists any
    /// folder, whatever its name.
    pub fn list_directory_by_id(&mut self, cnid: u32) -> Result<Vec<DirEntry>> {
        if cnid != catalog::CNID_ROOT_FOLDER {
            let record = self.with_catalog_btree(|reader, header, catalog_btree| {
                catalog::lookup_by_id(reader, header, catalog_btree, cnid)
            })?;
            if !matches!(record, catalog::CatalogRecord::Folder(_)) {
                return Err(HfsPlusError::NotADirectory(format!("CNID {cnid}")));
            }
        }
        self.list_folder(cnid)
    }

    /// Make listed sizes agree with `stat`: a compressed file's data fork is
    /// empty, so its listed size is the decmpfs header's uncompressed size,
    /// exactly as `stat` reports it.
    ///
    /// PROVISIONAL(anomaly-channel): a malformed `com.apple.decmpfs` header
    /// (`HfsPlusError::Compression`) on one `UF_COMPRESSED` file degrades to
    /// its raw fork size here so healthy siblings still list and `walk()`
    /// completes; `stat`, `read_file`, `read_file_to`, and `open_file` on that
    /// file remain strict. Structural and DoS errors (`CorruptedData` for an
    /// oversize fork attribute, `OutputTooLarge`, `InvalidBTree`, `Io`) still
    /// fail loudly. Once an anomaly channel exists, report the corrupt header
    /// there instead of degrading silently.
    #[cfg(feature = "decmpfs")]
    fn resolve_entry_sizes(&mut self, entries: &mut [DirEntry], owner_flags: &[u8]) -> Result<()> {
        for (entry, &flags) in entries.iter_mut().zip(owner_flags) {
            if entry.kind != EntryKind::File || flags & catalog::UF_COMPRESSED == 0 {
                continue;
            }
            match self.compression(entry.cnid, flags) {
                Ok(Some(header)) => entry.size = header.uncompressed_size,
                Ok(None) | Err(HfsPlusError::Compression(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Ensure the Attributes B-tree header is loaded once; returns `true` when
    /// the volume has an attributes file.
    fn ensure_attributes_btree_loaded(&mut self) -> Result<bool> {
        if self.attributes_btree_header.is_none() {
            let header = if is_empty_btree_fork(&self.header.attributes_file) {
                None
            } else {
                Some(btree::read_btree_header(
                    &mut self.reader,
                    &self.header.attributes_file,
                    self.header.block_size,
                )?)
            };
            self.attributes_btree_header = Some(header);
        }
        Ok(matches!(self.attributes_btree_header, Some(Some(_))))
    }

    fn resolve_attributes_overflow(&mut self) -> Result<()> {
        let Some(Some(attrs)) = self.attributes_btree_header.as_mut() else {
            return Ok(());
        };
        let extents_btree = load_extents_btree(
            &mut self.reader,
            &self.header.extents_file,
            self.header.block_size,
            &mut self.extents_btree_header,
        )?;
        attrs.resolve_overflow_extents(
            &mut self.reader,
            extents_btree,
            catalog::CNID_ATTRIBUTES_FILE,
        )
    }

    fn with_attributes_btree<T>(
        &mut self,
        default: T,
        mut f: impl FnMut(&mut R, &btree::BTreeHeaderRecord) -> Result<T>,
    ) -> Result<T> {
        if !self.ensure_attributes_btree_loaded()? {
            return Ok(default);
        }
        let attrs = self
            .attributes_btree_header
            .as_ref()
            .and_then(Option::as_ref)
            .expect("ensure_attributes_btree_loaded returned true");
        match f(&mut self.reader, attrs) {
            Err(err) if attrs.can_resolve_overflow(&err) => {
                self.resolve_attributes_overflow()?;
                let attrs = self
                    .attributes_btree_header
                    .as_ref()
                    .and_then(Option::as_ref)
                    .expect("attributes_btree_header remains Some");
                f(&mut self.reader, attrs)
            }
            other => other,
        }
    }

    /// Read an extended attribute, or `None` when the entry has no attribute
    /// of that name.
    ///
    /// Asking for [`RESOURCE_FORK_XATTR_NAME`] (`"com.apple.ResourceFork"`)
    /// delegates to the file's catalog resource fork (returning `None` when
    /// empty or for a directory), matching macOS `hfs_vnop_getxattr`
    /// (`core/hfs_xattr.c:403`) and [`Self::read_resource_fork`], and ignoring
    /// any ghost record with that name in the Attributes B-tree. Use
    /// [`attributes::lookup`] to inspect raw Attributes B-tree entries.
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let (record, _) = self.resolve_path_to_record(path)?;
        if name == RESOURCE_FORK_XATTR_NAME {
            return self.get_resource_fork_xattr(&record, path);
        }
        let cnid = match record {
            catalog::CatalogRecord::Folder(f) => f.folder_id,
            catalog::CatalogRecord::File(f) => f.file_id,
            _ => {
                return Err(HfsPlusError::CorruptedData(
                    "unexpected thread record".into(),
                ));
            }
        };
        self.read_raw_xattr_by_id(cnid, name)
    }

    /// [`Self::get_xattr`] for the entry with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it.
    ///
    /// Asking for [`RESOURCE_FORK_XATTR_NAME`] reads the file's catalog
    /// resource fork rather than the Attributes B-tree.
    pub fn get_xattr_by_id(&mut self, cnid: u32, name: &str) -> Result<Option<Vec<u8>>> {
        if name == RESOURCE_FORK_XATTR_NAME {
            if cnid == catalog::CNID_ROOT_FOLDER {
                return Ok(None);
            }
            let record = self.with_catalog_btree(|reader, header, catalog_btree| {
                catalog::lookup_by_id(reader, header, catalog_btree, cnid)
            })?;
            return self.get_resource_fork_xattr(&record, &format!("CNID {cnid}"));
        }
        self.read_raw_xattr_by_id(cnid, name)
    }

    fn get_resource_fork_xattr(
        &mut self,
        record: &catalog::CatalogRecord,
        label: &str,
    ) -> Result<Option<Vec<u8>>> {
        match record {
            catalog::CatalogRecord::File(f) if f.resource_fork.logical_size > 0 => {
                Ok(Some(self.read_resource_fork_record(f, label)?))
            }
            catalog::CatalogRecord::File(_) | catalog::CatalogRecord::Folder(_) => Ok(None),
            _ => Err(HfsPlusError::CorruptedData(
                "unexpected thread record".into(),
            )),
        }
    }

    fn read_raw_xattr_by_id(&mut self, cnid: u32, name: &str) -> Result<Option<Vec<u8>>> {
        let block_size = self.header.block_size;
        let max_in_memory = self.max_in_memory;
        self.with_attributes_btree(None, |reader, attributes| {
            match attributes::lookup(reader, attributes, cnid, name)? {
                None => Ok(None),
                Some(attributes::AttrValue::Inline(data)) => Ok(Some(data)),
                Some(attributes::AttrValue::Fork(fork)) => {
                    let mut data = Vec::new();
                    extents::read_fork_with(
                        reader,
                        block_size,
                        &fork,
                        cnid,
                        max_in_memory,
                        &mut data,
                        |r, start| attributes::lookup_extents(r, attributes, cnid, name, start),
                    )?;
                    Ok(Some(data))
                }
            }
        })
    }

    /// Every extended attribute on a file or directory, classified.
    ///
    /// Nothing is filtered out: a caller inspecting the volume sees what the
    /// volume holds. [`XattrKind::Compression`] marks the attributes macOS
    /// hides, which [`Self::read_file`] has already resolved and which must
    /// not be copied onto an extracted file.
    ///
    /// Scans the Attributes B-tree, so it costs more than a single
    /// [`Self::get_xattr`]; prefer that when the name is known.
    ///
    /// This lists Attributes B-tree entries only and does not synthesize
    /// [`RESOURCE_FORK_XATTR_NAME`] for a catalog resource fork (unlike APFS
    /// or macOS `listxattr`); see [`FileStat::resource_fork_size`] and
    /// [`Self::read_resource_fork`]. [`Self::get_xattr`] still routes
    /// [`RESOURCE_FORK_XATTR_NAME`] to the catalog resource fork.
    #[cfg(feature = "decmpfs")]
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<XattrEntry>> {
        let (record, _) = self.resolve_path_to_record(path)?;
        let (cnid, has_compressed_flag) = match record {
            catalog::CatalogRecord::Folder(f) => (f.folder_id, false),
            catalog::CatalogRecord::File(f) => (
                f.file_id,
                !is_symlink_mode(f.permissions.file_mode) && f.has_compressed_flag(),
            ),
            _ => {
                return Err(HfsPlusError::CorruptedData(
                    "unexpected thread record".into(),
                ));
            }
        };
        self.list_xattrs_resolved(cnid, has_compressed_flag)
    }

    /// [`Self::list_xattrs`] for the entry with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it.
    #[cfg(feature = "decmpfs")]
    pub fn list_xattrs_by_id(&mut self, cnid: u32) -> Result<Vec<XattrEntry>> {
        let has_compressed_flag = if cnid == catalog::CNID_ROOT_FOLDER {
            false
        } else {
            let record = self.with_catalog_btree(|reader, header, catalog_btree| {
                catalog::lookup_by_id(reader, header, catalog_btree, cnid)
            })?;
            match record {
                catalog::CatalogRecord::Folder(_) => false,
                catalog::CatalogRecord::File(f) => {
                    !is_symlink_mode(f.permissions.file_mode) && f.has_compressed_flag()
                }
                _ => {
                    return Err(HfsPlusError::CorruptedData(
                        "unexpected thread record".into(),
                    ));
                }
            }
        };
        self.list_xattrs_resolved(cnid, has_compressed_flag)
    }

    #[cfg(feature = "decmpfs")]
    fn list_xattrs_resolved(
        &mut self,
        cnid: u32,
        has_compressed_flag: bool,
    ) -> Result<Vec<XattrEntry>> {
        let names = self.with_attributes_btree(Vec::new(), |reader, attributes| {
            attributes::list_names(reader, attributes, cnid)
        })?;
        Ok(classify(names, has_compressed_flag))
    }

    /// Read `com.apple.decmpfs`, rejecting fork-type values over
    /// [`MAX_DECMPFS_XATTR_BYTES`]. When `header_only` is set, a fork-type
    /// attribute is capped to its 16-byte header so listings and `stat` avoid
    /// reading the full payload.
    #[cfg(feature = "decmpfs")]
    fn read_decmpfs_xattr(&mut self, file_id: u32, header_only: bool) -> Result<Option<Vec<u8>>> {
        let block_size = self.header.block_size;
        let max_in_memory = self.max_in_memory;
        self.with_attributes_btree(None, |reader, attributes| {
            match attributes::lookup(reader, attributes, file_id, cmpfs::XATTR_NAME)? {
                None => Ok(None),
                Some(attributes::AttrValue::Inline(data)) => Ok(Some(data)),
                Some(attributes::AttrValue::Fork(mut fork)) => {
                    if fork.logical_size > MAX_DECMPFS_XATTR_BYTES {
                        return Err(HfsPlusError::CorruptedData(format!(
                            "file {file_id}: com.apple.decmpfs attribute declares {} bytes, \
                             exceeding the {MAX_DECMPFS_XATTR_BYTES}-byte limit",
                            fork.logical_size
                        )));
                    }
                    if let Some(limit) = max_in_memory
                        && fork.logical_size > limit
                    {
                        return Err(HfsPlusError::OutputTooLarge {
                            size: fork.logical_size,
                            limit,
                        });
                    }
                    if header_only {
                        fork.logical_size = fork.logical_size.min(DECMPFS_HEADER_BYTES);
                    }
                    let mut data = Vec::new();
                    extents::read_fork_with(
                        reader,
                        block_size,
                        &fork,
                        file_id,
                        max_in_memory,
                        &mut data,
                        |r, start| {
                            attributes::lookup_extents(
                                r,
                                attributes,
                                file_id,
                                cmpfs::XATTR_NAME,
                                start,
                            )
                        },
                    )?;
                    Ok(Some(data))
                }
            }
        })
    }

    /// The `com.apple.decmpfs` header of a transparently compressed file, or
    /// `None` when `UF_COMPRESSED` is clear or the attribute is absent.
    #[cfg(feature = "decmpfs")]
    fn compression(&mut self, file_id: u32, owner_flags: u8) -> Result<Option<CompressionHeader>> {
        if owner_flags & catalog::UF_COMPRESSED == 0 {
            return Ok(None);
        }
        let Some(attr) = self.read_decmpfs_xattr(file_id, true)? else {
            return Ok(None);
        };
        Ok(Some(CompressionHeader::parse(&attr)?))
    }

    /// [`Self::compression`] for a catalog file record, returning `None` for
    /// symlinks as well as files without `UF_COMPRESSED`.
    #[cfg(feature = "decmpfs")]
    fn compression_for_file(
        &mut self,
        file: &catalog::CatalogFile,
    ) -> Result<Option<CompressionHeader>> {
        if is_symlink_mode(file.permissions.file_mode) {
            return Ok(None);
        }
        self.compression(file.file_id, file.permissions.owner_flags)
    }

    /// Decompress a transparently compressed file.
    ///
    /// Whole-file, unlike the extent path: compression blocks are addressed
    /// relative to the decompressed output, so nothing can be emitted before
    /// the block covering it has been decoded.
    ///
    /// The resource fork here is the file's real fork from the catalog record,
    /// not an extended attribute — HFS+ has one, so it does not need the
    /// `com.apple.ResourceFork` attribute APFS uses.
    #[cfg(feature = "decmpfs")]
    fn read_compressed(
        &mut self,
        file_record: &catalog::CatalogFile,
        header: &CompressionHeader,
    ) -> Result<Vec<u8>> {
        // The output is buffered whole, even for read_file_to, and cmpfs
        // refuses to produce more than the header declares.
        if let Some(limit) = self.max_in_memory
            && header.uncompressed_size > limit
        {
            return Err(HfsPlusError::OutputTooLarge {
                size: header.uncompressed_size,
                limit,
            });
        }

        let attr = self
            .read_decmpfs_xattr(file_record.file_id, false)?
            .ok_or_else(|| {
                HfsPlusError::CorruptedData(format!(
                    "file {} lost its decmpfs attribute",
                    file_record.file_id
                ))
            })?;

        let resource_fork = if header.storage() == CompressionStorage::ResourceFork {
            if file_record.resource_fork.logical_size == 0 {
                return Err(HfsPlusError::CorruptedData(format!(
                    "file {} is compressed into its resource fork, but the fork is empty",
                    file_record.file_id
                )));
            }
            let (data, _) = self.read_fork_in_memory(
                &file_record.resource_fork,
                file_record.file_id,
                extents::FORK_TYPE_RESOURCE,
            )?;
            Some(data)
        } else {
            None
        };

        Ok(cmpfs::decompress(&attr, resource_fork.as_deref())?)
    }

    /// Read a file's data or resource fork into memory, refusing one larger
    /// than the in-memory limit. Returns the bytes and how many were read.
    fn read_fork_in_memory(
        &mut self,
        fork: &volume::ForkData,
        file_id: u32,
        fork_type: u8,
    ) -> Result<(Vec<u8>, u64)> {
        let mut data = Vec::new();
        let block_size = self.header.block_size;
        let extents_file = &self.header.extents_file;
        let extents_btree_slot = &mut self.extents_btree_header;
        let read = extents::read_fork_with(
            &mut self.reader,
            block_size,
            fork,
            file_id,
            self.max_in_memory,
            &mut data,
            |reader, start| match load_extents_btree(
                reader,
                extents_file,
                block_size,
                extents_btree_slot,
            )? {
                Some(btree) => {
                    extents::lookup_overflow_extents(reader, btree, file_id, fork_type, start)
                }
                None => Ok(Vec::new()),
            },
        )?;
        Ok((data, read))
    }

    /// Read an entire file into memory.
    ///
    /// Errors with [`HfsPlusError::CorruptedData`] if the fork's extents run
    /// out before its declared `logical_size` is reached. `Vec<u8>` cannot
    /// represent "complete except for a hole", so a short read has to be a
    /// failure here rather than a quietly truncated buffer; use
    /// [`HfsVolume::read_file_to`], which returns the byte count, to
    /// recover as much as the volume can give.
    ///
    /// Transparently compressed files are decompressed; see [`Self::stat`] to
    /// detect one first.
    ///
    /// Fails with [`HfsPlusError::OutputTooLarge`] for a file larger than the
    /// in-memory limit; see [`Self::set_max_in_memory`].
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let file_record = self.resolve_path_to_file(path)?;
        self.read_record(&file_record, path)
    }

    /// [`Self::read_file`] for the file with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it. No path is involved, so this reads any
    /// listed file, whatever its name.
    pub fn read_file_by_id(&mut self, cnid: u32) -> Result<Vec<u8>> {
        let record = self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::lookup_by_id(reader, header, catalog_btree, cnid)
        })?;
        let catalog::CatalogRecord::File(file_record) = record else {
            return Err(HfsPlusError::NotADirectory(format!("CNID {cnid}")));
        };
        self.read_record(&file_record, &format!("CNID {cnid}"))
    }

    /// Read a file's raw resource fork into memory.
    ///
    /// Returns an empty `Vec` when the file has no resource fork. Fails with
    /// [`HfsPlusError::OutputTooLarge`] if the fork exceeds
    /// [`Self::max_in_memory`], and with [`HfsPlusError::CorruptedData`] if
    /// the extents end before the declared `logical_size`.
    pub fn read_resource_fork(&mut self, path: &str) -> Result<Vec<u8>> {
        let file_record = self.resolve_path_to_file(path)?;
        self.read_resource_fork_record(&file_record, path)
    }

    /// [`Self::read_resource_fork`] for the file with catalog node ID `cnid`,
    /// as [`DirEntry::cnid`] reports it.
    pub fn read_resource_fork_by_id(&mut self, cnid: u32) -> Result<Vec<u8>> {
        let record = self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::lookup_by_id(reader, header, catalog_btree, cnid)
        })?;
        let catalog::CatalogRecord::File(file_record) = record else {
            return Err(HfsPlusError::NotADirectory(format!("CNID {cnid}")));
        };
        self.read_resource_fork_record(&file_record, &format!("CNID {cnid}"))
    }

    fn read_resource_fork_record(
        &mut self,
        file_record: &catalog::CatalogFile,
        label: &str,
    ) -> Result<Vec<u8>> {
        let declared_size = file_record.resource_fork.logical_size;
        if let Some(limit) = self.max_in_memory
            && declared_size > limit
        {
            return Err(HfsPlusError::OutputTooLarge {
                size: declared_size,
                limit,
            });
        }
        if declared_size == 0 {
            return Ok(Vec::new());
        }
        let (buf, bytes_read) = self.read_fork_in_memory(
            &file_record.resource_fork,
            file_record.file_id,
            extents::FORK_TYPE_RESOURCE,
        )?;
        if bytes_read != declared_size {
            return Err(HfsPlusError::CorruptedData(format!(
                "resource fork of file {label:?} declares {declared_size} bytes but only \
                 {bytes_read} could be read; its extent chain ends early"
            )));
        }
        Ok(buf)
    }

    fn read_record(&mut self, file_record: &catalog::CatalogFile, label: &str) -> Result<Vec<u8>> {
        #[cfg(feature = "decmpfs")]
        {
            let compression = self.compression_for_file(file_record)?;
            if let Some(limit) = self.max_in_memory {
                let size =
                    compression.map_or(file_record.data_fork.logical_size, |h| h.uncompressed_size);
                if size > limit {
                    return Err(HfsPlusError::OutputTooLarge { size, limit });
                }
            }
            if let Some(header) = compression {
                return self.read_compressed(file_record, &header);
            }
        }
        #[cfg(not(feature = "decmpfs"))]
        if let Some(limit) = self.max_in_memory
            && file_record.data_fork.logical_size > limit
        {
            return Err(HfsPlusError::OutputTooLarge {
                size: file_record.data_fork.logical_size,
                limit,
            });
        }

        let declared_size = file_record.data_fork.logical_size;

        let (buf, bytes_read) = self.read_fork_in_memory(
            &file_record.data_fork,
            file_record.file_id,
            extents::FORK_TYPE_DATA,
        )?;

        if bytes_read != declared_size {
            return Err(HfsPlusError::CorruptedData(format!(
                "file {label:?} declares {declared_size} bytes but only {bytes_read} \
                 could be read; its extent chain ends early"
            )));
        }

        Ok(buf)
    }

    /// Open a file for streaming Read+Seek access without loading it into memory.
    /// Returns a [`extents::ForkReader`] that translates logical file offsets
    /// to physical disk offsets, resolving overflow extents lazily from the
    /// Extents Overflow B-tree only when the eight inline descriptors do not
    /// cover the fork's `logical_size`.
    ///
    /// When the `decmpfs` feature is enabled, fails on a transparently
    /// compressed file: its data fork is empty, so a reader over the extents
    /// would report a successful read of nothing. Use [`Self::read_file`] for
    /// those.
    pub fn open_file(&mut self, path: &str) -> Result<extents::ForkReader<'_, R>> {
        let file_record = self.resolve_path_to_file(path)?;
        #[cfg(feature = "decmpfs")]
        if let Some(header) = self.compression_for_file(&file_record)? {
            return Err(HfsPlusError::CorruptedData(format!(
                "{path} is decmpfs-compressed (type {}); read_file decompresses it, \
                 streaming does not",
                header.compression_type
            )));
        }
        let block_size = self.header.block_size;
        let inline_covered =
            extent_map::ExtentMap::from_inline(&file_record.data_fork, block_size).covered_bytes();
        if inline_covered >= file_record.data_fork.logical_size {
            return Ok(extents::ForkReader::new(
                &mut self.reader,
                &file_record.data_fork,
                block_size,
            ));
        }
        let extents_btree = load_extents_btree(
            &mut self.reader,
            &self.header.extents_file,
            block_size,
            &mut self.extents_btree_header,
        )?;
        extents::ForkReader::with_overflow_extents(
            &mut self.reader,
            &file_record.data_fork,
            block_size,
            extents_btree,
            file_record.file_id,
            extents::FORK_TYPE_DATA,
        )
    }

    /// Stream a file to a writer
    ///
    /// Transparently compressed files are decompressed in memory and written
    /// whole, so for those the in-memory limit applies; see
    /// [`Self::set_max_in_memory`].
    pub fn read_file_to<W: Write>(&mut self, path: &str, writer: W) -> Result<u64> {
        let file_record = self.resolve_path_to_file(path)?;
        self.read_record_to(&file_record, writer)
    }

    /// [`Self::read_file_to`] for the file with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it. No path is involved, so this reads any
    /// listed file, whatever its name.
    pub fn read_file_to_by_id<W: Write>(&mut self, cnid: u32, writer: W) -> Result<u64> {
        let record = self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::lookup_by_id(reader, header, catalog_btree, cnid)
        })?;
        let catalog::CatalogRecord::File(file_record) = record else {
            return Err(HfsPlusError::NotADirectory(format!("CNID {cnid}")));
        };
        self.read_record_to(&file_record, writer)
    }

    fn read_record_to<W: Write>(
        &mut self,
        file_record: &catalog::CatalogFile,
        mut writer: W,
    ) -> Result<u64> {
        #[cfg(feature = "decmpfs")]
        if let Some(header) = self.compression_for_file(file_record)? {
            let data = self.read_compressed(file_record, &header)?;
            writer.write_all(&data)?;
            return Ok(data.len() as u64);
        }

        let block_size = self.header.block_size;
        let extents_file = &self.header.extents_file;
        let extents_btree_slot = &mut self.extents_btree_header;
        extents::read_fork_with(
            &mut self.reader,
            block_size,
            &file_record.data_fork,
            file_record.file_id,
            None,
            &mut writer,
            |reader, start| match load_extents_btree(
                reader,
                extents_file,
                block_size,
                extents_btree_slot,
            )? {
                Some(btree) => extents::lookup_overflow_extents(
                    reader,
                    btree,
                    file_record.file_id,
                    extents::FORK_TYPE_DATA,
                    start,
                ),
                None => Ok(Vec::new()),
            },
        )
    }

    /// Get metadata for a file or directory
    pub fn stat(&mut self, path: &str) -> Result<FileStat> {
        let (record, _name) = self.resolve_path_to_record(path)?;
        self.stat_record(record)
    }

    /// [`Self::stat`] for the entry with catalog node ID `cnid`, as
    /// [`DirEntry::cnid`] reports it.
    pub fn stat_by_id(&mut self, cnid: u32) -> Result<FileStat> {
        let record = self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::lookup_by_id(reader, header, catalog_btree, cnid)
        })?;
        self.stat_record(record)
    }

    fn stat_record(&mut self, record: catalog::CatalogRecord) -> Result<FileStat> {
        match record {
            catalog::CatalogRecord::File(f) => {
                // A compressed file's data fork is empty; the real length is
                // in the decmpfs header.
                #[cfg(feature = "decmpfs")]
                let compression = self.compression_for_file(&f)?;
                #[cfg(feature = "decmpfs")]
                let size = compression.map_or(f.data_fork.logical_size, |h| h.uncompressed_size);
                #[cfg(not(feature = "decmpfs"))]
                let size = f.data_fork.logical_size;
                Ok(FileStat {
                    cnid: f.file_id,
                    // Same mode test as list_directory: a symlink is a file
                    // record whose mode says S_IFLNK.
                    kind: if is_symlink_mode(f.permissions.file_mode) {
                        EntryKind::Symlink
                    } else {
                        EntryKind::File
                    },
                    size,
                    create_date: f.create_date,
                    modify_date: f.content_mod_date,
                    permissions: HfsPermissions {
                        owner_id: f.permissions.owner_id,
                        group_id: f.permissions.group_id,
                        mode: f.permissions.file_mode,
                    },
                    flags: f.flags,
                    data_fork_extents: f
                        .data_fork
                        .extents
                        .iter()
                        .filter(|e| e.block_count > 0)
                        .count() as u32,
                    resource_fork_size: f.resource_fork.logical_size,
                    #[cfg(feature = "decmpfs")]
                    compression,
                })
            }
            catalog::CatalogRecord::Folder(f) => Ok(FileStat {
                cnid: f.folder_id,
                kind: EntryKind::Directory,
                size: 0,
                create_date: f.create_date,
                modify_date: f.content_mod_date,
                permissions: HfsPermissions {
                    owner_id: f.permissions.owner_id,
                    group_id: f.permissions.group_id,
                    mode: f.permissions.file_mode,
                },
                flags: f.flags,
                data_fork_extents: 0,
                resource_fork_size: 0,
                #[cfg(feature = "decmpfs")]
                compression: None,
            }),
            _ => Err(HfsPlusError::CorruptedData(
                "unexpected thread record".into(),
            )),
        }
    }

    /// Walk every entry under the root, depth first: each folder's entries in
    /// catalog order, each subfolder's contents straight after the subfolder.
    /// Entries keep raw UTF-16 path components; see [`WalkEntry::path_str`]
    /// for strict string paths.
    ///
    /// Fails with [`HfsPlusError::CorruptedData`] on a folder that appears
    /// twice in the tree (a cycle), nests deeper than [`MAX_WALK_DEPTH`],
    /// exceeds [`MAX_WALK_PATH_BYTES`] of cumulative path data, or holds two
    /// entries sharing a path component such as `a/b` and `a:b` (both `a:b`).
    pub fn walk(&mut self) -> Result<Vec<WalkEntry>> {
        self.walk_with_max_path_bytes(MAX_WALK_PATH_BYTES)
    }

    pub(crate) fn walk_with_max_path_bytes(
        &mut self,
        max_path_bytes: usize,
    ) -> Result<Vec<WalkEntry>> {
        let mut entries = Vec::new();
        let mut visited = HashSet::from([catalog::CNID_ROOT_FOLDER]);
        let mut total_path_bytes: usize = 0;
        // One frame per open folder: its remaining entries, its components,
        // and the UTF-16 byte length of those components.
        // Iterating instead of recursing keeps a deep tree off the call stack.
        let mut stack = vec![(
            self.list_folder(catalog::CNID_ROOT_FOLDER)?.into_iter(),
            Vec::<Vec<u16>>::new(),
            0usize,
        )];

        while let Some((pending, parent_components, parent_bytes)) = stack.last_mut() {
            let Some(entry) = pending.next() else {
                stack.pop();
                continue;
            };
            let entry_bytes = entry
                .name
                .len()
                .checked_mul(2)
                .and_then(|n| parent_bytes.checked_add(n));
            total_path_bytes = entry_bytes
                .and_then(|n| total_path_bytes.checked_add(n))
                .filter(|&n| n <= max_path_bytes)
                .ok_or_else(|| {
                    HfsPlusError::CorruptedData(format!(
                        "walk path data exceeds the {max_path_bytes}-byte limit"
                    ))
                })?;
            let mut components = Vec::with_capacity(parent_components.len() + 1);
            components.extend_from_slice(parent_components);
            components.push(entry.name.clone());
            let folder = (entry.kind == EntryKind::Directory).then_some(entry.cnid);

            let Some(cnid) = folder else {
                entries.push(WalkEntry { components, entry });
                continue;
            };
            if !visited.insert(cnid) {
                return Err(HfsPlusError::CorruptedData(format!(
                    "folder {cnid} also appears higher in the tree"
                )));
            }
            if stack.len() >= MAX_WALK_DEPTH {
                return Err(HfsPlusError::CorruptedData(format!(
                    "folder {cnid} nests deeper than {MAX_WALK_DEPTH} folders"
                )));
            }
            entries.push(WalkEntry {
                components: components.clone(),
                entry,
            });
            let children = self.list_folder(cnid)?;
            stack.push((children.into_iter(), components, entry_bytes.unwrap_or(0)));
        }

        Ok(entries)
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        match self.resolve_path_to_record(path) {
            Ok(_) => Ok(true),
            Err(HfsPlusError::FileNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    // --- Internal helpers ---

    fn resolve_path_to_cnid(&mut self, path: &str) -> Result<u32> {
        let (record, _name) = self.resolve_path_to_record(path)?;
        match record {
            catalog::CatalogRecord::Folder(f) => Ok(f.folder_id),
            catalog::CatalogRecord::File(f) => Ok(f.file_id),
            _ => Err(HfsPlusError::CorruptedData(
                "unexpected thread record".into(),
            )),
        }
    }

    fn resolve_path_to_file(&mut self, path: &str) -> Result<catalog::CatalogFile> {
        let (record, _name) = self.resolve_path_to_record(path)?;
        match record {
            catalog::CatalogRecord::File(f) => Ok(f),
            catalog::CatalogRecord::Folder(_) => Err(HfsPlusError::NotADirectory(path.to_string())),
            _ => Err(HfsPlusError::CorruptedData(
                "unexpected thread record".into(),
            )),
        }
    }

    fn resolve_path_to_record(&mut self, path: &str) -> Result<(catalog::CatalogRecord, String)> {
        self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::resolve_path(reader, header, catalog_btree, path)
        })
    }

    /// A folder's entries by CNID, with sizes resolved as `list_directory`
    /// reports them.
    fn list_folder(&mut self, cnid: u32) -> Result<Vec<DirEntry>> {
        let records = self.with_catalog_btree(|reader, header, catalog_btree| {
            catalog::list_directory_records(reader, header, catalog_btree, cnid)
        })?;
        let mut entries = Vec::with_capacity(records.len());
        #[cfg(feature = "decmpfs")]
        let mut owner_flags = Vec::with_capacity(records.len());
        for catalog::DirRecord { name, record } in records {
            match record {
                catalog::CatalogRecord::Folder(f) => {
                    entries.push(DirEntry {
                        name,
                        cnid: f.folder_id,
                        kind: EntryKind::Directory,
                        size: 0,
                        create_date: f.create_date,
                        modify_date: f.content_mod_date,
                    });
                    #[cfg(feature = "decmpfs")]
                    owner_flags.push(0);
                }
                catalog::CatalogRecord::File(f) => {
                    let is_symlink = is_symlink_mode(f.permissions.file_mode);
                    let kind = if is_symlink {
                        EntryKind::Symlink
                    } else {
                        EntryKind::File
                    };
                    #[cfg(feature = "decmpfs")]
                    owner_flags.push(if is_symlink {
                        0
                    } else {
                        f.permissions.owner_flags
                    });
                    entries.push(DirEntry {
                        name,
                        cnid: f.file_id,
                        kind,
                        size: f.data_fork.logical_size,
                        create_date: f.create_date,
                        modify_date: f.content_mod_date,
                    });
                }
                catalog::CatalogRecord::FolderThread(_) | catalog::CatalogRecord::FileThread(_) => {
                }
            }
        }
        self.check_unique_paths(cnid, &entries)?;
        #[cfg(feature = "decmpfs")]
        self.resolve_entry_sizes(&mut entries, &owner_flags)?;
        Ok(entries)
    }

    /// Fail when two entries of folder `cnid` would have the same path
    /// component: `a/b` and `a:b` both present as `a:b`, and on a
    /// case-insensitive volume the components compare as the volume does.
    /// A path, or anything keyed by one, would then reach only one of them.
    ///
    /// PROVISIONAL(anomaly-channel): fail now; once there is somewhere to
    /// report to, report the clash and disambiguate the paths instead. Blast
    /// radius is this folder's entries; `catalog::list_directory_records`
    /// and `catalog::lookup_catalog` still reach each by its stored name.
    fn check_unique_paths(&self, cnid: u32, entries: &[DirEntry]) -> Result<()> {
        let case_sensitive = catalog::is_case_sensitive(&self.header, &self.catalog_btree_header);
        let mut seen = HashSet::new();
        for entry in entries {
            let units = match String::from_utf16(&entry.name) {
                Ok(s) => unicode::string_to_utf16(&catalog::name_to_path_component(&s)),
                Err(_) => entry.name.clone(),
            };
            let key = if case_sensitive {
                units
            } else {
                unicode::fold_key(&units)
            };
            if !seen.insert(key) {
                return Err(HfsPlusError::CorruptedData(format!(
                    "folder {cnid} holds more than one entry with the path component {:04X?}",
                    entry.name
                )));
            }
        }
        Ok(())
    }
}
