use byteorder::{LittleEndian, ReadBytesExt};
use std::io::{Cursor, Read, Seek};

use crate::btree::{self, NodeCache};
use crate::error::{ApfsError, Result};
use crate::integrity::Seal;
use crate::{DirEntry, EntryKind};

// Catalog record types (j_obj_types), stored in top 4 bits of key's obj_id_and_type
pub const J_TYPE_SNAP_METADATA: u8 = 1;
pub const J_TYPE_EXTENT: u8 = 2;
pub const J_TYPE_INODE: u8 = 3;
pub const J_TYPE_XATTR: u8 = 4;
pub const J_TYPE_SIBLING_LINK: u8 = 5;
pub const J_TYPE_DSTREAM_ID: u8 = 6;
pub const J_TYPE_CRYPTO_STATE: u8 = 7;
pub const J_TYPE_FILE_EXTENT: u8 = 8;
pub const J_TYPE_DIR_REC: u8 = 9;
pub const J_TYPE_DIR_STATS: u8 = 10;
pub const J_TYPE_SNAP_NAME: u8 = 11;
pub const J_TYPE_SIBLING_MAP: u8 = 12;
/// `APFS_TYPE_FILE_INFO` (Apple File System Reference, "j_obj_types"; apfsprogs
/// `raw.h`: `APFS_TYPE_FILE_INFO = 13`). Only sealed volumes have them.
pub(crate) const J_TYPE_FILE_INFO: u8 = 13;

// Well-known OIDs
pub const ROOT_DIR_PARENT: u64 = 1; // Parent OID of root directory
pub const ROOT_DIR_RECORD: u64 = 2; // OID of the root directory inode

// Inode types (from BSD mode)
pub const INODE_DIR_TYPE: u16 = 0o040000; // S_IFDIR
pub const INODE_FILE_TYPE: u16 = 0o100000; // S_IFREG
pub const INODE_SYMLINK_TYPE: u16 = 0o120000; // S_IFLNK

/// Name of the extended attribute that stores symlink targets on APFS.
pub const SYMLINK_XATTR_NAME: &str = "com.apple.fs.symlink";

/// Offset of the attribute name within an xattr catalog key: the 8-byte
/// `obj_id_and_type` followed by the 2-byte `name_len`.
const XATTR_KEY_NAME_OFFSET: usize = 10;

// Xattr record flags (j_xattr_flags)
const XATTR_DATA_STREAM: u16 = 0x0001;

/// `j_xattr_dstream_t`: `xattr_obj_id u64` plus a five-field `j_dstream_t`.
const XATTR_DSTREAM_SIZE: usize = 8 + 40;

// Extended field types (INO_EXT_TYPE_*)
const INO_EXT_TYPE_DSTREAM: u8 = 8;

/// Parsed inode value from a catalog record.
#[derive(Debug, Clone)]
pub struct InodeVal {
    pub parent_id: u64,
    pub private_id: u64,
    pub create_time: i64,
    pub modify_time: i64,
    pub change_time: i64,
    pub access_time: i64,
    pub internal_flags: u64,
    pub nchildren_or_nlink: i32,
    pub default_protection_class: u32,
    pub write_generation_counter: u32,
    pub bsd_flags: u32,
    pub uid: u32,
    pub gid: u32,
    pub mode: u16,
    pub pad1: u16,
    pub uncompressed_size: u64,
    /// Logical file size from the dstream xfield (if present).
    pub dstream_size: Option<u64>,
}

impl InodeVal {
    /// Fixed size of j_inode_val_t before xfields
    const FIXED_SIZE: usize = 92;

