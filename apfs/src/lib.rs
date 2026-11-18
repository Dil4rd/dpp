// Not public: its comparator contract fails silently when broken, so callers
// are served by the readers below instead. See the module docs.
pub(crate) mod btree;
pub mod catalog;
pub mod error;
pub mod extents;
pub mod fletcher;
pub mod object;
pub mod omap;
pub mod superblock;

pub use error::{ApfsError, Result};

/// Failure while decoding a transparently compressed file.
pub use cmpfs::CmpfsError as CompressionError;
/// `com.apple.decmpfs` header of a transparently compressed file.
pub use cmpfs::Header as CompressionHeader;
/// Where a compressed file's payload lives.
pub use cmpfs::Storage as CompressionStorage;
/// Whether an extended attribute is user data or compression machinery.
pub use cmpfs::XattrKind;

use std::collections::HashSet;
use std::io::{Read, Seek, Write};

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
    pub name: String,
    pub oid: u64,
    pub kind: EntryKind,
    pub size: u64,
    pub create_time: i64,
    pub modify_time: i64,
}

/// Detailed file/directory metadata
#[derive(Debug, Clone)]
pub struct FileStat {
    pub oid: u64,
    pub kind: EntryKind,
    pub size: u64,
    pub create_time: i64,
    pub modify_time: i64,
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
    pub nlink: u32,
    /// Present when the file is transparently compressed. `size` above is then
    /// the decompressed size, which the inode does not record.
    ///
    /// Also the signal that the file's compression is already resolved: the
    /// attributes listed as [`XattrKind::Compression`] must not be replicated
    /// onto an extracted copy.
    pub compression: Option<CompressionHeader>,
}

/// An extended attribute name, classified so a caller replicating metadata can
/// skip compression machinery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XattrEntry {
    /// Attribute name.
    pub name: String,
    /// Whether this is user data or transparent-compression machinery.
    pub kind: XattrKind,
}

/// Entry from walk() — includes full path
#[derive(Debug, Clone)]
pub struct WalkEntry {
    pub path: String,
    pub entry: DirEntry,
}

/// Volume information
#[derive(Debug, Clone)]
pub struct VolumeInfo {
    pub name: String,
    pub block_size: u32,
    pub num_files: u64,
    pub num_directories: u64,
    pub num_symlinks: u64,
}

/// Pair each attribute name with its kind.
///
/// The file counts as compressed when the header attribute is present, which is
/// the same condition `read_file` decompresses on. Deriving it from the listing
/// keeps the two in step: if `read_file` treated the resource fork as a
/// payload, this reports it as machinery.
fn classify(names: Vec<String>) -> Vec<XattrEntry> {
    let compressed = names.iter().any(|name| name == cmpfs::XATTR_NAME);
    names
        .into_iter()
        .map(|name| XattrEntry {
            kind: cmpfs::classify_xattr(&name, compressed),
            name,
        })
        .collect()
}

/// High-level read-only APFS volume reader
pub struct ApfsVolume<R: Read + Seek> {
    reader: R,
    block_size: u32,
    vol_omap_root_block: u64,
    catalog_root_block: u64,
    info: VolumeInfo,
    /// Largest file [`Self::read_file`] will buffer in memory, and largest
    /// extended attribute any read loads; `None` is unbounded.
    max_in_memory: Option<u64>,
}

/// The in-memory limit a volume starts with: the largest file
/// [`ApfsVolume::read_file`] buffers, and the largest extended attribute any
/// read loads. Generous for real files, but a bound against one (a decmpfs bomb,
/// say) that declares a huge size. Change it with
/// [`ApfsVolume::set_max_in_memory`].
pub const DEFAULT_MAX_IN_MEMORY: u64 = 4 << 30; // 4 GiB

/// Deepest directory nesting [`ApfsVolume::walk`] descends into. Real volumes
/// are far shallower; the bound keeps a crafted chain of directories from
/// recursing deep enough to overflow the stack.
pub const MAX_WALK_DEPTH: usize = 1024;

/// Check a data-stream xattr's declared size before any of it is read.
///
/// The size comes from the xattr record, so a crafted value could ask for a
/// stream far larger than anything backing it: holes between extents read as
/// zeros, so one small extent near a huge logical address would materialise
/// the whole gap in memory. Real attributes are never sparse, so the size must
/// fit in the extents that back it, and within `limit` when one is set.
fn check_xattr_stream_size(
    size: u64,
    extents: &[catalog::FileExtentRecord],
    limit: Option<u64>,
) -> Result<()> {
    let allocated = extents.iter().fold(0u64, |sum, record| {
        sum.saturating_add(record.value.length())
    });
    if size > allocated {
        return Err(ApfsError::CorruptedData(format!(
            "xattr data stream declares {size} bytes but its extents hold {allocated}"
        )));
    }
    if let Some(limit) = limit
        && size > limit
    {
        return Err(ApfsError::OutputTooLarge { size, limit });
    }
    Ok(())
}

