// Not public: its comparator contract fails silently when broken, so callers
// are served by the readers below instead. See the module docs.
pub(crate) mod btree;
pub mod catalog;
pub mod error;
pub mod extents;
pub mod fletcher;
// Sealed-volume hash verification; crate-private like `btree`, which uses it.
mod integrity;
// Sealed-volume file data hashes, verified by every sealed data read.
mod filehash;
pub mod object;
pub mod omap;
// B-tree read counters, compiled only for tests and `--cfg apfs_stats`.
#[cfg(any(test, apfs_stats))]
#[doc(hidden)]
pub mod stats;
pub mod superblock;
// Multi-level B-tree and catalog builder for unit tests.
#[cfg(test)]
mod testtree;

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
    /// The name as stored, without its terminating NUL. Not necessarily UTF-8.
    /// Use [`Self::name_str`] for strict UTF-8 decoding or [`Self::oid`] as the
    /// catalog identity.
    pub name: Vec<u8>,
    pub oid: u64,
    pub kind: EntryKind,
    pub size: u64,
    pub create_time: i64,
    pub modify_time: i64,
}

impl DirEntry {
    /// Decode the stored name strictly as UTF-8, failing loudly if it
    /// contains invalid UTF-8 bytes.
    pub fn name_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.name).map_err(|_| {
            ApfsError::CorruptedData(format!(
                "entry OID {} has a non-UTF-8 name: {:02x?}",
                self.oid, self.name
            ))
        })
    }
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

/// Entry from walk() — includes raw path components
#[derive(Debug, Clone)]
pub struct WalkEntry {
    /// Raw stored name bytes of each path component from the volume root.
    pub components: Vec<Vec<u8>>,
    pub entry: DirEntry,
}

impl WalkEntry {
    /// Format the walked path strictly as a `/`-separated UTF-8 string.
    /// Fails loudly if any component is not valid UTF-8 or contains `/`.
    pub fn path_str(&self) -> Result<String> {
        let mut out = String::new();
        for comp in &self.components {
            let s = std::str::from_utf8(comp).map_err(|_| {
                ApfsError::CorruptedData(format!(
                    "entry OID {} has a non-UTF-8 path component: {:02x?}",
                    self.entry.oid, comp
                ))
            })?;
            if s.contains('/') {
                return Err(ApfsError::CorruptedData(format!(
                    "entry OID {} has a path component containing '/': {s:?}",
                    self.entry.oid
                )));
            }
            out.push('/');
            out.push_str(s);
        }
        Ok(out)
    }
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

/// One volume of a container, as listed by [`ApfsVolume::volumes`].
///
/// Listing reads each volume's superblock only, so an entry is cheap and says
/// nothing about whether the volume's catalog is readable: open it with
/// [`ApfsVolume::open_volume`] for that.
#[derive(Debug)]
#[non_exhaustive]
pub struct VolumeEntry {
    /// Slot of the volume in the container superblock's `nx_fs_oid` array.
    /// Pass it to [`ApfsVolume::open_volume`]. Empty slots are not listed, so
    /// indices can have gaps.
    pub index: usize,
    /// Virtual object ID of the volume superblock.
    pub oid: u64,
    /// What the volume superblock says, or why it could not be read. A volume
    /// that fails its checksum, does not resolve through the container object
    /// map or does not parse is reported here rather than failing the listing.
    pub details: Result<VolumeDetails>,
}

/// Identifying fields of a volume superblock, as listed by
/// [`ApfsVolume::volumes`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VolumeDetails {
    /// Volume name. Decoded as [`VolumeInfo::name`] is.
    pub name: String,
    /// Raw `apfs_role`, as stored; compare against the `APFS_VOL_ROLE_*`
    /// constants in [`superblock`]. Kept raw so an unknown role is not
    /// coerced into a known one.
    pub role: u16,
    /// `true` unless the superblock sets `APFS_FS_UNENCRYPTED`. This reader
    /// cannot decrypt, so opening an encrypted volume fails or reads garbage
    /// once it reaches the catalog.
    pub encrypted: bool,
    /// The superblock sets `APFS_INCOMPAT_SEALED_VOLUME`: a signed system
    /// volume, whose file extents live in a separate fext tree. Its catalog
    /// is verified against the seal's hashes as it is read.
    pub sealed: bool,
    /// The volume's own UUID (`apfs_vol_uuid`).
    pub uuid: [u8; 16],
    /// Raw `apfs_volume_group_id`: shared by the System and Data volumes of
    /// one installation, and the name of that installation's folder in the
    /// Preboot volume. All zeros for a volume in no group.
    pub volume_group_id: [u8; 16],
}

/// The container-level state every volume open starts from.
struct Container {
    block_size: u32,
    omap_root: u64,
    fs_oids: Vec<u64>,
}

impl Container {
    /// Read the latest container superblock and its object map.
    fn read<R: Read + Seek>(reader: &mut R) -> Result<Self> {
        let nxsb = superblock::read_nxsb(reader)?;
        let nxsb = superblock::find_latest_nxsb(reader, &nxsb)?;
        let block_size = nxsb.block_size;
        let omap_root = omap::read_omap_tree_root(reader, nxsb.omap_oid, block_size)?;
        // At most NX_MAX_FILE_SYSTEMS slots; see the clamp in
        // `NxSuperblock::parse`.
        Ok(Container {
            block_size,
            omap_root,
            fs_oids: nxsb.fs_oids,
        })
    }