    /// Parse from raw catalog value bytes.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::FIXED_SIZE {
            return Err(ApfsError::CorruptedData(format!(
                "inode value too short: {} bytes",
                data.len()
            )));
        }
        let mut cursor = Cursor::new(data);
        let parent_id = cursor.read_u64::<LittleEndian>()?;
        let private_id = cursor.read_u64::<LittleEndian>()?;
        let create_time = cursor.read_i64::<LittleEndian>()?;
        let modify_time = cursor.read_i64::<LittleEndian>()?;
        let change_time = cursor.read_i64::<LittleEndian>()?;
        let access_time = cursor.read_i64::<LittleEndian>()?;
        let internal_flags = cursor.read_u64::<LittleEndian>()?;
        let nchildren_or_nlink = cursor.read_i32::<LittleEndian>()?;
        let default_protection_class = cursor.read_u32::<LittleEndian>()?;
        let write_generation_counter = cursor.read_u32::<LittleEndian>()?;
        let bsd_flags = cursor.read_u32::<LittleEndian>()?;
        let uid = cursor.read_u32::<LittleEndian>()?;
        let gid = cursor.read_u32::<LittleEndian>()?;
        let mode = cursor.read_u16::<LittleEndian>()?;
        let pad1 = cursor.read_u16::<LittleEndian>()?;
        let uncompressed_size = cursor.read_u64::<LittleEndian>()?;

        // Parse xfields for dstream size
        let dstream_size = Self::parse_dstream_size(&data[Self::FIXED_SIZE..]);

        Ok(InodeVal {
            parent_id,
            private_id,
            create_time,
            modify_time,
            change_time,
            access_time,
            internal_flags,
            nchildren_or_nlink,
            default_protection_class,
            write_generation_counter,
            bsd_flags,
            uid,
            gid,
            mode,
            pad1,
            uncompressed_size,
            dstream_size,
        })
    }

    /// Parse xfields to extract dstream size.
    /// Layout: xf_blob_t { xf_num_exts: u16, xf_used_data: u16 }
    /// followed by x_field_t[xf_num_exts] { x_type: u8, x_flags: u8, x_size: u16 }
    /// followed by the actual field data values (each padded to 8-byte alignment).
    fn parse_dstream_size(xfield_data: &[u8]) -> Option<u64> {
        let header = xfield_data.get(0..4)?;
        let xf_num_exts = u16::from_le_bytes([header[0], header[1]]) as usize;
        if xf_num_exts == 0 {
            return None;
        }

        // x_field_t entries start at offset 4
        let entries_start = 4;
        let entries_end = xf_num_exts.checked_mul(4)?.checked_add(entries_start)?;
        if entries_end > xfield_data.len() {
            return None;
        }

        // Data values start immediately after the x_field_t array
        let mut data_offset = entries_end;

        for i in 0..xf_num_exts {
            let entry_off = i.checked_mul(4)?.checked_add(entries_start)?;
            let entry = xfield_data.get(entry_off..entry_off.checked_add(4)?)?;
            let x_type = entry[0];
            let x_size = u16::from_le_bytes([entry[2], entry[3]]) as usize;

            if x_type == INO_EXT_TYPE_DSTREAM && x_size >= 8 {
                let dstream_end = data_offset.checked_add(8)?;
                let dstream = xfield_data.get(data_offset..dstream_end)?;
                let size = u64::from_le_bytes(dstream.try_into().ok()?);
                return Some(size);
            }

            // Advance past this field's data, padded to 8-byte boundary
            let padded_size = x_size.checked_add(7)? & !7;
            data_offset = data_offset.checked_add(padded_size)?;
        }

        None
    }

    /// Get the file type from the mode field
    pub fn kind(&self) -> u16 {
        self.mode & 0o170000
    }

    /// Get the logical file size.
    /// Prefers dstream size from xfields; falls back to uncompressed_size.
    pub fn size(&self) -> u64 {
        self.dstream_size.unwrap_or(self.uncompressed_size)
    }

    pub fn nlink(&self) -> u32 {
        self.nchildren_or_nlink as u32
    }
}

/// Directory record value (j_drec_val_t)
#[derive(Debug, Clone)]
pub struct DrecVal {
    pub file_id: u64,
    pub date_added: i64,
    pub flags: u16,
}

impl DrecVal {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 18 {
            return Err(ApfsError::CorruptedData(format!(
                "drec value too short: {} bytes",
                data.len()
            )));
        }
        let mut cursor = Cursor::new(data);
        let file_id = cursor.read_u64::<LittleEndian>()?;
        let date_added = cursor.read_i64::<LittleEndian>()?;
        let flags = cursor.read_u16::<LittleEndian>()?;

        Ok(DrecVal {
            file_id,
            date_added,
            flags,
        })
    }

    /// Get the file type from the flags field (DT_* from dirent.h)
    pub fn file_type(&self) -> u16 {
        self.flags & 0x000F
    }
}

// DT_* constants for directory entry types
pub const DT_REG: u16 = 8; // Regular file
pub const DT_DIR: u16 = 4; // Directory
pub const DT_LNK: u16 = 10; // Symbolic link

/// File extent value (j_file_extent_val_t)
#[derive(Debug, Clone)]
pub struct FileExtentVal {
    pub flags_and_length: u64,
    pub phys_block_num: u64,
    pub crypto_id: u64,
}

impl FileExtentVal {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 24 {
            return Err(ApfsError::CorruptedData(format!(
                "file extent value too short: {} bytes",
                data.len()
            )));
        }
        let mut cursor = Cursor::new(data);
        let flags_and_length = cursor.read_u64::<LittleEndian>()?;
        let phys_block_num = cursor.read_u64::<LittleEndian>()?;
        let crypto_id = cursor.read_u64::<LittleEndian>()?;