/// Read a data-stream xattr of `size` bytes from `extents`, after checking the
/// size with [`check_xattr_stream_size`].
fn read_xattr_stream<R: Read + Seek>(
    reader: &mut R,
    block_size: u32,
    extents: &[catalog::FileExtentRecord],
    size: u64,
    limit: Option<u64>,
) -> Result<Vec<u8>> {
    check_xattr_stream_size(size, extents, limit)?;
    // `size` is now bounded, but still only a hint: cap the up-front
    // reservation and let the vec grow to what read_file_data actually streams
    // from the extents.
    let cap = usize::try_from(size).unwrap_or(0).min(1 << 20);
    let mut data = Vec::with_capacity(cap);
    extents::read_file_data(reader, block_size, extents, size, &mut data)?;
    Ok(data)
}

/// A writer that refuses to pass more than `limit` bytes in total.
///
/// A refused write records the total it would have reached in `refused`, so a
/// caller can tell the refusal apart from any other write error.
struct LimitedWriter<'a, W: Write> {
    inner: &'a mut W,
    limit: u64,
    written: u64,
    refused: Option<u64>,
}

impl<W: Write> Write for LimitedWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let total = self.written.saturating_add(buf.len() as u64);
        if total > self.limit {
            self.refused = Some(total);
            return Err(std::io::Error::other("in-memory limit exceeded"));
        }
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Depth-first walk from `root`, listing each directory through `list`.
///
/// A directory reached twice is refused: a valid volume has no directory hard
/// links, so a repeat is a cycle (an entry naming its own ancestor) or a shared
/// subtree that would be listed once per path to it.
fn walk_tree<F>(root: u64, mut list: F) -> Result<Vec<WalkEntry>>
where
    F: FnMut(u64) -> Result<Vec<DirEntry>>,
{
    let mut entries = Vec::new();
    let mut visited = HashSet::from([root]);
    walk_level(root, "", 0, &mut list, &mut visited, &mut entries)?;
    Ok(entries)
}

fn walk_level<F>(
    parent_oid: u64,
    parent_path: &str,
    depth: usize,
    list: &mut F,
    visited: &mut HashSet<u64>,
    entries: &mut Vec<WalkEntry>,
) -> Result<()>
where
    F: FnMut(u64) -> Result<Vec<DirEntry>>,
{
    if depth >= MAX_WALK_DEPTH {
        return Err(ApfsError::CorruptedData(format!(
            "directory nesting under {parent_path} exceeds {MAX_WALK_DEPTH} levels"
        )));
    }
    for entry in list(parent_oid)? {
        let full_path = if parent_path.is_empty() {
            format!("/{}", entry.name)
        } else {
            format!("{}/{}", parent_path, entry.name)
        };

        let is_dir = entry.kind == EntryKind::Directory;
        let oid = entry.oid;
        if is_dir && !visited.insert(oid) {
            return Err(ApfsError::CorruptedData(format!(
                "directory {oid} at {full_path} is reachable from more than one parent"
            )));
        }

        entries.push(WalkEntry {
            path: full_path.clone(),
            entry,
        });

        if is_dir {
            walk_level(oid, &full_path, depth + 1, list, visited, entries)?;
        }
    }
    Ok(())
}