    /// The volume OID in slot `index`, or `NoVolume` for an empty or
    /// out-of-range slot.
    fn oid_at(&self, index: usize) -> Result<u64> {
        self.fs_oids
            .get(index)
            .copied()
            .filter(|&oid| oid != 0)
            .ok_or(ApfsError::NoVolume)
    }

    /// Resolve a volume OID and read its superblock, checksum verified.
    /// Returns the raw block alongside, for fields the struct does not carry.
    fn volume_superblock<R: Read + Seek>(
        &self,
        reader: &mut R,
        oid: u64,
    ) -> Result<(superblock::ApfsSuperblock, Vec<u8>)> {
        let block = omap::omap_lookup(reader, self.omap_root, self.block_size, oid)?;
        let (_, data) = object::read_object(reader, block, self.block_size)?;
        let sb = superblock::ApfsSuperblock::parse(&data)?;
        Ok((sb, data))
    }

    fn volume_details<R: Read + Seek>(&self, reader: &mut R, oid: u64) -> Result<VolumeDetails> {
        let (sb, data) = self.volume_superblock(reader, oid)?;
        Ok(VolumeDetails {
            role: superblock::volume_role(&data)?,
            encrypted: sb.fs_flags & superblock::APFS_FS_UNENCRYPTED == 0,
            sealed: sb.incompatible_features & superblock::APFS_INCOMPAT_SEALED_VOLUME != 0,
            uuid: sb.uuid,
            volume_group_id: superblock::volume_group_id(&data)?,
            name: sb.volume_name,
        })
    }
}

/// Pair each attribute name with its kind.
///
/// Only a regular file carrying `UF_COMPRESSED` alongside `com.apple.decmpfs`
/// counts as compressed — matching macOS (`bsd/kern/decmpfs.c:1071`) and
/// `read_file`. On unflagged files, directories, and special files those
/// attributes are ordinary user data.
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

/// The parts of a sealed volume an unsealed one does not have.
struct Sealed {
    /// Physical root of the fext tree, which holds the file extents in place
    /// of the catalog. Block 0 is the container superblock, so a root there
    /// is refused at open.
    fext_root: u64,
    /// What authenticates the catalog.
    seal: integrity::Seal,
}

/// The catalog of an `ApfsVolume`, borrowed field by field so `&mut
/// vol.reader` can be passed in the same call.
macro_rules! catalog_tree {
    ($vol:expr) => {
        &mut catalog::CatalogTree {
            root_block: $vol.catalog_root_block,
            omap_root: $vol.vol_omap_root_block,
            block_size: $vol.info.block_size,
            seal: $vol.sealed.as_ref().map(|sealed| &sealed.seal),
            cache: &mut $vol.node_cache,
        }
    };
}

/// High-level read-only APFS volume reader
pub struct ApfsVolume<R: Read + Seek> {
    reader: R,
    vol_omap_root_block: u64,
    catalog_root_block: u64,
    /// What a sealed volume adds; `None` on an unsealed one.
    sealed: Option<Sealed>,
    /// Whether reads are verified against the seal; see
    /// [`Self::set_verify_seal`]. Kept on the volume so the setting holds
    /// whether or not the volume is sealed, and mirrored into the seal, which
    /// the b-tree code consults.
    verify_seal: bool,
    info: VolumeInfo,
    /// Largest file [`Self::read_file`] will buffer in memory, and largest
    /// extended attribute any read loads; `None` is unbounded.
    max_in_memory: Option<u64>,
    /// Verified catalog, object map and fext tree nodes, bounded by
    /// [`Self::set_node_cache_limit`].
    node_cache: btree::NodeCache,
}

/// The in-memory limit a volume starts with: the largest file
/// [`ApfsVolume::read_file`] buffers, and the largest extended attribute any
/// read loads. Generous for real files, but a bound against one (a decmpfs bomb,
/// say) that declares a huge size. Change it with
/// [`ApfsVolume::set_max_in_memory`].
pub const DEFAULT_MAX_IN_MEMORY: u64 = 4 << 30; // 4 GiB

/// The node cache bound a volume starts with; see
/// [`ApfsVolume::set_node_cache_limit`]. About 14,000 4 KiB nodes: the
/// catalog of a volume of some tens of thousands of files, or the busy part
/// of a larger one.
pub const DEFAULT_NODE_CACHE_LIMIT: u64 = 64 << 20; // 64 MiB

/// Deepest directory nesting [`ApfsVolume::walk`] descends into. Real volumes
/// are far shallower; the bound keeps a crafted chain of directories from
/// recursing deep enough to overflow the stack.
pub const MAX_WALK_DEPTH: usize = 1024;

/// Largest `com.apple.decmpfs` extended attribute value this reader will
/// buffer. macOS caps inline `decmpfs` attributes at 3802 bytes
/// (`MAX_DECMPFS_XATTR_SIZE`); 64 KiB leaves wide headroom while stopping
/// a crafted data-stream `com.apple.decmpfs` attribute from buffering
/// gigabytes during listings or decompression.
pub const MAX_DECMPFS_XATTR_BYTES: u64 = 64 << 10;

/// Fixed `com.apple.decmpfs` header length (`magic`, `compression_type`,
/// `uncompressed_size`).
const DECMPFS_HEADER_BYTES: u64 = 16;

