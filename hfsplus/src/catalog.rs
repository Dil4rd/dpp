use byteorder::{BigEndian, ReadBytesExt};
use std::io::{Cursor, Read, Seek};

use crate::btree::{self, BTreeHeaderRecord};
use crate::error::{HfsPlusError, Result};
use crate::unicode;
use crate::volume::{ExtentDescriptor, ForkData, VolumeHeader};
use crate::{DirEntry, EntryKind};

/// Well-known Catalog Node IDs
pub const CNID_ROOT_PARENT: u32 = 1;
pub const CNID_ROOT_FOLDER: u32 = 2;
pub const CNID_EXTENTS_FILE: u32 = 3;
pub const CNID_CATALOG_FILE: u32 = 4;
pub const CNID_BAD_BLOCKS_FILE: u32 = 5;
pub const CNID_ALLOCATION_FILE: u32 = 6;
pub const CNID_STARTUP_FILE: u32 = 7;
pub const CNID_ATTRIBUTES_FILE: u32 = 8;

/// Catalog record types
pub const RECORD_TYPE_FOLDER: u16 = 0x0001;
pub const RECORD_TYPE_FILE: u16 = 0x0002;
pub const RECORD_TYPE_FOLDER_THREAD: u16 = 0x0003;
pub const RECORD_TYPE_FILE_THREAD: u16 = 0x0004;

/// Catalog record `flags` bitmasks (`core/hfs_format.h:342-380`).
///
/// `kHFSFileLockedMask`: file is locked (immutable). macOS exempts folders
/// from this bit; callers inspecting raw bits on a folder should read
/// [`CatalogFolder::flags`] or [`crate::FileStat::flags`] directly.
pub const FLAG_FILE_LOCKED: u16 = 0x0001;
/// `kHFSThreadExistsMask`: record has a matching thread record in the catalog.
pub const FLAG_THREAD_EXISTS: u16 = 0x0002;
/// `kHFSHasAttributesMask`: record has extended attributes in the Attributes
/// B-tree.
pub const FLAG_HAS_ATTRIBUTES: u16 = 0x0004;
/// `kHFSHasSecurityMask`: record has security metadata (ACLs).
pub const FLAG_HAS_SECURITY: u16 = 0x0008;
/// `kHFSHasFolderCountMask`: folder tracks its direct subfolder count.
pub const FLAG_HAS_FOLDER_COUNT: u16 = 0x0010;
/// `kHFSHasLinkChainMask`: record participates in a hard-link chain.
pub const FLAG_HAS_LINK_CHAIN: u16 = 0x0020;
/// `kHFSHasChildLinkMask`: folder contains a directory hard link.
pub const FLAG_HAS_CHILD_LINK: u16 = 0x0040;
/// `kHFSHasDateAddedMask`: record carries a `date_added` timestamp in its
/// extended Finder metadata.
pub const FLAG_HAS_DATE_ADDED: u16 = 0x0080;

/// `kSymLinkFileType` (`'slnk'`, `core/hfs_format.h`).
pub const SYMLINK_FILE_TYPE: [u8; 4] = *b"slnk";
/// `kSymLinkCreator` (`'rhap'`, `core/hfs_format.h`).
pub const SYMLINK_CREATOR: [u8; 4] = *b"rhap";

/// Finder file information (`FndrFileInfo`, 16 bytes big-endian in
/// `core/hfs_format.h`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileInfo {
    /// Four-character file type code (`fdType`).
    pub file_type: [u8; 4],
    /// Four-character creator code (`fdCreator`).
    pub file_creator: [u8; 4],
    /// Finder flags (`fdFlags`).
    pub finder_flags: u16,
    /// Icon location `(v, h)` in the parent folder window (`fdLocation`).
    pub location: (i16, i16),
    /// Reserved opaque word (`opaque`).
    pub reserved: i16,
}

/// Finder folder information (`FndrDirInfo`, 16 bytes big-endian in
/// `core/hfs_format.h`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderInfo {
    /// Folder window rectangle `(top, left, bottom, right)` (`frRect`).
    pub window_bounds: (i16, i16, i16, i16),
    /// Finder flags (`frFlags`).
    pub finder_flags: u16,
    /// Icon location `(v, h)` in the parent folder window (`frLocation`).
    pub location: (u16, u16),
    /// Reserved opaque word (`opaque`).
    pub reserved: i16,
}

/// BSD user flag indicating transparent compression (`UF_COMPRESSED`,
/// stored in [`HfsPlusBsdInfo::owner_flags`]). Without this flag set,
/// macOS ignores any `com.apple.decmpfs` extended attribute and reads the
/// file's data fork as usual (`core/hfs_vnops.c:343`,
/// `bsd/kern/decmpfs.c:838`).
pub const UF_COMPRESSED: u8 = 0x20;

/// BSD permissions
#[derive(Debug, Clone)]
pub struct HfsPlusBsdInfo {
    pub owner_id: u32,
    pub group_id: u32,
    pub admin_flags: u8,
    pub owner_flags: u8,
    pub file_mode: u16,
    pub special: u32,
}