        Ok(FileExtentVal {
            flags_and_length,
            phys_block_num,
            crypto_id,
        })
    }

    /// Get the logical length in bytes (lower 56 bits)
    pub fn length(&self) -> u64 {
        self.flags_and_length & 0x00FFFFFFFFFFFFFF
    }
}

/// Byte offset of `logical_addr` within a `j_file_extent_key_t`, which is a
/// `j_key_t` (one `u64` of packed OID and type) followed by the address.
const FILE_EXTENT_KEY_LOGICAL_ADDR_OFFSET: usize = 8;

/// A file extent record: the value paired with the logical address from its
/// key.
///
/// The logical offset of an extent within its file lives *only* in the key.
/// The value carries length, physical block and crypto id, so a reader that
/// keeps values alone cannot place them and has to assume the file is dense
/// and in order — which is wrong for every sparse file.
#[derive(Debug, Clone)]
pub struct FileExtentRecord {
    /// Logical byte offset of this extent within the file, from the key.
    pub logical_addr: u64,
    /// The extent's on-disk value.
    pub value: FileExtentVal,
}

/// Extract `logical_addr` from a file extent record's key.
fn parse_file_extent_logical_addr(key: &[u8]) -> Result<u64> {
    let bytes = key
        .get(FILE_EXTENT_KEY_LOGICAL_ADDR_OFFSET..FILE_EXTENT_KEY_LOGICAL_ADDR_OFFSET + 8)
        .ok_or_else(|| {
            ApfsError::CorruptedData(format!(
                "file extent key too short for a logical address: {} bytes",
                key.len()
            ))
        })?;
    Ok(u64::from_le_bytes(
        bytes.try_into().expect("slice is exactly 8 bytes"),
    ))
}

/// Decode a catalog key: extract obj_id and type from the combined j_key_t.
fn decode_catalog_key(key_bytes: &[u8]) -> Result<(u64, u8)> {
    if key_bytes.len() < 8 {
        return Err(ApfsError::InvalidBTree("catalog key too short".into()));
    }
    let obj_id_and_type = u64::from_le_bytes([
        key_bytes[0],
        key_bytes[1],
        key_bytes[2],
        key_bytes[3],
        key_bytes[4],
        key_bytes[5],
        key_bytes[6],
        key_bytes[7],
    ]);

    let obj_id = obj_id_and_type & 0x0FFFFFFFFFFFFFFF;
    let j_type = ((obj_id_and_type >> 60) & 0xF) as u8;

    Ok((obj_id, j_type))
}

/// The name bytes of a directory record key (j_drec_hashed_key_t or j_drec_key_t),
/// without the terminating NUL.
///
/// After the 8-byte obj_id_and_type there is a 4-byte name_len_and_hash (for
/// hashed keys) followed by the name. The name is meant to be UTF-8, but the
/// volume does not enforce that, so these are the stored bytes, unchanged.
/// Lookup compares them; listings carry them as `DirEntry::name_bytes`.
fn drec_name_bytes(key_bytes: &[u8]) -> Result<&[u8]> {
    if key_bytes.len() < 12 {
        return Err(ApfsError::InvalidBTree(
            "drec key too short for name".into(),
        ));
    }

    // key[8..12]: name_len_and_hash (u32 LE)
    // name_len = lower 10 bits
    let name_len_and_hash =
        u32::from_le_bytes([key_bytes[8], key_bytes[9], key_bytes[10], key_bytes[11]]);
    let name_len = (name_len_and_hash & 0x000003FF) as usize;

    let name_start = 12;
    let name_end = name_start + name_len;

    if name_end > key_bytes.len() {
        return Err(ApfsError::InvalidBTree(format!(
            "drec name extends beyond key: name_end={}, key_len={}",
            name_end,
            key_bytes.len()
        )));
    }

    // Name is null-terminated
    let name_bytes = &key_bytes[name_start..name_end];
    let nul_pos = name_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name_bytes.len());
    Ok(&name_bytes[..nul_pos])
}

/// A name's display form, distinct for distinct names: valid UTF-8 is kept,
/// except that `\` becomes `\\` and `/` becomes `\x2f`, and each byte of
/// invalid UTF-8 becomes `\xNN`.
fn display_name(name: &[u8]) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '/' => out.push_str("\\x2f"),
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            // Writing to a `String` cannot fail.
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
    out
}