/// The attribute that carries an inode's effective contents or size, for a
/// lookup or listing to fetch with it: a symlink's target, or the
/// `com.apple.decmpfs` header of a regular file flagged `UF_COMPRESSED`.
/// Without `UF_COMPRESSED` macOS ignores `com.apple.decmpfs`, and directories
/// and special files are never transparently compressed.
fn inode_xattr(inode: &catalog::InodeVal) -> Option<&'static str> {
    match inode.kind() {
        catalog::INODE_SYMLINK_TYPE => Some(catalog::SYMLINK_XATTR_NAME),
        catalog::INODE_FILE_TYPE if inode.has_compressed_flag() => Some(cmpfs::XATTR_NAME),
        _ => None,
    }
}

/// A symlink target from its `com.apple.fs.symlink` value, without the
/// trailing NULs: APFS stores symlink targets in that attribute,
/// NUL-terminated, not as file data. A value held in a data stream is `Unsupported`.
fn symlink_target_of(value: Option<catalog::XattrValue>) -> Result<Option<Vec<u8>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let mut target = value.into_embedded()?;
    let end = target.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    target.truncate(end);
    Ok(Some(target))
}

/// A node cache bound in bytes, saturated to what the platform can address.
fn cache_limit(bytes: u64) -> usize {
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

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
    let read = extents::read_file_data(reader, block_size, extents, size, &mut data)?;
    if read < size {
        return Err(ApfsError::CorruptedData(format!(
            "xattr data stream declares {size} bytes but its extents yield {read}"
        )));
    }
    Ok(data)
}

/// Where an extended attribute's value was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XattrData {
    /// The catalog record itself, which a sealed volume's catalog hashes
    /// authenticate.
    Record,
    /// The data stream with this id.
    Stream(u64),
}

/// An extended attribute's value, and where it came from.
struct Xattr {
    data: Vec<u8>,
    source: XattrData,
}

/// Turn an error from a fork reader back into the `ApfsError` it carries,
/// if it carries one.
fn from_io(error: std::io::Error) -> ApfsError {
    match error.downcast::<ApfsError>() {
        Ok(error) => error,
        Err(error) => ApfsError::Io(error),
    }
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
    walk_level(root, &[], 0, &mut list, &mut visited, &mut entries)?;
    Ok(entries)
}

fn walk_level<F>(
    parent_oid: u64,
    parent_components: &[Vec<u8>],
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
            "directory nesting under OID {parent_oid} exceeds {MAX_WALK_DEPTH} levels"
        )));
    }
    for entry in list(parent_oid)? {
        let mut components = Vec::with_capacity(parent_components.len() + 1);
        components.extend_from_slice(parent_components);
        components.push(entry.name.clone());

        let is_dir = entry.kind == EntryKind::Directory;
        let oid = entry.oid;
        if is_dir && !visited.insert(oid) {
            return Err(ApfsError::CorruptedData(format!(
                "directory {oid} under OID {parent_oid} is reachable from more than one parent"
            )));
        }

        if is_dir {
            entries.push(WalkEntry {
                components: components.clone(),
                entry,
            });
            walk_level(oid, &components, depth + 1, list, visited, entries)?;
        } else {
            entries.push(WalkEntry { components, entry });
        }
    }
    Ok(())
}

impl<R: Read + Seek> ApfsVolume<R> {
    /// Open an APFS container and mount the first volume.
    ///
    /// The first volume is the first non-empty slot that
    /// [`Self::volumes`] would list; this is
    /// [`Self::open_volume`] with that slot's index. Fails with
    /// [`ApfsError::NoVolume`] when every slot is empty.
    pub fn open(mut reader: R) -> Result<Self> {
        let container = Container::read(&mut reader)?;
        let index = container
            .fs_oids
            .iter()
            .position(|&oid| oid != 0)
            .ok_or(ApfsError::NoVolume)?;
        Self::mount(reader, &container, index)
    }

    /// List the volumes in an APFS container.
    ///
    /// Each non-empty slot of the container superblock's volume array becomes
    /// one [`VolumeEntry`], in slot order. Only the container superblock and
    /// object map must be readable for the call to succeed: a volume whose
    /// superblock is damaged is listed with the error in
    /// [`VolumeEntry::details`], so it cannot hide the volumes after it.
    ///
    /// Takes the reader by reference so the same reader can then be passed to
    /// [`Self::open_volume`] (as `&mut reader`, or by value).
    ///
    /// ```no_run
    /// use apfs::ApfsVolume;
    /// use std::fs::File;
    /// use std::io::BufReader;
    ///
    /// let mut reader = BufReader::new(File::open("container.raw")?);
    /// for entry in ApfsVolume::volumes(&mut reader)? {
    ///     let Ok(details) = &entry.details else { continue };
    ///     if details.encrypted {
    ///         continue;
    ///     }
    ///     let mut vol = ApfsVolume::open_volume(&mut reader, entry.index)?;
    ///     if vol.exists("/.VolumeIcon.icns")? {
    ///         let icon = vol.read_file("/.VolumeIcon.icns")?;
    ///         println!("{}: {} byte icon", details.name, icon.len());
    ///     }
    /// }
    /// # Ok::<(), apfs::ApfsError>(())
    /// ```
    pub fn volumes(reader: &mut R) -> Result<Vec<VolumeEntry>> {
        let container = Container::read(reader)?;
        let entries = container
            .fs_oids
            .iter()
            .enumerate()
            .filter(|&(_, &oid)| oid != 0)
            .map(|(index, &oid)| VolumeEntry {
                index,
                oid,
                details: container.volume_details(reader, oid),
            })
            .collect();
        Ok(entries)
    }