/// Catalog file record
#[derive(Debug, Clone)]
pub struct CatalogFile {
    pub file_id: u32,
    /// Raw catalog record `flags` (`kHFS*Mask`, `core/hfs_format.h`).
    pub flags: u16,
    pub create_date: u32,
    pub content_mod_date: u32,
    pub attribute_mod_date: u32,
    pub access_date: u32,
    pub backup_date: u32,
    pub permissions: HfsPlusBsdInfo,
    /// Finder metadata (`userInfo` / `FndrFileInfo`).
    pub user_info: FileInfo,
    /// Extended Finder metadata (`finderInfo` / `FndrOpaqueInfo`).
    pub finder_info: [u8; 16],
    pub data_fork: ForkData,
    pub resource_fork: ForkData,
    pub text_encoding: u32,
}

impl CatalogFile {
    /// Whether the catalog record's BSD `owner_flags` carry
    /// [`UF_COMPRESSED`].
    pub fn has_compressed_flag(&self) -> bool {
        self.permissions.owner_flags & UF_COMPRESSED != 0
    }

    /// Whether [`FLAG_FILE_LOCKED`] is set on this file record.
    pub fn is_locked(&self) -> bool {
        self.flags & FLAG_FILE_LOCKED != 0
    }

    /// Whether [`FLAG_HAS_ATTRIBUTES`] is set on this file record.
    pub fn has_attributes(&self) -> bool {
        self.flags & FLAG_HAS_ATTRIBUTES != 0
    }

    /// Whether [`FLAG_HAS_SECURITY`] is set on this file record.
    pub fn has_security(&self) -> bool {
        self.flags & FLAG_HAS_SECURITY != 0
    }

    /// Whether [`FLAG_HAS_DATE_ADDED`] is set on this file record.
    pub fn has_date_added(&self) -> bool {
        self.flags & FLAG_HAS_DATE_ADDED != 0
    }
}

/// Catalog folder record
#[derive(Debug, Clone)]
pub struct CatalogFolder {
    pub folder_id: u32,
    /// Raw catalog record `flags` (`kHFS*Mask`, `core/hfs_format.h`).
    /// macOS exempts folders from [`FLAG_FILE_LOCKED`]; callers wanting raw
    /// bits read this field directly.
    pub flags: u16,
    pub create_date: u32,
    pub content_mod_date: u32,
    pub attribute_mod_date: u32,
    pub access_date: u32,
    pub backup_date: u32,
    pub permissions: HfsPlusBsdInfo,
    /// Finder metadata (`userInfo` / `FndrDirInfo`).
    pub user_info: FolderInfo,
    /// Extended Finder metadata (`finderInfo` / `FndrOpaqueInfo`).
    pub finder_info: [u8; 16],
    pub valence: u32,
    pub text_encoding: u32,
}

impl CatalogFolder {
    // macOS exempts folders from `kHFSFileLockedMask` (`FLAG_FILE_LOCKED`);
    // callers wanting raw bits read `folder.flags` directly.

    /// Whether [`FLAG_HAS_ATTRIBUTES`] is set on this folder record.
    pub fn has_attributes(&self) -> bool {
        self.flags & FLAG_HAS_ATTRIBUTES != 0
    }

    /// Whether [`FLAG_HAS_SECURITY`] is set on this folder record.
    pub fn has_security(&self) -> bool {
        self.flags & FLAG_HAS_SECURITY != 0
    }

    /// Whether [`FLAG_HAS_DATE_ADDED`] is set on this folder record.
    pub fn has_date_added(&self) -> bool {
        self.flags & FLAG_HAS_DATE_ADDED != 0
    }
}

/// Catalog thread record (points back to the parent)
#[derive(Debug, Clone)]
pub struct CatalogThread {
    pub parent_id: u32,
    pub node_name: Vec<u16>,
}

/// Parsed catalog record
#[derive(Debug, Clone)]
pub enum CatalogRecord {
    Folder(CatalogFolder),
    File(CatalogFile),
    FolderThread(CatalogThread),
    FileThread(CatalogThread),
}

/// Catalog key: (parentID, nodeName)
#[derive(Debug, Clone)]
pub struct CatalogKey {
    pub parent_id: u32,
    pub node_name: Vec<u16>, // UTF-16 code points
}

/// A file or folder record of a directory, with its raw UTF-16 name.
#[derive(Debug, Clone)]
pub struct DirRecord {
    /// Raw UTF-16 code units as stored in the catalog key.
    pub name: Vec<u16>,
    pub record: CatalogRecord,
}

impl DirRecord {
    /// Decode the stored UTF-16 name strictly, failing loudly if it contains
    /// unpaired surrogates.
    pub fn name_str(&self) -> Result<String> {
        String::from_utf16(&self.name).map_err(|_| {
            HfsPlusError::CorruptedData(format!(
                "catalog record has invalid UTF-16 name: {:04X?}",
                self.name
            ))
        })
    }
}