impl<R: Read + Seek> ApfsVolume<R> {
    /// Open an APFS container and mount the first volume.
    ///
    /// 1. Read block 0 → parse NX superblock, validate NXSB magic + Fletcher-64
    /// 2. Scan checkpoint descriptor area for latest valid NX superblock
    /// 3. Read container OMAP at omap_oid physical block
    /// 4. Find first non-zero OID in fs_oids array
    /// 5. Resolve volume OID → physical block via container OMAP
    /// 6. Parse volume superblock (APSB magic)
    /// 7. Read volume OMAP at vol.omap_oid physical block
    /// 8. Resolve vol.root_tree_oid → physical block via volume OMAP → catalog B-tree root
    /// 9. Store all state
    pub fn open(mut reader: R) -> Result<Self> {
        // Step 1-2: Read and validate container superblock
        let nxsb = superblock::read_nxsb(&mut reader)?;
        let nxsb = superblock::find_latest_nxsb(&mut reader, &nxsb)?;
        let block_size = nxsb.block_size;

        // Step 3: Read container OMAP
        let container_omap_root =
            omap::read_omap_tree_root(&mut reader, nxsb.omap_oid, block_size)?;

        // Step 4: Find first non-zero volume OID
        let vol_oid = nxsb
            .fs_oids
            .iter()
            .find(|&&o| o != 0)
            .copied()
            .ok_or(ApfsError::NoVolume)?;

        // Step 5: Resolve volume OID via container OMAP
        let vol_block = omap::omap_lookup(&mut reader, container_omap_root, block_size, vol_oid)?;

        // Step 6: Parse volume superblock
        let (_, vol_data) = object::read_object(&mut reader, vol_block, block_size)?;
        let vol_sb = superblock::ApfsSuperblock::parse(&vol_data)?;

        // Step 7: Read volume OMAP
        let vol_omap_root_block =
            omap::read_omap_tree_root(&mut reader, vol_sb.omap_oid, block_size)?;

        // Step 8: Resolve catalog root tree OID via volume OMAP
        let catalog_root_block = omap::omap_lookup(
            &mut reader,
            vol_omap_root_block,
            block_size,
            vol_sb.root_tree_oid,
        )?;

        // Step 9: Store state
        let info = VolumeInfo {
            name: vol_sb.volume_name.clone(),
            block_size,
            num_files: vol_sb.num_files,
            num_directories: vol_sb.num_directories,
            num_symlinks: vol_sb.num_symlinks,
        };

        Ok(ApfsVolume {
            reader,
            block_size,
            vol_omap_root_block,
            catalog_root_block,
            info,
            max_in_memory: Some(DEFAULT_MAX_IN_MEMORY),
        })
    }

    /// Set the largest file [`Self::read_file`] will buffer in memory, and the
    /// largest extended attribute any read loads. A volume starts at
    /// [`DEFAULT_MAX_IN_MEMORY`]; `None` removes the bound.
    pub fn set_max_in_memory(&mut self, max: Option<u64>) {
        self.max_in_memory = max;
    }

    /// Get volume metadata
    pub fn volume_info(&self) -> &VolumeInfo {
        &self.info
    }

    /// List entries in a directory by path
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let (oid, _inode) = if path == "/" || path.is_empty() {
            // Root directory has a well-known OID
            (catalog::ROOT_DIR_PARENT, catalog::ROOT_DIR_RECORD)
        } else {
            let (oid, inode) = catalog::resolve_path(
                &mut self.reader,
                self.catalog_root_block,
                self.vol_omap_root_block,
                self.block_size,
                path,
            )?;
            if inode.kind() != catalog::INODE_DIR_TYPE {
                return Err(ApfsError::NotADirectory(path.to_string()));
            }
            (oid, oid)
        };

        let parent = if path == "/" || path.is_empty() {
            catalog::ROOT_DIR_RECORD
        } else {
            oid
        };