    /// Open an APFS container and mount the volume in slot `index`, as listed
    /// by [`Self::volumes`].
    ///
    /// The result behaves exactly as one from [`Self::open`]: the volume
    /// superblock's checksum is verified, compressed files are decompressed and
    /// the in-memory limit starts at [`DEFAULT_MAX_IN_MEMORY`]. Fails with
    /// [`ApfsError::NoVolume`] when the slot is empty or past the end.
    pub fn open_volume(mut reader: R, index: usize) -> Result<Self> {
        let container = Container::read(&mut reader)?;
        Self::mount(reader, &container, index)
    }

    /// The one volume open sequence, shared by [`Self::open`] and
    /// [`Self::open_volume`].
    ///
    /// 1. Take the volume OID from slot `index` of the container's `fs_oids`
    /// 2. Resolve it through the container OMAP, read the volume superblock
    ///    with its Fletcher-64 checksum verified, and parse it (APSB magic)
    /// 3. Read the volume OMAP at vol.omap_oid
    /// 4. Resolve vol.root_tree_oid through the volume OMAP → catalog root
    /// 5. On a sealed volume, read the integrity metadata for the hash that
    ///    authenticates the catalog root
    fn mount(mut reader: R, container: &Container, index: usize) -> Result<Self> {
        let block_size = container.block_size;
        let vol_oid = container.oid_at(index)?;
        let (vol_sb, vol_data) = container.volume_superblock(&mut reader, vol_oid)?;

        // The catalog is resolved through the volume OMAP below, which is only
        // right for a virtual tree; linux-apfs-rw reads it the same way
        // (`apfs_read_node(..., APFS_OBJ_VIRTUAL, ...)`).
        if vol_sb.root_tree_type & object::OBJ_STORAGE_TYPE_MASK != object::OBJ_VIRTUAL {
            return Err(ApfsError::Unsupported(format!(
                "catalog tree type {:#x} is not virtual",
                vol_sb.root_tree_type
            )));
        }

        // A sealed volume's file extents are in the fext tree instead of the
        // catalog. Its `apfs_fext_tree_type` is likewise not consulted
        // (linux-apfs-rw ignores it too); every node read from the tree is
        // checked to be a physical B-tree node of subtype FEXT_TREE instead.
        let is_sealed = vol_sb.incompatible_features & superblock::APFS_INCOMPAT_SEALED_VOLUME != 0;
        let fext_root = if is_sealed {
            let root = superblock::fext_tree(&vol_data)?;
            if root == 0 {
                return Err(ApfsError::CorruptedData(
                    "sealed volume has no fext tree".into(),
                ));
            }
            root
        } else {
            0
        };

        let vol_omap_root_block =
            omap::read_omap_tree_root(&mut reader, vol_sb.omap_oid, block_size)?;
        let catalog_root_block = omap::omap_lookup(
            &mut reader,
            vol_omap_root_block,
            block_size,
            vol_sb.root_tree_oid,
        )?;

        // A sealed volume's catalog is a hashed tree of headerless nodes, with
        // no Fletcher checksums; its root hash is in the integrity metadata.
        // See `integrity`.
        let sealed = if is_sealed {
            let seal = integrity::read_seal(
                &mut reader,
                vol_omap_root_block,
                block_size,
                superblock::integrity_meta_oid(&vol_data)?,
                vol_sb.root_tree_oid,
            )?;
            Some(Sealed { fext_root, seal })
        } else {
            None
        };

        let info = VolumeInfo {
            name: vol_sb.volume_name,
            block_size,
            num_files: vol_sb.num_files,
            num_directories: vol_sb.num_directories,
            num_symlinks: vol_sb.num_symlinks,
        };

        Ok(ApfsVolume {
            reader,
            vol_omap_root_block,
            catalog_root_block,
            sealed,
            info,
            max_in_memory: Some(DEFAULT_MAX_IN_MEMORY),
            verify_seal: true,
            node_cache: btree::NodeCache::new(cache_limit(DEFAULT_NODE_CACHE_LIMIT)),
        })
    }

    /// The extents of the data stream `private_id`: from the fext tree on a
    /// sealed volume, from the catalog otherwise.
    fn file_extents(&mut self, private_id: u64) -> Result<Vec<catalog::FileExtentRecord>> {
        match self.sealed.as_ref() {
            Some(sealed) => extents::lookup_fext_extents(
                &mut self.reader,
                &mut self.node_cache,
                sealed.fext_root,
                self.info.block_size,
                private_id,
            ),
            None => catalog::lookup_extents_in(&mut self.reader, catalog_tree!(self), private_id),
        }
    }

    /// Set the largest file [`Self::read_file`] will buffer in memory, and the
    /// largest extended attribute any read loads. A volume starts at
    /// [`DEFAULT_MAX_IN_MEMORY`]; `None` removes the bound.
    pub fn set_max_in_memory(&mut self, max: Option<u64>) {
        self.max_in_memory = max;
    }

    /// Bound the memory the volume spends caching B-tree nodes, in bytes; 0
    /// turns the cache off. A volume starts at [`DEFAULT_NODE_CACHE_LIMIT`].
    /// Shrinking evicts at once.
    ///
    /// Catalog, object map and fext tree nodes are kept after they are read
    /// and verified, so a node visited again (an index node on every lookup,
    /// a leaf shared by neighbouring records) is neither read nor, on a
    /// sealed volume, hashed again. Only verified nodes are kept: a node read
    /// with [`Self::set_verify_seal`]`(false)` is not, so turning
    /// verification back on never trusts a node that was not checked.
    pub fn set_node_cache_limit(&mut self, bytes: u64) {
        self.node_cache.set_limit(cache_limit(bytes));
    }