/// Parse a catalog key from raw record data.
/// Returns (key, remaining_data_offset) where remaining_data_offset points to the record data after the key.
fn parse_catalog_key(data: &[u8]) -> Result<(CatalogKey, usize)> {
    let header = data
        .get(0..8)
        .ok_or_else(|| HfsPlusError::InvalidBTree("catalog key too short".into()))?;

    let key_length = u16::from_be_bytes([header[0], header[1]]) as usize;
    let parent_id = u32::from_be_bytes([header[2], header[3], header[4], header[5]]);
    let name_length = u16::from_be_bytes([header[6], header[7]]) as usize;

    let name_start: usize = 8;
    let name_end = name_length
        .checked_mul(2)
        .and_then(|n| name_start.checked_add(n))
        .ok_or_else(|| HfsPlusError::InvalidBTree("catalog key name length overflow".into()))?;
    let min_key_length = name_length
        .checked_mul(2)
        .and_then(|n| n.checked_add(6))
        .ok_or_else(|| HfsPlusError::InvalidBTree("catalog key name length overflow".into()))?;
    if key_length < min_key_length {
        return Err(HfsPlusError::InvalidBTree(format!(
            "catalog key length {key_length} is shorter than minimum {min_key_length} for {name_length}-unit name"
        )));
    }

    let name_data = data.get(name_start..name_end).ok_or_else(|| {
        HfsPlusError::InvalidBTree(format!(
            "catalog key name extends beyond data: name_end={}, data_len={}",
            name_end,
            data.len()
        ))
    })?;

    let node_name = unicode::utf16be_to_u16(name_data);

    // Record data starts after key_length + 2 bytes for the key_length field itself
    let record_offset = key_length
        .checked_add(2)
        .ok_or_else(|| HfsPlusError::InvalidBTree("catalog key length overflow".into()))?;
    // Ensure even alignment
    let record_offset = if !record_offset.is_multiple_of(2) {
        record_offset + 1
    } else {
        record_offset
    };

    Ok((
        CatalogKey {
            parent_id,
            node_name,
        },
        record_offset,
    ))
}

fn parse_file_info(cursor: &mut Cursor<&[u8]>) -> Result<FileInfo> {
    let mut file_type = [0u8; 4];
    cursor.read_exact(&mut file_type)?;
    let mut file_creator = [0u8; 4];
    cursor.read_exact(&mut file_creator)?;
    let finder_flags = cursor.read_u16::<BigEndian>()?;
    let v = cursor.read_i16::<BigEndian>()?;
    let h = cursor.read_i16::<BigEndian>()?;
    let reserved = cursor.read_i16::<BigEndian>()?;
    Ok(FileInfo {
        file_type,
        file_creator,
        finder_flags,
        location: (v, h),
        reserved,
    })
}

fn parse_folder_info(cursor: &mut Cursor<&[u8]>) -> Result<FolderInfo> {
    let top = cursor.read_i16::<BigEndian>()?;
    let left = cursor.read_i16::<BigEndian>()?;
    let bottom = cursor.read_i16::<BigEndian>()?;
    let right = cursor.read_i16::<BigEndian>()?;
    let finder_flags = cursor.read_u16::<BigEndian>()?;
    let v = cursor.read_u16::<BigEndian>()?;
    let h = cursor.read_u16::<BigEndian>()?;
    let reserved = cursor.read_i16::<BigEndian>()?;
    Ok(FolderInfo {
        window_bounds: (top, left, bottom, right),
        finder_flags,
        location: (v, h),
        reserved,
    })
}

fn parse_bsd_info(cursor: &mut Cursor<&[u8]>) -> Result<HfsPlusBsdInfo> {
    Ok(HfsPlusBsdInfo {
        owner_id: cursor.read_u32::<BigEndian>()?,
        group_id: cursor.read_u32::<BigEndian>()?,
        admin_flags: cursor.read_u8()?,
        owner_flags: cursor.read_u8()?,
        file_mode: cursor.read_u16::<BigEndian>()?,
        special: cursor.read_u32::<BigEndian>()?,
    })
}

fn read_extent_descriptor(cursor: &mut Cursor<&[u8]>) -> Result<ExtentDescriptor> {
    Ok(ExtentDescriptor {
        start_block: cursor.read_u32::<BigEndian>()?,
        block_count: cursor.read_u32::<BigEndian>()?,
    })
}

fn parse_fork_data(cursor: &mut Cursor<&[u8]>) -> Result<ForkData> {
    let logical_size = cursor.read_u64::<BigEndian>()?;
    let clump_size = cursor.read_u32::<BigEndian>()?;
    let total_blocks = cursor.read_u32::<BigEndian>()?;
    let mut extents = [ExtentDescriptor::default(); 8];
    for extent in &mut extents {
        *extent = read_extent_descriptor(cursor)?;
    }
    Ok(ForkData {
        logical_size,
        clump_size,
        total_blocks,
        extents,
    })
}

/// The parent CNID and raw UTF-16 name of a thread record, read from just
/// after its `recordType`.
fn parse_thread_body(cursor: &mut Cursor<&[u8]>) -> Result<(u32, Vec<u16>)> {
    let _reserved = cursor.read_u16::<BigEndian>()?;
    let parent_id = cursor.read_u32::<BigEndian>()?;
    let name_length = cursor.read_u16::<BigEndian>()? as usize;
    let mut name_buf = vec![0u8; name_length * 2];
    cursor.read_exact(&mut name_buf)?;
    Ok((parent_id, unicode::utf16be_to_u16(&name_buf)))
}