/// Where a volume's catalog lives and how its nodes are authenticated.
///
/// The public functions below take the root, object map and block size
/// separately and read an unsealed catalog, unchanged. `ApfsVolume` uses the
/// `_in` variants with a [`Seal`] on a sealed volume, so the same record
/// lookups run over the hashed, headerless tree.
pub(crate) struct CatalogTree<'a> {
    /// Physical block of the root node.
    pub(crate) root_block: u64,
    /// Root of the volume object map the child OIDs resolve through.
    pub(crate) omap_root: u64,
    pub(crate) block_size: u32,
    /// Set on a sealed volume.
    pub(crate) seal: Option<&'a Seal>,
    /// The volume's node cache; disabled for the one-off public functions.
    pub(crate) cache: &'a mut NodeCache,
}

impl<'a> CatalogTree<'a> {
    /// A [`btree::RangeCursor`] over this catalog's `compare_fn` range,
    /// whose least possible key `is_least` recognises.
    fn cursor<R: Read + Seek, F>(
        &mut self,
        reader: &mut R,
        compare_fn: &F,
        is_least: &btree::KeyTest,
    ) -> Result<btree::RangeCursor<'a>>
    where
        F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
    {
        btree::catalog_cursor(
            reader,
            self.cache,
            self.root_block,
            self.block_size,
            self.omap_root,
            self.seal,
            compare_fn,
            Some(is_least),
        )
    }
}

impl CatalogTree<'_> {
    pub(crate) fn unsealed<'a>(
        root_block: u64,
        omap_root: u64,
        block_size: u32,
        cache: &'a mut NodeCache,
    ) -> CatalogTree<'a> {
        CatalogTree {
            root_block,
            omap_root,
            block_size,
            seal: None,
            cache,
        }
    }

    /// `btree_lookup` with variable-size keys and values.
    fn lookup<R: Read + Seek, F>(
        &mut self,
        reader: &mut R,
        compare_fn: &F,
    ) -> Result<Option<Vec<u8>>>
    where
        F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
    {
        match self.seal {
            None => btree::btree_lookup(
                reader,
                self.cache,
                self.root_block,
                self.block_size,
                0,
                0,
                compare_fn,
                Some(self.omap_root),
            ),
            Some(seal) => btree::btree_lookup_sealed(
                reader,
                self.cache,
                self.root_block,
                self.block_size,
                compare_fn,
                self.omap_root,
                seal,
            ),
        }
    }

    /// `btree_scan` with variable-size keys and values.
    fn scan<R: Read + Seek, F>(
        &mut self,
        reader: &mut R,
        compare_fn: &F,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>>
    where
        F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
    {
        match self.seal {
            None => btree::btree_scan(
                reader,
                self.cache,
                self.root_block,
                self.block_size,
                0,
                0,
                compare_fn,
                Some(self.omap_root),
            ),
            Some(seal) => btree::btree_scan_sealed(
                reader,
                self.cache,
                self.root_block,
                self.block_size,
                compare_fn,
                self.omap_root,
                seal,
            ),
        }
    }
}

/// List directory entries for a given parent OID.
///
/// Scans the catalog B-tree for all J_TYPE_DIR_REC entries whose obj_id matches
/// the parent directory OID. For each, looks up the inode to get size/timestamps.
pub fn list_directory<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    parent_oid: u64,
) -> Result<Vec<DirEntry>> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    list_directory_in(reader, tree, parent_oid)
}

/// [`list_directory`] in `tree`.
pub(crate) fn list_directory_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    parent_oid: u64,
) -> Result<Vec<DirEntry>> {
    let records = list_directory_with_xattr_in(reader, tree, parent_oid, |_| None)?;
    Ok(records.into_iter().map(|(entry, _)| entry).collect())
}