    /// Whether reads from a sealed volume are verified against its seal. On
    /// by default; no effect on an unsealed volume.
    ///
    /// Off is for forensic work on a sealed image that no longer matches its
    /// seal, damaged or tampered with, or to read the stored bytes of a
    /// data-stream xattr such as a resource fork. Everything read with it off
    /// is **unverified**: catalog nodes are not checked against the hash
    /// chain to the root hash, a broken seal (`APFS_SEAL_BROKEN`) is ignored,
    /// file contents are not checked against their data hashes, and
    /// [`Self::get_xattr`] returns data-stream values. Reads then behave as on
    /// an unsealed volume: [`Self::read_file_to`] returns a short count for a
    /// file whose extents end early, and holes read as zeros.
    ///
    /// Only the seal is skipped. Fletcher checksums of objects that have a
    /// header (superblocks, object maps, the fext tree, the integrity
    /// metadata), bounds and structure checks, cycle and depth limits and the
    /// in-memory limit all still apply.
    ///
    /// One switch rather than two: the file data hashes live in the catalog,
    /// so verifying them while the catalog itself goes unchecked would
    /// authenticate nothing.
    ///
    /// The setting is kept on every volume; it has no effect on an unsealed
    /// one, which has no seal to skip.
    pub fn set_verify_seal(&mut self, verify: bool) {
        self.verify_seal = verify;
        if let Some(sealed) = self.sealed.as_mut() {
            sealed.seal.verify = verify;
        }
    }

    /// The setting made with [`Self::set_verify_seal`]; `true` by default.
    pub fn verify_seal(&self) -> bool {
        self.verify_seal
    }

    /// Get volume metadata
    pub fn volume_info(&self) -> &VolumeInfo {
        &self.info
    }

    /// List entries in a directory by path
    pub fn list_directory(&mut self, path: &str) -> Result<Vec<DirEntry>> {
        let parent = if path == "/" || path.is_empty() {
            // Root directory has a well-known OID
            catalog::ROOT_DIR_RECORD
        } else {
            let (oid, inode) =
                catalog::resolve_path_in(&mut self.reader, catalog_tree!(self), path)?;
            if inode.kind() != catalog::INODE_DIR_TYPE {
                return Err(ApfsError::NotADirectory(path.to_string()));
            }
            oid
        };

        self.list_directory_by_oid(parent)
    }

    /// [`Self::list_directory`] for the directory with OID `oid`, as
    /// [`DirEntry::oid`] reports it. No path is involved, so this lists any
    /// directory, whatever its name.
    pub fn list_directory_by_oid(&mut self, oid: u64) -> Result<Vec<DirEntry>> {
        let records = catalog::list_directory_with_xattr_in(
            &mut self.reader,
            catalog_tree!(self),
            oid,
            inode_xattr,
        )?;
        self.resolve_entry_sizes(records)
    }