/// Parse a catalog record from raw data (after the key)
fn parse_catalog_record(data: &[u8]) -> Result<CatalogRecord> {
    if data.len() < 2 {
        return Err(HfsPlusError::InvalidBTree(
            "catalog record too short".into(),
        ));
    }

    let record_type = u16::from_be_bytes([data[0], data[1]]);
    let mut cursor = Cursor::new(data);
    cursor.set_position(2);

    match record_type {
        RECORD_TYPE_FOLDER => {
            let flags = cursor.read_u16::<BigEndian>()?;
            let valence = cursor.read_u32::<BigEndian>()?;
            let folder_id = cursor.read_u32::<BigEndian>()?;
            let create_date = cursor.read_u32::<BigEndian>()?;
            let content_mod_date = cursor.read_u32::<BigEndian>()?;
            let attribute_mod_date = cursor.read_u32::<BigEndian>()?;
            let access_date = cursor.read_u32::<BigEndian>()?;
            let backup_date = cursor.read_u32::<BigEndian>()?;
            let permissions = parse_bsd_info(&mut cursor)?;
            let user_info = parse_folder_info(&mut cursor)?;
            let mut finder_info = [0u8; 16];
            cursor.read_exact(&mut finder_info)?;
            let text_encoding = cursor.read_u32::<BigEndian>()?;

            Ok(CatalogRecord::Folder(CatalogFolder {
                folder_id,
                flags,
                create_date,
                content_mod_date,
                attribute_mod_date,
                access_date,
                backup_date,
                permissions,
                user_info,
                finder_info,
                valence,
                text_encoding,
            }))
        }
        RECORD_TYPE_FILE => {
            let flags = cursor.read_u16::<BigEndian>()?;
            let _reserved = cursor.read_u32::<BigEndian>()?;
            let file_id = cursor.read_u32::<BigEndian>()?;
            let create_date = cursor.read_u32::<BigEndian>()?;
            let content_mod_date = cursor.read_u32::<BigEndian>()?;
            let attribute_mod_date = cursor.read_u32::<BigEndian>()?;
            let access_date = cursor.read_u32::<BigEndian>()?;
            let backup_date = cursor.read_u32::<BigEndian>()?;
            let permissions = parse_bsd_info(&mut cursor)?;
            let user_info = parse_file_info(&mut cursor)?;
            let mut finder_info = [0u8; 16];
            cursor.read_exact(&mut finder_info)?;
            let text_encoding = cursor.read_u32::<BigEndian>()?;
            let _reserved2 = cursor.read_u32::<BigEndian>()?;
            let data_fork = parse_fork_data(&mut cursor)?;
            let resource_fork = parse_fork_data(&mut cursor)?;

            Ok(CatalogRecord::File(CatalogFile {
                file_id,
                flags,
                create_date,
                content_mod_date,
                attribute_mod_date,
                access_date,
                backup_date,
                permissions,
                user_info,
                finder_info,
                data_fork,
                resource_fork,
                text_encoding,
            }))
        }
        RECORD_TYPE_FOLDER_THREAD | RECORD_TYPE_FILE_THREAD => {
            let (parent_id, node_name) = parse_thread_body(&mut cursor)?;

            let record = CatalogThread {
                parent_id,
                node_name,
            };

            if record_type == RECORD_TYPE_FOLDER_THREAD {
                Ok(CatalogRecord::FolderThread(record))
            } else {
                Ok(CatalogRecord::FileThread(record))
            }
        }
        other => Err(HfsPlusError::InvalidBTree(format!(
            "unknown catalog record type: 0x{:04X}",
            other
        ))),
    }
}

/// Whether catalog names use binary (case-sensitive) comparison.
///
/// Matches Apple's `hfs_MountHFSPlusVolume` (`core/hfs_vfsutils.c:450-457`)
/// and Linux (`fs/hfsplus/btree.c`): binary comparison is used only when
/// the volume is HFSX (`'HX'`) **and** the catalog B-tree header sets
/// `key_compare_type` to [`btree::KEY_COMPARE_BINARY`] (`0xBC`).
pub fn is_case_sensitive(vol: &VolumeHeader, btree_header: &BTreeHeaderRecord) -> bool {
    vol.is_hfsx && btree_header.key_compare_type == btree::KEY_COMPARE_BINARY
}

/// Compare two catalog UTF-16 names.
///
/// On case-insensitive volumes, empty names (thread keys) compare by length
/// before `FastUnicodeCompare` — matching Apple's
/// `CompareExtendedCatalogKeys` (`core/hfs_catalog.c:3499-3505`):
/// `if (searchKey->nodeName.length == 0 || trialKey->nodeName.length == 0)`
/// `result = searchKey->nodeName.length - trialKey->nodeName.length;`.
/// That keeps a folder's thread record `(folderID, "")` strictly ordered
/// before a valid ignorable-only filename such as `"\u{200C}"`.
fn compare_catalog_names(a: &[u16], b: &[u16], case_sensitive: bool) -> std::cmp::Ordering {
    if case_sensitive {
        unicode::compare_binary(a, b)
    } else if a.is_empty() || b.is_empty() {
        a.len().cmp(&b.len())
    } else {
        unicode::compare_case_insensitive(a, b)
    }
}

fn compare_catalog_keys(
    a: &CatalogKey,
    b: &CatalogKey,
    case_sensitive: bool,
) -> std::cmp::Ordering {
    a.parent_id
        .cmp(&b.parent_id)
        .then_with(|| compare_catalog_names(&a.node_name, &b.node_name, case_sensitive))
}