/// [`list_directory_in`], plus for each entry the xattr `xattr_for` names for
/// its kind, if the entry has one.
///
/// An entry's inode and xattr records sort next to each other — `(oid,
/// J_TYPE_INODE)` then `(oid, J_TYPE_XATTR, name)` — so both come from one
/// cursor descent ([`lookup_inode_and_xattr_in`]) instead of two lookups.
pub(crate) fn list_directory_with_xattr_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    parent_oid: u64,
    xattr_for: impl Fn(EntryKind) -> Option<&'static str>,
) -> Result<Vec<(DirEntry, Option<XattrValue>)>> {
    let compare_fn = catalog_key(parent_oid, J_TYPE_DIR_REC);
    let entries = tree.scan(reader, &compare_fn)?;

    let mut dir_entries = Vec::new();
    for (key, val) in &entries {
        let name_bytes = match drec_name_bytes(key) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let name = display_name(name_bytes);

        let drec = match DrecVal::parse(val) {
            Ok(d) => d,
            Err(_) => continue,
        };

        let kind = match drec.file_type() {
            DT_DIR => EntryKind::Directory,
            DT_LNK => EntryKind::Symlink,
            _ => EntryKind::File,
        };

        let xattr_name = xattr_for(kind);
        // The inode, for size and timestamps, and the xattr together. If that
        // fails, fall back to the separate lookups, which keep their own
        // error handling: a missing or damaged inode lists as zeros, while a
        // failed xattr lookup fails the listing.
        let (inode, xattr) =
            match lookup_inode_and_xattr_in(reader, tree, drec.file_id, |_| xattr_name) {
                Ok((inode, xattr)) => (Some(inode), xattr),
                Err(_) => {
                    let inode = lookup_inode_in(reader, tree, drec.file_id).ok();
                    let xattr = match xattr_name {
                        Some(name) => lookup_xattr_value_in(reader, tree, drec.file_id, name)?,
                        None => None,
                    };
                    (inode, xattr)
                }
            };
        let (size, create_time, modify_time) = inode.map_or((0, 0, 0), |inode| {
            (inode.size(), inode.create_time, inode.modify_time)
        });

        dir_entries.push((
            DirEntry {
                name,
                name_bytes: name_bytes.to_vec(),
                oid: drec.file_id,
                kind,
                size,
                create_time,
                modify_time,
            },
            xattr,
        ));
    }

    Ok(dir_entries)
}

/// Order a catalog key against the range of `oid`'s inode and xattr records:
/// `(oid, J_TYPE_INODE)` through every `(oid, J_TYPE_XATTR, name)`.
fn inode_and_xattrs(oid: u64) -> impl Fn(&[u8]) -> Result<std::cmp::Ordering> {
    move |key| {
        let (key_oid, key_type) = decode_catalog_key(key)?;
        Ok(
            match compare_catalog_keys(key_oid, key_type, oid, J_TYPE_INODE) {
                std::cmp::Ordering::Less => std::cmp::Ordering::Less,
                _ => match compare_catalog_keys(key_oid, key_type, oid, J_TYPE_XATTR) {
                    std::cmp::Ordering::Greater => std::cmp::Ordering::Greater,
                    _ => std::cmp::Ordering::Equal,
                },
            },
        )
    }
}

/// The inode `oid` and, from the same descent, the xattr `name_for` names for
/// it, if any and present: what [`lookup_inode_in`] and
/// [`lookup_xattr_value_in`] return, in one root-to-leaf descent instead of
/// two.
///
/// The xattr may be in a later leaf than the inode; the cursor crosses leaf
/// boundaries through the parent, so it is found either way.
pub(crate) fn lookup_inode_and_xattr_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
    name_for: impl FnOnce(&InodeVal) -> Option<&'static str>,
) -> Result<(InodeVal, Option<XattrValue>)> {
    let compare_fn = inode_and_xattrs(oid);
    // The inode key is the least key of the range: a leaf that starts with
    // it needs no look at the leaf before.
    let is_inode = move |key: &[u8]| Ok(decode_catalog_key(key)? == (oid, J_TYPE_INODE));
    let mut cursor = tree.cursor(reader, &compare_fn, &is_inode)?;
    let not_found = || ApfsError::FileNotFound(format!("inode OID {}", oid));
    let (key, val) = cursor
        .next(reader, tree.cache, &compare_fn)?
        .ok_or_else(not_found)?;
    if decode_catalog_key(&key)?.1 != J_TYPE_INODE {
        return Err(not_found());
    }
    let inode = InodeVal::parse(&val)?;
    let Some(name) = name_for(&inode) else {
        return Ok((inode, None));
    };
    let mut wanted = Vec::with_capacity(name.len() + 1);
    wanted.extend_from_slice(name.as_bytes());
    wanted.push(0);
    // Xattr records follow in name order, as `compare_xattr_key` orders them.
    while let Some((key, val)) = cursor.next(reader, tree.cache, &compare_fn)? {
        match key
            .get(XATTR_KEY_NAME_OFFSET..)
            .unwrap_or(&[])
            .cmp(&wanted[..])
        {
            std::cmp::Ordering::Less => continue,
            std::cmp::Ordering::Equal => return Ok((inode, Some(parse_xattr_value(&val)?))),
            std::cmp::Ordering::Greater => break,
        }
    }
    Ok((inode, None))
}

/// Look up an inode record in the catalog B-tree.
pub fn lookup_inode<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    oid: u64,
) -> Result<InodeVal> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    lookup_inode_in(reader, tree, oid)
}

/// [`lookup_inode`] in `tree`.
pub(crate) fn lookup_inode_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
) -> Result<InodeVal> {
    let compare_fn = catalog_key(oid, J_TYPE_INODE);
    let val = tree.lookup(reader, &compare_fn)?;

    match val {
        Some(data) => InodeVal::parse(&data),
        None => Err(ApfsError::FileNotFound(format!("inode OID {}", oid))),
    }
}