    /// Make listed sizes agree with `stat`. A compressed file's inode records
    /// no size of its own — the real length is in the decmpfs header — and a
    /// symlink inode reports 0 where `stat` reports the target length. Each
    /// entry comes with the attribute [`inode_xattr`] names for its inode,
    /// already looked up with it.
    ///
    /// PROVISIONAL(anomaly-channel): a corrupt `com.apple.decmpfs` header
    /// degrades to `inode.size()` here so siblings remain listable, while
    /// `stat`, `read_file*`, `open_file`, and structural or DoS errors stay
    /// strict. Report the corrupt header once there is somewhere to report to.
    /// Blast radius: this entry's reported size.
    fn resolve_entry_sizes(
        &mut self,
        records: Vec<(DirEntry, Option<catalog::XattrValue>)>,
    ) -> Result<Vec<DirEntry>> {
        let mut entries = Vec::with_capacity(records.len());
        for (mut entry, value) in records {
            match (entry.kind, value) {
                (EntryKind::File, value @ Some(_)) => match self.compression_of(value, true) {
                    Ok(Some((_, header))) => entry.size = header.uncompressed_size,
                    Ok(None) | Err(ApfsError::Compression(_)) => {}
                    Err(e) => return Err(e),
                },
                (EntryKind::Symlink, value @ Some(_)) => {
                    if let Some(target) = symlink_target_of(value)? {
                        entry.size = target.len() as u64;
                    }
                }
                _ => {}
            }
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Resolve raw path `components` to an object ID without requiring UTF-8.
    pub fn resolve_components(&mut self, components: &[&[u8]]) -> Result<u64> {
        catalog::resolve_components_in(&mut self.reader, catalog_tree!(self), components)
    }

    /// Read an entire file into memory.
    ///
    /// A file whose resolved size (decompressed, for a compressed file) exceeds
    /// the in-memory limit — [`DEFAULT_MAX_IN_MEMORY`] unless changed with
    /// [`Self::set_max_in_memory`] — is rejected with
    /// [`ApfsError::OutputTooLarge`] before its contents are read. Resolving
    /// the size reads the file's decmpfs attribute, which the same limit
    /// bounds. The streaming readers do not limit file contents.
    ///
    /// Fails with [`ApfsError::CorruptedData`] when the file's extents end
    /// before its size: a `Vec` cannot say "complete except for a missing
    /// tail", so a short buffer is never returned as the file. Holes inside
    /// the size read as zeros.
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let oid = catalog::resolve_oid_in(&mut self.reader, catalog_tree!(self), path)?;
        self.read_file_by_oid(oid)
    }

    /// [`Self::read_file`] for the file with OID `oid`, as [`DirEntry::oid`]
    /// reports it. No path is involved, so this reads any listed file,
    /// whatever its name.
    pub fn read_file_by_oid(&mut self, oid: u64) -> Result<Vec<u8>> {
        let (oid, inode, xattr) = catalog::resolve_oid_with_xattr_in(
            &mut self.reader,
            catalog_tree!(self),
            oid,
            inode_xattr,
        )?;
        let mut buf = Vec::new();
        self.read_inode(oid, &inode, xattr, &mut buf, self.max_in_memory, true)?;
        Ok(buf)
    }

    /// Read an extended attribute, or `None` when the inode has no attribute
    /// of that name.
    ///
    /// Resolves both storage forms: values held in the catalog record and
    /// values held in a data stream, which is how resource forks are stored.
    ///
    /// On a sealed volume a value held in the catalog record is verified with
    /// the catalog, but a data-stream value fails with
    /// [`ApfsError::Unsupported`]: the seal holds no hashes of its stored
    /// bytes. (A resource fork's hashes cover the decompressed file, which
    /// [`Self::read_file`] verifies.) With [`Self::set_verify_seal`]`(false)`
    /// it is returned, unverified.
    pub fn get_xattr(&mut self, path: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let (oid, _inode) = catalog::resolve_path_in(&mut self.reader, catalog_tree!(self), path)?;
        self.get_xattr_resolved(oid, name, path)
    }

    /// [`Self::get_xattr`] for the entry with OID `oid`, as [`DirEntry::oid`]
    /// reports it.
    pub fn get_xattr_by_oid(&mut self, oid: u64, name: &str) -> Result<Option<Vec<u8>>> {
        self.get_xattr_resolved(oid, name, &format!("OID {oid}"))
    }

    fn get_xattr_resolved(&mut self, oid: u64, name: &str, label: &str) -> Result<Option<Vec<u8>>> {
        let Some(value) = self.read_xattr(oid, name)? else {
            return Ok(None);
        };
        if self.seal_hash().is_some()
            && let XattrData::Stream(stream) = value.source
        {
            return Err(ApfsError::Unsupported(format!(
                "xattr {name} of {label} is data stream {stream} on a sealed volume, \
                 which holds no hashes to verify its bytes against"
            )));
        }
        Ok(Some(value.data))
    }

    /// Every extended attribute on a file or directory, classified.
    ///
    /// Nothing is filtered out: a caller inspecting the volume sees what the
    /// volume holds. [`XattrKind::Compression`] marks the attributes macOS
    /// hides, which [`Self::read_file`] has already resolved and which must
    /// not be copied onto an extracted file.
    pub fn list_xattrs(&mut self, path: &str) -> Result<Vec<XattrEntry>> {
        let (oid, inode) = catalog::resolve_path_in(&mut self.reader, catalog_tree!(self), path)?;
        let has_compressed_flag =
            inode.kind() == catalog::INODE_FILE_TYPE && inode.has_compressed_flag();
        self.list_xattrs_resolved(oid, has_compressed_flag)
    }

    /// [`Self::list_xattrs`] for the entry with OID `oid`, as [`DirEntry::oid`]
    /// reports it.
    pub fn list_xattrs_by_oid(&mut self, oid: u64) -> Result<Vec<XattrEntry>> {
        let inode = catalog::lookup_inode_in(&mut self.reader, catalog_tree!(self), oid)?;
        let has_compressed_flag =
            inode.kind() == catalog::INODE_FILE_TYPE && inode.has_compressed_flag();
        self.list_xattrs_resolved(oid, has_compressed_flag)
    }

    fn list_xattrs_resolved(
        &mut self,
        oid: u64,
        has_compressed_flag: bool,
    ) -> Result<Vec<XattrEntry>> {
        let names = catalog::list_xattr_names_in(&mut self.reader, catalog_tree!(self), oid)?;
        Ok(classify(names, has_compressed_flag))
    }

    /// An attribute's value and where it came from. Not verified against any
    /// file data hashes: callers on a sealed volume decide from `source`.
    fn read_xattr(&mut self, oid: u64, name: &str) -> Result<Option<Xattr>> {
        let value =
            catalog::lookup_xattr_value_in(&mut self.reader, catalog_tree!(self), oid, name)?;
        value.map(|value| self.load_xattr(value)).transpose()
    }

    /// An attribute's value, read from its data stream if it has one.
    fn load_xattr(&mut self, value: catalog::XattrValue) -> Result<Xattr> {
        match value {
            catalog::XattrValue::Embedded(data) => Ok(Xattr {
                data,
                source: XattrData::Record,
            }),
            catalog::XattrValue::DataStream { obj_id, size } => {
                let extents = self.file_extents(obj_id)?;
                let data = read_xattr_stream(
                    &mut self.reader,
                    self.info.block_size,
                    &extents,
                    size,
                    self.max_in_memory,
                )?;
                Ok(Xattr {
                    data,
                    source: XattrData::Stream(obj_id),
                })
            }
        }
    }

    /// The hash algorithm to verify file data with: `None` on an unsealed
    /// volume, and on a sealed one read with verification off, which then
    /// takes the unsealed data paths.
    fn seal_hash(&self) -> Option<integrity::HashType> {
        // PROVISIONAL(anomaly-channel): with verification off, file data is
        // read without checking its data hashes, so a mismatch passes without
        // a word. Read and report once there is somewhere to report to.
        // Blast radius: the chunk's byte range in this one stream.
        self.sealed
            .as_ref()
            .filter(|sealed| sealed.seal.verify)
            .map(|sealed| sealed.seal.hash)
    }

    /// The validated file data hashes of the sealed data stream `stream`, of
    /// `size` bytes. Fails when a stream with data has none, or they do not
    /// cover it exactly.
    fn data_hashes(
        &mut self,
        hash: integrity::HashType,
        stream: u64,
        size: u64,
    ) -> Result<filehash::DataHashes> {
        let records = catalog::lookup_file_info_in(&mut self.reader, catalog_tree!(self), stream)?;
        filehash::DataHashes::parse(&records, hash, self.info.block_size, size, stream)
    }

    /// The raw `com.apple.decmpfs` attribute (or just its 16-byte header when
    /// `header_only` is set) and its parsed header, from a value already looked
    /// up. Rejects data-stream attributes larger than
    /// [`MAX_DECMPFS_XATTR_BYTES`] or the volume's in-memory limit before
    /// reading them.
    fn compression_of(
        &mut self,
        value: Option<catalog::XattrValue>,
        header_only: bool,
    ) -> Result<Option<(Xattr, CompressionHeader)>> {
        let Some(value) = value else {
            return Ok(None);
        };
        let attr = match value {
            catalog::XattrValue::Embedded(data) => Xattr {
                data,
                source: XattrData::Record,
            },
            catalog::XattrValue::DataStream { obj_id, size } => {
                if size > MAX_DECMPFS_XATTR_BYTES {
                    return Err(ApfsError::CorruptedData(format!(
                        "com.apple.decmpfs attribute stream {obj_id} declares {size} bytes, \
                         exceeding the {MAX_DECMPFS_XATTR_BYTES}-byte limit"
                    )));
                }
                if let Some(limit) = self.max_in_memory
                    && size > limit
                {
                    return Err(ApfsError::OutputTooLarge { size, limit });
                }
                let read_size = if header_only {
                    size.min(DECMPFS_HEADER_BYTES)
                } else {
                    size
                };
                let extents = self.file_extents(obj_id)?;
                let data = read_xattr_stream(
                    &mut self.reader,
                    self.info.block_size,
                    &extents,
                    read_size,
                    self.max_in_memory,
                )?;
                Xattr {
                    data,
                    source: XattrData::Stream(obj_id),
                }
            }
        };
        let header = CompressionHeader::parse(&attr.data)?;
        Ok(Some((attr, header)))
    }

    /// Decompress a transparently compressed file.
    ///
    /// Whole-file, unlike the extent path: compression blocks are addressed
    /// relative to the decompressed output, so nothing can be emitted before
    /// the block covering it has been decoded.
    ///
    /// On a sealed volume the output is verified before it is returned; see
    /// [`filehash`]. Data compressed into the resource fork is checked against
    /// the resource fork stream's data hashes, which cover the decompressed
    /// bytes. Data inline in a `com.apple.decmpfs` attribute held in the
    /// catalog record is already verified with the catalog, and has no data
    /// hashes on real sealed volumes.
    fn read_compressed(
        &mut self,
        oid: u64,
        attr: &Xattr,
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

        let data = cmpfs::decompress(&attr.data, resource_fork.as_ref().map(|r| &r.data[..]))?;
        let Some(hash) = self.seal_hash() else {
            return Ok(data);
        };
        match (
            header.storage(),
            attr.source,
            resource_fork.map(|r| r.source),
        ) {
            (CompressionStorage::ResourceFork, _, Some(XattrData::Stream(stream))) => {
                self.data_hashes(hash, stream, header.uncompressed_size)?
                    .verify_buffer(&data, stream)?;
            }
            (CompressionStorage::Xattr, XattrData::Record, _) => {}
            (storage, source, _) => {
                return Err(ApfsError::Unsupported(format!(
                    "inode {oid} on a sealed volume is compressed with storage {storage:?} \
                     ({source:?}), which this reader cannot verify"
                )));
            }
        }
        Ok(data)
    }

    /// Stream a file to a writer
    ///
    /// Transparently compressed files are decompressed; see [`Self::stat`] to
    /// detect one first.
    ///
    /// Returns the bytes written. Unlike [`Self::read_file`], a file whose
    /// extents end before its size is not an error: the bytes that exist are
    /// streamed and the shorter count is returned, so compare it with
    /// [`FileStat::size`] to detect the shortfall.
    pub fn read_file_to<W: Write>(&mut self, path: &str, writer: &mut W) -> Result<u64> {
        let oid = catalog::resolve_oid_in(&mut self.reader, catalog_tree!(self), path)?;
        self.read_file_to_by_oid(oid, writer)
    }

    /// [`Self::read_file_to`] for the file with OID `oid`, as [`DirEntry::oid`]
    /// reports it. No path is involved, so this reads any listed file,
    /// whatever its name.
    pub fn read_file_to_by_oid<W: Write>(&mut self, oid: u64, writer: &mut W) -> Result<u64> {
        let (oid, inode, xattr) = catalog::resolve_oid_with_xattr_in(
            &mut self.reader,
            catalog_tree!(self),
            oid,
            inode_xattr,
        )?;
        self.read_inode(oid, &inode, xattr, writer, None, false)
    }

    /// Write a resolved inode's contents to `writer`.
    ///
    /// The size is worked out once, from the decmpfs header, the symlink
    /// target or the inode, and with a `limit` is checked before the contents
    /// are read. The bytes actually written are held to the same limit, so a
    /// read producing more than the size it claimed cannot slip past it.
    ///
    /// With `complete`, extents that end before the inode's size are
    /// [`ApfsError::CorruptedData`]; without it the short count is returned.
    ///
    /// `xattr` is the attribute [`inode_xattr`] names for the inode, already
    /// looked up with it.
    fn read_inode<W: Write>(
        &mut self,
        oid: u64,
        inode: &catalog::InodeVal,
        xattr: Option<catalog::XattrValue>,
        writer: &mut W,
        limit: Option<u64>,
        complete: bool,
    ) -> Result<u64> {
        let is_symlink = inode.kind() == catalog::INODE_SYMLINK_TYPE;
        let (compressed, target) = if is_symlink {
            // Symlink inodes carry no extents; the target lives in an xattr.
            // Images that store it as file data fall through to the extent
            // read.
            (None, symlink_target_of(xattr)?)
        } else if inode.kind() == catalog::INODE_FILE_TYPE && inode.has_compressed_flag() {
            (self.compression_of(xattr, false)?, None)
        } else {
            (None, None)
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
        } else if let Some(hash) = self.seal_hash() {
            // Sealed: every chunk verified before it is written, so a
            // shortfall is an error whether or not `complete` asks for one.
            let size = inode.size();
            let stream = inode.private_id;
            self.data_hashes(hash, stream, size).and_then(|hashes| {
                let file_extents = self.file_extents(stream)?;
                let mut fork = extents::ApfsForkReader::sealed(
                    &mut self.reader,
                    self.info.block_size,
                    file_extents,
                    size,
                    hashes,
                    stream,
                );
                std::io::copy(&mut fork, &mut out).map_err(from_io)?;
                Ok(())
            })
        } else {
            // File extents are keyed by private_id, not the inode OID
            let size = inode.size();
            self.file_extents(inode.private_id)
                .and_then(|file_extents| {
                    extents::read_file_data(
                        &mut self.reader,
                        self.info.block_size,
                        &file_extents,
                        size,
                        &mut out,
                    )
                })
                .and_then(|read| {
                    if complete && read < size {
                        Err(ApfsError::CorruptedData(format!(
                            "inode {oid} is {size} bytes but its extents yield {read}"
                        )))
                    } else {
                        Ok(())
                    }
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
    ///
    /// A read past the last extent but inside the file's size fails with
    /// `UnexpectedEof`, as [`Self::read_file`] fails on the same file; holes
    /// between extents read as zeros.
    ///
    /// On a sealed volume the file's data hashes are checked when it is
    /// opened, and each read verifies the hashed chunk it touches before
    /// returning any of it; see [`extents::ApfsForkReader`].
    pub fn open_file(&mut self, path: &str) -> Result<extents::ApfsForkReader<'_, R>> {
        let oid = catalog::resolve_oid_in(&mut self.reader, catalog_tree!(self), path)?;
        let (_oid, inode, xattr) = catalog::resolve_oid_with_xattr_in(
            &mut self.reader,
            catalog_tree!(self),
            oid,
            inode_xattr,
        )?;
        if inode.kind() == catalog::INODE_FILE_TYPE
            && inode.has_compressed_flag()
            && let Some((_, header)) = self.compression_of(xattr, true)?
        {
            return Err(ApfsError::Unsupported(format!(
                "{path} is decmpfs-compressed (type {}); read_file decompresses it, \
                 streaming does not",
                header.compression_type
            )));
        }

        // File extents are keyed by private_id, not the inode OID
        let file_extents = self.file_extents(inode.private_id)?;

        if let Some(hash) = self.seal_hash() {
            let hashes = self.data_hashes(hash, inode.private_id, inode.size())?;
            return Ok(extents::ApfsForkReader::sealed(
                &mut self.reader,
                self.info.block_size,
                file_extents,
                inode.size(),
                hashes,
                inode.private_id,
            ));
        }

        Ok(extents::ApfsForkReader::new(
            &mut self.reader,
            self.info.block_size,
            file_extents,
            inode.size(),
        ))
    }

    /// Get metadata for a file or directory
    pub fn stat(&mut self, path: &str) -> Result<FileStat> {
        let oid = catalog::resolve_oid_in(&mut self.reader, catalog_tree!(self), path)?;
        self.stat_by_oid(oid)
    }

    /// [`Self::stat`] for the entry with OID `oid`, as [`DirEntry::oid`]
    /// reports it.
    pub fn stat_by_oid(&mut self, oid: u64) -> Result<FileStat> {
        let (oid, inode, xattr) = catalog::resolve_oid_with_xattr_in(
            &mut self.reader,
            catalog_tree!(self),
            oid,
            inode_xattr,
        )?;
        // Symlink inodes report size 0; use the xattr target length instead.
        let mut compression = None;
        let size = if inode.kind() == catalog::INODE_SYMLINK_TYPE {
            symlink_target_of(xattr)?.map_or(inode.size(), |t| t.len() as u64)
        } else if inode.kind() == catalog::INODE_FILE_TYPE && inode.has_compressed_flag() {
            // A compressed inode records no size of its own — the data fork is
            // empty and the real length is in the decmpfs header.
            compression = self.compression_of(xattr, true)?.map(|(_, header)| header);
            compression.map_or_else(|| inode.size(), |h| h.uncompressed_size)
        } else {
            inode.size()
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
            self.list_directory_by_oid(oid)
        })
    }

    /// Check if a path exists
    pub fn exists(&mut self, path: &str) -> Result<bool> {
        match catalog::resolve_path_in(&mut self.reader, catalog_tree!(self), path) {
            Ok(_) => Ok(true),
            Err(ApfsError::FileNotFound(_)) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests;