/// Compare a catalog key in a B-tree record against a target (parent_id, name).
/// Uses binary name comparison when `case_sensitive` is true (`HFSX` with
/// `kHFSBinaryCompare`), and case-insensitive comparison otherwise.
///
/// An undecodable key fails the whole operation. Any ordering guessed for it
/// would steer the descent past the damage and report a record that exists as
/// absent. PROVISIONAL(anomaly-channel): fail now, degrade to a reported miss
/// once there is somewhere to report to.
fn make_catalog_comparator(
    target_parent_id: u32,
    target_name: &[u16],
    case_sensitive: bool,
) -> impl Fn(&[u8]) -> Result<std::cmp::Ordering> + '_ {
    move |record_data: &[u8]| {
        let (key, _) = parse_catalog_key(record_data)?;

        match key.parent_id.cmp(&target_parent_id) {
            std::cmp::Ordering::Equal => {}
            ord => return Ok(ord),
        }

        Ok(compare_catalog_names(
            &key.node_name,
            target_name,
            case_sensitive,
        ))
    }
}

/// Look up a catalog record by (parent_id, name).
///
/// `name` is the on-disk catalog name, as [`DirRecord::name`] and
/// [`DirEntry::name`] report it, not a path component: a name containing
/// `/` is passed as is, and `:` is not translated. No path string is
/// involved, so this reaches entries whose names a path expresses only
/// ambiguously. See [`resolve_path`] for paths.
pub fn lookup_catalog<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    parent_id: u32,
    name: &str,
) -> Result<Option<CatalogRecord>> {
    lookup_catalog_utf16(
        reader,
        vol,
        btree_header,
        parent_id,
        &unicode::string_to_utf16(name),
    )
}

/// [`lookup_catalog`] with the name as raw UTF-16, so a name that is not valid
/// UTF-16 can still be found.
pub fn lookup_catalog_utf16<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    parent_id: u32,
    name_u16: &[u16],
) -> Result<Option<CatalogRecord>> {
    let case_sensitive = is_case_sensitive(vol, btree_header);
    let comparator = make_catalog_comparator(parent_id, name_u16, case_sensitive);

    match btree::search_btree(reader, btree_header, &comparator)? {
        Some((node, record_idx)) => {
            let record_data = node.record_data(record_idx)?;
            let (_, record_offset) = parse_catalog_key(record_data)?;
            if record_offset >= record_data.len() {
                return Err(HfsPlusError::InvalidBTree(
                    "record data missing after key".into(),
                ));
            }
            let record = parse_catalog_record(&record_data[record_offset..])?;
            // Defense in depth in case a corrupt tree stores a thread record
            // under a non-empty key; valid empty thread keys already sort
            // before non-empty names in `compare_catalog_names`.
            if !name_u16.is_empty()
                && matches!(
                    record,
                    CatalogRecord::FileThread(_) | CatalogRecord::FolderThread(_)
                )
            {
                return Ok(None);
            }
            Ok(Some(record))
        }
        None => Ok(None),
    }
}

/// The parent CNID and raw UTF-16 name a thread record holds for `cnid`, or
/// `None` when `cnid` has no thread record.
fn read_thread<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    cnid: u32,
) -> Result<Option<(u16, u32, Vec<u16>)>> {
    let case_sensitive = is_case_sensitive(vol, btree_header);
    let comparator = make_catalog_comparator(cnid, &[], case_sensitive);
    let Some((node, record_idx)) = btree::search_btree(reader, btree_header, &comparator)? else {
        return Ok(None);
    };
    let record_data = node.record_data(record_idx)?;
    let (_, record_offset) = parse_catalog_key(record_data)?;
    let data = record_data
        .get(record_offset..)
        .ok_or_else(|| HfsPlusError::InvalidBTree("record data missing after key".into()))?;
    let record_type = data
        .get(0..2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| HfsPlusError::InvalidBTree("catalog record too short".into()))?;
    if record_type != RECORD_TYPE_FOLDER_THREAD && record_type != RECORD_TYPE_FILE_THREAD {
        return Err(HfsPlusError::CorruptedData(format!(
            "CNID {cnid}'s thread key holds record type 0x{record_type:04X}, not a thread"
        )));
    }
    let mut cursor = Cursor::new(data);
    cursor.set_position(2);
    let (parent_id, name_u16) = parse_thread_body(&mut cursor)?;
    // HFSUniStr255: TN1150 caps a name at 255 UTF-16 units.
    if name_u16.len() > 255 {
        return Err(HfsPlusError::CorruptedData(format!(
            "CNID {cnid}'s thread record holds a {}-unit name; the limit is 255",
            name_u16.len()
        )));
    }
    Ok(Some((record_type, parent_id, name_u16)))
}

/// The file or folder record of `cnid`, found through its thread record
/// without going through a decoded name, so it reaches every entry a listing
/// reports, whatever its name.
pub(crate) fn lookup_by_id<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    cnid: u32,
) -> Result<CatalogRecord> {
    let Some((_, parent_id, name_u16)) = read_thread(reader, vol, btree_header, cnid)? else {
        return Err(HfsPlusError::FileNotFound(format!("CNID {cnid}")));
    };
    let record = lookup_catalog_utf16(reader, vol, btree_header, parent_id, &name_u16)?;
    match &record {
        Some(CatalogRecord::File(f)) if f.file_id == cnid => {}
        Some(CatalogRecord::Folder(f)) if f.folder_id == cnid => {}
        _ => {
            return Err(HfsPlusError::CorruptedData(format!(
                "CNID {cnid}'s thread record names a record that is not CNID {cnid}"
            )));
        }
    }
    record.ok_or_else(|| HfsPlusError::FileNotFound(format!("CNID {cnid}")))
}