/// Look up all file extent records for a given file OID (private_id).
pub fn lookup_extents<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    file_oid: u64,
) -> Result<Vec<FileExtentRecord>> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    lookup_extents_in(reader, tree, file_oid)
}

/// [`lookup_extents`] in `tree`.
pub(crate) fn lookup_extents_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    file_oid: u64,
) -> Result<Vec<FileExtentRecord>> {
    let compare_fn = catalog_key(file_oid, J_TYPE_FILE_EXTENT);
    let entries = tree.scan(reader, &compare_fn)?;

    let mut extents = Vec::new();
    for (key, val) in &entries {
        extents.push(FileExtentRecord {
            logical_addr: parse_file_extent_logical_addr(key)?,
            value: FileExtentVal::parse(val)?,
        });
    }

    Ok(extents)
}

/// Size of a `j_file_info_key_t`: a `j_key_t`, then `info_and_lba`.
const FILE_INFO_KEY_SIZE: usize = 16;

/// The raw file-info records of `obj_id`, in key order: `(info_and_lba,
/// value)`. Decoding is [`crate::filehash`]'s job.
pub(crate) fn lookup_file_info_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    obj_id: u64,
) -> Result<Vec<(u64, Vec<u8>)>> {
    let compare_fn = catalog_key(obj_id, J_TYPE_FILE_INFO);
    let entries = tree.scan(reader, &compare_fn)?;
    entries
        .into_iter()
        .map(|(key, val)| {
            if key.len() != FILE_INFO_KEY_SIZE {
                return Err(ApfsError::CorruptedData(format!(
                    "file info key for {obj_id} is {} bytes, expected {FILE_INFO_KEY_SIZE}",
                    key.len()
                )));
            }
            let mut word = [0u8; 8];
            word.copy_from_slice(&key[8..16]);
            Ok((u64::from_le_bytes(word), val))
        })
        .collect()
}

/// Order an on-disk xattr catalog key against the `(oid, name)` being searched for.
///
/// Catalog records sort by OID, then by record type, and xattr records then sort
/// by the NUL-terminated attribute name. The name is preceded in the key by a
/// `name_len` field, so the tie-break skips it rather than comparing key bytes
/// straight through.
fn compare_xattr_key(key: &[u8], oid: u64, name_with_nul: &[u8]) -> Result<std::cmp::Ordering> {
    Ok(match compare_key_to(key, oid, J_TYPE_XATTR)? {
        std::cmp::Ordering::Equal => key
            .get(XATTR_KEY_NAME_OFFSET..)
            .unwrap_or(&[])
            .cmp(name_with_nul),
        ord => ord,
    })
}

/// Where an extended attribute keeps its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XattrValue {
    /// The value is in the record itself.
    Embedded(Vec<u8>),
    /// The value is a data stream, addressed like file data. `obj_id` is the
    /// id its file extents are keyed by. Resource forks always take this form.
    DataStream { obj_id: u64, size: u64 },
}

impl XattrValue {
    /// The value of an embedded attribute; a data stream is `Unsupported`.
    pub(crate) fn into_embedded(self) -> Result<Vec<u8>> {
        match self {
            XattrValue::Embedded(data) => Ok(data),
            XattrValue::DataStream { .. } => Err(ApfsError::Unsupported(
                "xattr is stored as a data stream, not embedded in the record".into(),
            )),
        }
    }
}

/// Look up an extended attribute value for an inode.
///
/// Xattr catalog keys are `[obj_id_and_type u64][name_len u16][name\0]`, so
/// the lookup compares the OID/type first, then the NUL-terminated name.
///
/// Returns `None` when the inode carries no attribute of that name. Attributes
/// stored as a data stream are rejected with [`ApfsError::Unsupported`]; use
/// [`lookup_xattr_value`] to handle both forms.
pub fn lookup_xattr<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    oid: u64,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    lookup_xattr_in(reader, tree, oid, name)
}

/// [`lookup_xattr`] in `tree`.
pub(crate) fn lookup_xattr_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
    name: &str,
) -> Result<Option<Vec<u8>>> {
    lookup_xattr_value_in(reader, tree, oid, name)?
        .map(XattrValue::into_embedded)
        .transpose()
}

/// Look up an extended attribute, reporting whether its value is embedded or
/// held in a data stream.
pub fn lookup_xattr_value<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    oid: u64,
    name: &str,
) -> Result<Option<XattrValue>> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    lookup_xattr_value_in(reader, tree, oid, name)
}