        let mut entries = catalog::list_directory(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            parent,
        )?;
        self.resolve_entry_sizes(&mut entries)?;
        Ok(entries)
    }

    /// Make listed sizes agree with `stat`. A compressed file's inode records
    /// no size of its own — the real length is in the decmpfs header — and a
    /// symlink inode reports 0 where `stat` reports the target length.
    fn resolve_entry_sizes(&mut self, entries: &mut [DirEntry]) -> Result<()> {
        for entry in entries.iter_mut() {
            match entry.kind {
                EntryKind::File => {
                    if let Some(header) = self.compression(entry.oid)? {
                        entry.size = header.uncompressed_size;
                    }
                }
                EntryKind::Symlink => {
                    if let Some(target) = self.symlink_target(entry.oid)? {
                        entry.size = target.len() as u64;
                    }
                }
                EntryKind::Directory => {}
            }
        }
        Ok(())
    }

    /// Read an entire file into memory.
    ///
    /// A file whose resolved size (decompressed, for a compressed file) exceeds
    /// the in-memory limit — [`DEFAULT_MAX_IN_MEMORY`] unless changed with
    /// [`Self::set_max_in_memory`] — is rejected with
    /// [`ApfsError::OutputTooLarge`] before its contents are read. Resolving
    /// the size reads the file's decmpfs attribute, which the same limit
    /// bounds. The streaming readers do not limit file contents.
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let (oid, inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;
        let mut buf = Vec::new();
        self.read_inode(oid, &inode, &mut buf, self.max_in_memory)?;
        Ok(buf)
    }

    /// Symlink targets on APFS are stored in a "com.apple.fs.symlink"
    /// extended attribute (NUL-terminated), not as file data. Returns the
    /// target bytes for symlink inodes, or None when no xattr is present.
    fn symlink_target(&mut self, oid: u64) -> Result<Option<Vec<u8>>> {
        let Some(xattr) = catalog::lookup_xattr(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            oid,
            catalog::SYMLINK_XATTR_NAME,
        )?
        else {
            return Ok(None);
        };
        let end = xattr.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        Ok(Some(xattr[..end].to_vec()))
    }

    /// Read an extended attribute, or `None` when the inode has no attribute
    /// of that name.
    ///
    /// Resolves both storage forms: values held in the catalog record and
    /// values held in a data stream, which is how resource forks are stored.
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let (oid, _inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;
        self.read_xattr(oid, name)
    }

    /// Every extended attribute on a file or directory, classified.
    ///
    /// Nothing is filtered out: a caller inspecting the volume sees what the
    /// volume holds. [`XattrKind::Compression`] marks the attributes macOS
    /// hides, which [`Self::read_file`] has already resolved and which must
    /// not be copied onto an extracted file.
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<XattrEntry>> {
        let (oid, _inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;
        let names = catalog::list_xattr_names(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            oid,
        )?;
        Ok(classify(names))
    }

    fn read_xattr(&mut self, oid: u64, name: &str) -> Result<Option<Vec<u8>>> {
        let value = catalog::lookup_xattr_value(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            oid,
            name,
        )?;

        match value {
            None => Ok(None),
            Some(catalog::XattrValue::Embedded(data)) => Ok(Some(data)),
            Some(catalog::XattrValue::DataStream { obj_id, size }) => {
                let extents = catalog::lookup_extents(
                    &mut self.reader,
                    self.catalog_root_block,
                    self.vol_omap_root_block,
                    self.block_size,
                    obj_id,
                )?;
                read_xattr_stream(
                    &mut self.reader,
                    self.block_size,
                    &extents,
                    size,
                    self.max_in_memory,
                )
                .map(Some)
            }
        }
    }

    /// The `com.apple.decmpfs` header of a transparently compressed inode, or
    /// `None` when the file stores its bytes in the data fork as usual.
    fn compression(&mut self, oid: u64) -> Result<Option<CompressionHeader>> {
        Ok(self.compression_attr(oid)?.map(|(_, header)| header))
    }

    /// The raw `com.apple.decmpfs` attribute and its parsed header, so a read
    /// can size the file and decompress it from one attribute read.
    fn compression_attr(&mut self, oid: u64) -> Result<Option<(Vec<u8>, CompressionHeader)>> {
        let Some(attr) = self.read_xattr(oid, cmpfs::XATTR_NAME)? else {
            return Ok(None);
        };
        let header = CompressionHeader::parse(&attr)?;
        Ok(Some((attr, header)))
    }

    /// Decompress a transparently compressed file.
    ///
    /// Whole-file, unlike the extent path: compression blocks are addressed
    /// relative to the decompressed output, so nothing can be emitted before
    /// the block covering it has been decoded.
    fn read_compressed(
        &mut self,
        oid: u64,
        attr: &[u8],
        header: &CompressionHeader,
    ) -> Result<Vec<u8>> {
        let resource_fork = match header.storage() {
            CompressionStorage::ResourceFork => Some(
                self.read_xattr(oid, cmpfs::RESOURCE_FORK_XATTR_NAME)?
                    .ok_or_else(|| {
                        ApfsError::CorruptedData(format!(
                            "inode {oid} is compressed into its resource fork, but has none"
                        ))
                    })?,
            ),
            _ => None,
        };

        Ok(cmpfs::decompress(attr, resource_fork.as_deref())?)
    }

    /// Stream a file to a writer
    ///
    /// Transparently compressed files are decompressed; see [`Self::stat`] to
    /// detect one first.
    pub fn read_file_to<W: Write>(&mut self, path: &str, writer: &mut W) -> Result<u64> {
        let (oid, inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;
        self.read_inode(oid, &inode, writer, None)
    }

    /// Write a resolved inode's contents to `writer`.
    ///
    /// The size is worked out once, from the decmpfs header, the symlink
    /// target or the inode, and with a `limit` is checked before the contents
    /// are read. The bytes actually written are held to the same limit, so a
    /// read producing more than the size it claimed cannot slip past it.
    fn read_inode<W: Write>(
        &mut self,
        oid: u64,
        inode: &catalog::InodeVal,
        writer: &mut W,
        limit: Option<u64>,
    ) -> Result<u64> {
        let is_symlink = inode.kind() == catalog::INODE_SYMLINK_TYPE;
        let compressed = if is_symlink {
            None
        } else {
            self.compression_attr(oid)?
        };
        // Symlink inodes carry no extents; the target lives in an xattr.
        // Images that store it as file data fall through to the extent read.
        let target = if is_symlink {
            self.symlink_target(oid)?
        } else {
            None
        };

        let size = match (&compressed, &target) {
            (Some((_, header)), _) => header.uncompressed_size,
            (None, Some(target)) => target.len() as u64,
            (None, None) => inode.size(),
        };
        if let Some(limit) = limit
            && size > limit
        {
            return Err(ApfsError::OutputTooLarge { size, limit });
        }

        let mut out = LimitedWriter {
            inner: writer,
            limit: limit.unwrap_or(u64::MAX),
            written: 0,
            refused: None,
        };
        let result = if let Some((attr, header)) = compressed {
            self.read_compressed(oid, &attr, &header)
                .and_then(|data| Ok(out.write_all(&data)?))
        } else if let Some(target) = target {
            out.write_all(&target).map_err(ApfsError::from)
        } else {
            // File extents are keyed by private_id, not the inode OID
            catalog::lookup_extents(
                &mut self.reader,
                self.catalog_root_block,
                self.vol_omap_root_block,
                self.block_size,
                inode.private_id,
            )
            .and_then(|file_extents| {
                extents::read_file_data(
                    &mut self.reader,
                    self.block_size,
                    &file_extents,
                    inode.size(),
                    &mut out,
                )
                .map(|_| ())
            })
        };
        match (result, out.refused) {
            (Ok(()), _) => Ok(out.written),
            (Err(_), Some(size)) => Err(ApfsError::OutputTooLarge {
                size,
                limit: out.limit,
            }),
            (Err(e), None) => Err(e),
        }
    }

    /// Open a file for streaming Read+Seek access
    ///
    /// Fails on a transparently compressed file: its data fork is empty, so a
    /// reader over the extents would report a successful read of nothing. Use
    /// [`Self::read_file`] for those.
    pub fn open_file(&mut self, path: &str) -> Result<extents::ApfsForkReader<'_, R>> {
        let (oid, _) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;
        if let Some(header) = self.compression(oid)? {
            return Err(ApfsError::Unsupported(format!(
                "{path} is decmpfs-compressed (type {}); read_file decompresses it, \
                 streaming does not",
                header.compression_type
            )));
        }

        let (_oid, inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;

        // File extents are keyed by private_id, not the inode OID
        let file_extents = catalog::lookup_extents(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            inode.private_id,
        )?;

        Ok(extents::ApfsForkReader::new(
            &mut self.reader,
            self.block_size,
            file_extents,
            inode.size(),
        ))
    }

    /// Get metadata for a file or directory
    pub fn stat(&mut self, path: &str) -> Result<FileStat> {
        let (oid, inode) = catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        )?;

        // Symlink inodes report size 0; use the xattr target length instead.
        let mut compression = None;
        let size = if inode.kind() == catalog::INODE_SYMLINK_TYPE {
            self.symlink_target(oid)?
                .map_or(inode.size(), |t| t.len() as u64)
        } else {
            // A compressed inode records no size of its own — the data fork is
            // empty and the real length is in the decmpfs header.
            compression = self.compression(oid)?;
            compression.map_or_else(|| inode.size(), |h| h.uncompressed_size)
        };

        Ok(FileStat {
            oid,
            kind: match inode.kind() {
                catalog::INODE_DIR_TYPE => EntryKind::Directory,
                catalog::INODE_SYMLINK_TYPE => EntryKind::Symlink,
                _ => EntryKind::File,
            },
            size,
            create_time: inode.create_time,
            modify_time: inode.modify_time,
            uid: inode.uid,
            gid: inode.gid,
            mode: inode.mode,
            nlink: inode.nlink(),
            compression,
        })
    }

    /// Recursive walk of all entries.
    ///
    /// Fails with [`ApfsError::CorruptedData`] on a directory cycle, or nesting
    /// deeper than [`MAX_WALK_DEPTH`].
    pub fn walk(&mut self) -> Result<Vec<WalkEntry>> {
        walk_tree(catalog::ROOT_DIR_RECORD, |oid| {
            let mut dir_entries = catalog::list_directory(
                &mut self.reader,
                self.catalog_root_block,
                self.vol_omap_root_block,
                self.block_size,
                oid,
            )?;
            self.resolve_entry_sizes(&mut dir_entries)?;
            Ok(dir_entries)
        })
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        match catalog::resolve_path(
            &mut self.reader,
            self.catalog_root_block,
            self.vol_omap_root_block,
            self.block_size,
            path,
        ) {
            Ok(_) => Ok(true),
            Err(ApfsError::FileNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests;