/// List all entries in a directory (by parent CNID)
pub fn list_directory<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    parent_cnid: u32,
) -> Result<Vec<DirEntry>> {
    let records = list_directory_records(reader, vol, btree_header, parent_cnid)?;
    Ok(records
        .into_iter()
        .filter_map(|DirRecord { name, record }| match record {
            CatalogRecord::Folder(f) => Some(DirEntry {
                name,
                cnid: f.folder_id,
                kind: EntryKind::Directory,
                size: 0,
                create_date: f.create_date,
                modify_date: f.content_mod_date,
            }),
            CatalogRecord::File(f) => {
                let kind = if f.permissions.file_mode & 0o170000 == 0o120000 {
                    EntryKind::Symlink
                } else {
                    EntryKind::File
                };
                Some(DirEntry {
                    name,
                    cnid: f.file_id,
                    kind,
                    size: f.data_fork.logical_size,
                    create_date: f.create_date,
                    modify_date: f.content_mod_date,
                })
            }
            CatalogRecord::FolderThread(_) | CatalogRecord::FileThread(_) => None,
        })
        .collect())
}

/// List the file and folder records of a directory (by parent CNID), each
/// with its name.
///
/// The records come from the same leaf scan as [`list_directory`], so a
/// caller that needs more than a [`DirEntry`] holds (forks, permissions,
/// all dates) gets it without one catalog lookup per entry. Sizes are the
/// raw fork sizes: a decmpfs-compressed file's data fork is empty.
pub fn list_directory_records<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    parent_cnid: u32,
) -> Result<Vec<DirRecord>> {
    // We need to find the first leaf node that could contain records for parent_cnid.
    // Strategy: search for (parent_cnid, "") which will land at the first record
    // for this parent, then scan forward collecting all records with this parent.
    let empty_name: Vec<u16> = vec![];
    let case_sensitive = is_case_sensitive(vol, btree_header);
    let comparator = make_catalog_comparator(parent_cnid, &empty_name, case_sensitive);

    // Find starting position: search for the parent_cnid with empty name
    // This should land us at or before the first record for this parent
    let start_node = find_leaf_for_parent(reader, btree_header, case_sensitive, &comparator)?;

    if start_node == 0 {
        return Ok(Vec::new());
    }

    // Collect entries, filtering out thread records. In a valid B-tree,
    // `find_leaf_for_parent` lands on either the first leaf holding
    // `parent_cnid` or the leaf immediately before it, so at most one leaf can
    // contain keys with `parent_id < parent_cnid`.
    let mut entries = Vec::new();
    let mut current_node_num = start_node;
    let mut chain = btree::LeafChain::default();
    let mut passed_start_leaf = false;
    let mut seen_target = false;

    while current_node_num != 0 {
        chain.visit(current_node_num)?;
        let node = btree::read_node(reader, btree_header, current_node_num)?;

        if node.descriptor.kind != btree::NODE_KIND_LEAF {
            return Err(HfsPlusError::InvalidBTree(format!(
                "expected catalog leaf node, got kind {}",
                node.descriptor.kind
            )));
        }
        if passed_start_leaf && node.descriptor.num_records == 0 {
            return Err(HfsPlusError::InvalidBTree(format!(
                "catalog leaf {current_node_num} is empty"
            )));
        }

        for i in 0..node.descriptor.num_records as usize {
            let record_data = node.record_data(i)?;
            let (key, record_offset) = parse_catalog_key(record_data)?;
            match key.parent_id.cmp(&parent_cnid) {
                std::cmp::Ordering::Less => {
                    if passed_start_leaf || seen_target {
                        return Err(HfsPlusError::InvalidBTree(format!(
                            "catalog leaf {current_node_num} holds parent {} before target \
                             {parent_cnid}; index or leaf order is corrupt",
                            key.parent_id
                        )));
                    }
                }
                std::cmp::Ordering::Equal => {
                    seen_target = true;
                    if record_offset >= record_data.len() {
                        continue;
                    }
                    let record = parse_catalog_record(&record_data[record_offset..])?;
                    if matches!(record, CatalogRecord::Folder(_) | CatalogRecord::File(_)) {
                        entries.push(DirRecord {
                            name: key.node_name,
                            record,
                        });
                    }
                }
                std::cmp::Ordering::Greater => return Ok(entries),
            }
        }

        passed_start_leaf = true;
        current_node_num = node.descriptor.forward_link;
    }

    Ok(entries)
}