/// [`lookup_xattr_value`] in `tree`.
pub(crate) fn lookup_xattr_value_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
    name: &str,
) -> Result<Option<XattrValue>> {
    let mut search_name = Vec::with_capacity(name.len() + 1);
    search_name.extend_from_slice(name.as_bytes());
    search_name.push(0);
    let compare_fn = |key: &[u8]| compare_xattr_key(key, oid, &search_name);
    let value = tree.lookup(reader, &compare_fn)?;

    match value {
        Some(value) => Ok(Some(parse_xattr_value(&value)?)),
        None => Ok(None),
    }
}

/// Names of every extended attribute on an inode, in on-disk order.
pub fn list_xattr_names<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    oid: u64,
) -> Result<Vec<String>> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    list_xattr_names_in(reader, tree, oid)
}

/// [`list_xattr_names`] in `tree`.
pub(crate) fn list_xattr_names_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
) -> Result<Vec<String>> {
    let compare_fn = catalog_key(oid, J_TYPE_XATTR);
    let records = tree.scan(reader, &compare_fn)?;

    let mut names = Vec::with_capacity(records.len());
    for (key, _) in records {
        let raw = key.get(XATTR_KEY_NAME_OFFSET..).ok_or_else(|| {
            ApfsError::CorruptedData(format!("xattr key for inode {oid} has no name field"))
        })?;
        let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
        names.push(String::from_utf8(raw.to_vec()).map_err(|e| {
            ApfsError::CorruptedData(format!("xattr name for inode {oid} is not UTF-8: {e}"))
        })?);
    }
    Ok(names)
}

/// Parse an xattr record value: `flags u16 | data_len u16 | data`.
///
/// A record flagged `XATTR_DATA_STREAM` carries a `j_xattr_dstream_t` in place
/// of the value — `xattr_obj_id u64` then a `j_dstream_t` opening with
/// `size u64`, both little-endian (Apple File System Reference, 2020-06-22,
/// "j_xattr_dstream_t" and "j_dstream_t"; same layout in apfs-fuse
/// `DiskStruct.h`).
fn parse_xattr_value(value: &[u8]) -> Result<XattrValue> {
    if value.len() < 4 {
        return Err(ApfsError::CorruptedData(format!(
            "xattr value too short: {} bytes",
            value.len()
        )));
    }
    let flags = u16::from_le_bytes([value[0], value[1]]);
    let data_len = u16::from_le_bytes([value[2], value[3]]) as usize;

    if flags & XATTR_DATA_STREAM != 0 {
        let xdata = value.get(4..4 + XATTR_DSTREAM_SIZE).ok_or_else(|| {
            ApfsError::CorruptedData(format!(
                "xattr data-stream reference truncated: {} bytes after the header",
                value.len().saturating_sub(4)
            ))
        })?;
        let field = |offset: usize| {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&xdata[offset..offset + 8]);
            u64::from_le_bytes(bytes)
        };
        return Ok(XattrValue::DataStream {
            obj_id: field(0),
            size: field(8),
        });
    }

    let end = value.len().min(4 + data_len);
    Ok(XattrValue::Embedded(value[4..end].to_vec()))
}

/// Order an on-disk catalog key against the `(oid, type)` being searched for.
///
/// An undecodable key fails the operation. Any ordering guessed for it would
/// steer the descent or end a scan on the damaged key, reporting records that
/// exist as absent. PROVISIONAL(anomaly-channel): fail now, degrade to a
/// reported miss once there is somewhere to report to.
fn compare_key_to(key: &[u8], oid: u64, j_type: u8) -> Result<std::cmp::Ordering> {
    let (key_oid, key_type) = decode_catalog_key(key)?;
    Ok(compare_catalog_keys(key_oid, key_type, oid, j_type))
}

/// Comparator selecting the record with this `(oid, type)`.
///
/// Used for both `btree_lookup`, which wants the single matching record, and
/// `btree_scan`, which reads the same ordering as a range and collects the run
/// of `Equal` keys.
fn catalog_key(oid: u64, j_type: u8) -> impl Fn(&[u8]) -> Result<std::cmp::Ordering> {
    move |key| compare_key_to(key, oid, j_type)
}

/// Resolve a path like "/Applications/Upscayl.app/Contents/Info.plist" to its (OID, InodeVal).
pub fn resolve_path<R: Read + Seek>(
    reader: &mut R,
    catalog_root: u64,
    omap_root: u64,
    block_size: u32,
    path: &str,
) -> Result<(u64, InodeVal)> {
    let mut cache = NodeCache::disabled();
    let tree = &mut CatalogTree::unsealed(catalog_root, omap_root, block_size, &mut cache);
    resolve_path_in(reader, tree, path)
}