/// Find the leaf node that should contain (or precede) records for a given parent CNID
fn find_leaf_for_parent<R: Read + Seek>(
    reader: &mut R,
    btree_header: &BTreeHeaderRecord,
    case_sensitive: bool,
    comparator: &dyn Fn(&[u8]) -> Result<std::cmp::Ordering>,
) -> Result<u32> {
    if btree_header.root_node == 0 {
        return Ok(0);
    }

    let mut current_node_num = btree_header.root_node;
    let mut descent = btree::Descent::default();

    loop {
        let node = btree::read_node(reader, btree_header, current_node_num)?;
        descent.step(current_node_num, &node)?;

        match node.descriptor.kind {
            btree::NODE_KIND_LEAF => {
                return Ok(current_node_num);
            }
            btree::NODE_KIND_INDEX => {
                let mut child_node = 0u32;
                let mut found = false;
                let mut prev_key: Option<CatalogKey> = None;

                for i in 0..node.descriptor.num_records as usize {
                    let record_data = node.record_data(i)?;
                    let (key, _) = parse_catalog_key(record_data)?;
                    if let Some(prev) = &prev_key
                        && compare_catalog_keys(prev, &key, case_sensitive)
                            == std::cmp::Ordering::Greater
                    {
                        return Err(HfsPlusError::InvalidBTree(format!(
                            "catalog index node {current_node_num} keys are out of order at record {i}"
                        )));
                    }
                    prev_key = Some(key);
                    match comparator(record_data)? {
                        std::cmp::Ordering::Less | std::cmp::Ordering::Equal => {
                            child_node = btree::extract_index_child_pub(record_data)?;
                            found = true;
                        }
                        std::cmp::Ordering::Greater => {
                            break;
                        }
                    }
                }

                if !found {
                    // All records are greater than our key — go to the first child
                    if node.descriptor.num_records > 0 {
                        let record_data = node.record_data(0)?;
                        child_node = btree::extract_index_child_pub(record_data)?;
                    } else {
                        return Ok(0);
                    }
                }

                current_node_num = child_node;
            }
            other => {
                return Err(HfsPlusError::InvalidBTree(format!(
                    "unexpected node kind {} during leaf search",
                    other
                )));
            }
        }
    }
}

/// The on-disk name `name` as a POSIX path component: each `/` becomes `:`.
///
/// HFS+ names may contain `/` (classic Mac OS used `:` as its separator), so
/// a name joined into a `/`-separated path verbatim would read as several
/// components. macOS presents such names by swapping the two characters, and
/// so do [`crate::HfsVolume::walk`] and [`resolve_path`]. HFS calls xnu's
/// `utf8_encodestr` with `altslash` `':'` (`core/hfs_catalog.c` in
/// apple-oss-distributions/hfs), which does (`bsd/vfs/vfs_utfconv.c`):
///
/// ```c
/// if (ucs_ch == '/') {
///     if (altslash) {
///         ucs_ch = altslash;
/// ```
///
/// The Sleuth Kit (`HFS_U16U8_FLAG_REPLACE_SLASH`, `tsk/fs/hfs_dent.cpp`)
/// and libfshfs (`libfshfs_name.c`: *"':' is stored as '/'"*) present names
/// the same way.
///
/// A `:` already on disk is left alone, as xnu leaves it. macOS never writes
/// one, since it stores a POSIX `:` as `/`; see [`resolve_path`] for how such
/// a name is still found.
pub fn name_to_path_component(name: &str) -> String {
    name.replace('/', ":")
}

/// A POSIX path component as the on-disk name macOS would store: each `:`
/// becomes `/`. The inverse of [`name_to_path_component`], from xnu's
/// `utf8_decodestr` (`bsd/vfs/vfs_utfconv.c`):
///
/// ```c
/// if (ucs_ch == altslash) {
///     ucs_ch = '/';
/// ```
pub(crate) fn path_component_to_name(component: &str) -> String {
    component.replace(':', "/")
}

/// The volume name: the name in the root folder's thread record.
///
/// HFS+ keeps no name in the volume header. The thread record keyed by
/// (`kHFSRootFolderID`, empty name) holds the root folder's parent and name,
/// and that name is the volume's. TN1150 ("Catalog File Data") says a thread
/// record maps a CNID *"to the actual parent directory ID and name"*. xnu
/// reads the volume name that way at mount, in `hfs_mounthfsplus`
/// (`core/hfs_vfsutils.c` in apple-oss-distributions/hfs):
///
/// ```c
/// retval = cat_idlookup(hfsmp, kHFSRootFolderID, 0, 0, &cndesc, &cnattr, NULL);
/// ...
/// bcopy(cndesc.cd_nameptr, vcb->vcbVN, min(255, cndesc.cd_namelen));
/// ```
///
/// `cat_idlookup` reads the thread record, then the folder record it names,
/// and fails if that record is missing. This does the same.
///
/// The name is returned as stored, without the `/` to `:` swap of
/// [`name_to_path_component`]. Unlike directory listings, which keep raw
/// UTF-16 code units, it is decoded strictly: a name that is not valid UTF-16,
/// or longer than the 255 units of TN1150's `HFSUniStr255`, fails with
/// [`HfsPlusError::CorruptedData`] rather than coming back altered.
pub fn volume_name<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
) -> Result<String> {
    let Some((record_type, parent_id, name_u16)) =
        read_thread(reader, vol, btree_header, CNID_ROOT_FOLDER)?
    else {
        return Err(HfsPlusError::CorruptedData(
            "the root folder has no thread record".into(),
        ));
    };
    if record_type != RECORD_TYPE_FOLDER_THREAD {
        return Err(HfsPlusError::CorruptedData(format!(
            "the root folder's thread is record type 0x{record_type:04X}, not a folder thread"
        )));
    }
    if parent_id != CNID_ROOT_PARENT {
        return Err(HfsPlusError::CorruptedData(format!(
            "the root folder's thread names parent {parent_id}, not {CNID_ROOT_PARENT}"
        )));
    }
    let name = String::from_utf16(&name_u16).map_err(|_| {
        HfsPlusError::CorruptedData(format!(
            "the volume name is not valid UTF-16: {name_u16:04X?}"
        ))
    })?;
    match lookup_catalog(reader, vol, btree_header, CNID_ROOT_PARENT, &name)? {
        Some(CatalogRecord::Folder(f)) if f.folder_id == CNID_ROOT_FOLDER => Ok(name),
        _ => Err(HfsPlusError::CorruptedData(format!(
            "the root folder's thread names {name:?}, which is not the root folder"
        ))),
    }
}