/// [`resolve_path`] in `tree`.
pub(crate) fn resolve_path_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    path: &str,
) -> Result<(u64, InodeVal)> {
    let oid = resolve_oid_in(reader, tree, path)?;
    Ok((oid, lookup_inode_in(reader, tree, oid)?))
}

/// [`resolve_path_in`], plus the xattr `name_for` names for the inode, from
/// the same descent; see [`lookup_inode_and_xattr_in`]. If that fails, the
/// separate lookups run instead, with their own errors.
pub(crate) fn resolve_path_with_xattr_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    path: &str,
    name_for: impl Fn(&InodeVal) -> Option<&'static str>,
) -> Result<(u64, InodeVal, Option<XattrValue>)> {
    let oid = resolve_oid_in(reader, tree, path)?;
    let (inode, xattr) = lookup_inode_and_xattr_or_separate_in(reader, tree, oid, name_for)?;
    Ok((oid, inode, xattr))
}

/// [`resolve_path_with_xattr_in`] for an OID already in hand, such as a listed
/// entry's, so no name is involved.
pub(crate) fn resolve_oid_with_xattr_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
    name_for: impl Fn(&InodeVal) -> Option<&'static str>,
) -> Result<(u64, InodeVal, Option<XattrValue>)> {
    let (inode, xattr) = lookup_inode_and_xattr_or_separate_in(reader, tree, oid, name_for)?;
    Ok((oid, inode, xattr))
}

fn lookup_inode_and_xattr_or_separate_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    oid: u64,
    name_for: impl Fn(&InodeVal) -> Option<&'static str>,
) -> Result<(InodeVal, Option<XattrValue>)> {
    if let Ok(found) = lookup_inode_and_xattr_in(reader, tree, oid, &name_for) {
        return Ok(found);
    }
    let inode = lookup_inode_in(reader, tree, oid)?;
    let xattr = match name_for(&inode) {
        Some(name) => lookup_xattr_value_in(reader, tree, oid, name)?,
        None => None,
    };
    Ok((inode, xattr))
}

/// The OID `path` names, following its directory records from the root.
fn resolve_oid_in<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    path: &str,
) -> Result<u64> {
    let path = path.trim_matches('/');

    if path.is_empty() {
        return Ok(ROOT_DIR_RECORD);
    }

    let components: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut current_parent = ROOT_DIR_RECORD;

    for (i, component) in components.iter().enumerate() {
        // Look up the directory record for this component under current_parent
        let drec = lookup_drec(reader, tree, current_parent, component.as_bytes())?;

        if i == components.len() - 1 {
            return Ok(drec.file_id);
        }

        // Not the final component — it must be a directory
        if drec.file_type() != DT_DIR {
            return Err(ApfsError::NotADirectory(components[..=i].join("/")));
        }

        current_parent = drec.file_id;
    }

    unreachable!()
}

/// Look up a specific directory record by name under a parent OID.
///
/// `name` is compared with the stored bytes, not with a decoded string, so two
/// names that differ only in invalid UTF-8 stay distinct.
fn lookup_drec<R: Read + Seek>(
    reader: &mut R,
    tree: &mut CatalogTree<'_>,
    parent_oid: u64,
    name: &[u8],
) -> Result<DrecVal> {
    // Scan all DRECs for this parent and find the one with matching name
    let compare_fn = catalog_key(parent_oid, J_TYPE_DIR_REC);
    let entries = tree.scan(reader, &compare_fn)?;

    for (key, val) in &entries {
        if let Ok(entry_name) = drec_name_bytes(key)
            && entry_name == name
        {
            return DrecVal::parse(val);
        }
    }

    Err(ApfsError::FileNotFound(
        String::from_utf8_lossy(name).into_owned(),
    ))
}

/// Compare two catalog keys in APFS sort order: OID first, then type.
/// Returns the ordering of (oid_a, type_a) vs (oid_b, type_b).
///
/// Catalog records are deliberately *not* ordered by the packed
/// `obj_id_and_type` word they are stored in. The record type occupies the high
/// nibble, so ordering that word as an integer would sort by type before OID,
/// and comparing its bytes in place is wrong again because it is stored
/// little-endian. Decode with `decode_catalog_key` and order through this
/// function rather than touching the raw key bytes.
fn compare_catalog_keys(oid_a: u64, type_a: u8, oid_b: u64, type_b: u8) -> std::cmp::Ordering {
    match oid_a.cmp(&oid_b) {
        std::cmp::Ordering::Equal => type_a.cmp(&type_b),
        ord => ord,
    }
}

#[cfg(test)]
mod tests;