/// Resolve a path like "/Library/Extensions/foo.kext" to its catalog record.
/// Returns (CatalogRecord, name_of_final_component), the name as stored on
/// disk.
///
/// Components follow macOS's POSIX convention, the one
/// [`crate::HfsVolume::walk`] produces: a `:` in a component stands for a
/// `/` in the on-disk name, so the file
/// named `a/b` is the path `/a:b`. A component with a `:` that matches no
/// such name is then tried verbatim, which reaches an on-disk name holding a
/// literal `:` (xnu cannot open those; macOS never writes them). If a folder
/// holds both `a/b` and `a:b`, `/a:b` is `a/b`; reach the other with
/// [`lookup_catalog`].
pub fn resolve_path<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
    path: &str,
) -> Result<(CatalogRecord, String)> {
    let path = path.trim_matches('/');

    // Root directory
    if path.is_empty() {
        match lookup_catalog(reader, vol, btree_header, CNID_ROOT_PARENT, "")? {
            Some(record) => return Ok((record, String::new())),
            None => {
                // Try looking up the root folder thread record
                // The root folder has CNID 2, and its thread record has parent_id = 1
                // Instead, let's just construct a minimal folder record by looking up
                // the root folder's thread
                return lookup_root_folder(reader, vol, btree_header);
            }
        }
    }

    let components: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut current_parent = CNID_ROOT_FOLDER;

    for (i, component) in components.iter().enumerate() {
        let mut name = path_component_to_name(component);
        let mut found = lookup_catalog(reader, vol, btree_header, current_parent, &name)?;
        if found.is_none() && component.contains(':') {
            name = component.to_string();
            found = lookup_catalog(reader, vol, btree_header, current_parent, &name)?;
        }
        match found {
            Some(record) => {
                if i == components.len() - 1 {
                    return Ok((record, name));
                }
                match &record {
                    CatalogRecord::Folder(f) => {
                        current_parent = f.folder_id;
                    }
                    CatalogRecord::File(_) => {
                        if i < components.len() - 1 {
                            return Err(HfsPlusError::NotADirectory(components[..=i].join("/")));
                        }
                        return Ok((record, name));
                    }
                    _ => {
                        return Err(HfsPlusError::CorruptedData(
                            "unexpected thread record in path resolution".into(),
                        ));
                    }
                }
            }
            None => {
                return Err(HfsPlusError::FileNotFound(components[..=i].join("/")));
            }
        }
    }

    unreachable!()
}

/// Look up the root folder by finding it in the catalog
fn lookup_root_folder<R: Read + Seek>(
    reader: &mut R,
    vol: &VolumeHeader,
    btree_header: &BTreeHeaderRecord,
) -> Result<(CatalogRecord, String)> {
    // The root folder's thread record is keyed by (CNID_ROOT_FOLDER, "")
    // which points to (parent_id=1, name="")
    // We need to list parent_id=1 to find the root folder record
    let entries = list_directory(reader, vol, btree_header, CNID_ROOT_PARENT)?;
    if let Some(entry) = entries.first() {
        // Look up the root folder properly using its raw UTF-16 name
        match lookup_catalog_utf16(reader, vol, btree_header, CNID_ROOT_PARENT, &entry.name)? {
            Some(record) => Ok((record, entry.name_str().unwrap_or_default())),
            None => Err(HfsPlusError::FileNotFound("root folder".into())),
        }
    } else {
        Err(HfsPlusError::FileNotFound("root folder".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_components_swap_slash_and_colon() {
        assert_eq!(name_to_path_component("a/b"), "a:b");
        assert_eq!(path_component_to_name("a:b"), "a/b");
        assert_eq!(name_to_path_component("plain"), "plain");
        // A literal ':' on disk is presented as is, as xnu does.
        assert_eq!(name_to_path_component("c:d"), "c:d");
    }

    #[test]
    fn undecodable_key_is_an_error_not_a_miss() {
        // Too short to hold a catalog key. Ordering it (the old behaviour was
        // `Less`) would steer the descent past the damage and report a record
        // that exists as absent.
        let name = unicode::string_to_utf16("file");
        let comparator = make_catalog_comparator(2, &name, false);
        assert!(comparator(&[0u8; 3]).is_err());
    }

    #[test]
    fn truncated_key_length_overlapping_name_is_rejected() {
        // key_length = 6, parent_id = 2, name_length = 3, "abc" (6 bytes).
        let mut key = Vec::new();
        key.extend_from_slice(&6u16.to_be_bytes());
        key.extend_from_slice(&2u32.to_be_bytes());
        key.extend_from_slice(&3u16.to_be_bytes());
        for ch in "abc".encode_utf16() {
            key.extend_from_slice(&ch.to_be_bytes());
        }
        assert!(matches!(
            parse_catalog_key(&key),
            Err(HfsPlusError::InvalidBTree(_))
        ));
    }
}
