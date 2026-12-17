//! APFS B-tree traversal.
//!
//! Crate-private on purpose. Both entry points take a comparator that has to
//! reproduce the tree's on-disk key ordering, and violating that does not fail
//! loudly: the descent follows the wrong child, or the scan stops early, and
//! the caller gets `Ok(None)` or a short result set that is indistinguishable
//! from a genuine absence.
//!
//! APFS makes the ordering easy to get wrong. `obj_id_and_type` packs the
//! record type into the high nibble but sorts by OID first, so it is ordered
//! neither as the integer it looks like nor as the little-endian bytes it is
//! stored as. A caller reasoning about that for themselves is a caller who can
//! silently lose records.
//!
//! So the contract stays inside the crate, where it has a handful of call sites
//! that are all checked against real images. Code outside should use the
//! higher-level readers — `ApfsVolume`, or the `catalog`, `omap` and
//! `superblock` helpers — which own their comparators so callers do not have to
//! think about ordering at all.

use byteorder::{LittleEndian, ReadBytesExt};
use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};
use std::sync::Arc;

use crate::error::{ApfsError, Result};
use crate::integrity::Seal;
use crate::object::{self, ObjectHeader};
use crate::omap;

mod cache;
pub(crate) use cache::NodeCache;

// B-tree node flags (`btn_flags`), Apple File System Reference 2020-06-22,
// "B-Tree Node Constants".
pub const BTNODE_ROOT: u16 = 0x0001;
pub const BTNODE_LEAF: u16 = 0x0002;
pub const BTNODE_FIXED_KV_SIZE: u16 = 0x0004;
/// "The B-tree node contains child hashes." Meaningless on a leaf. "If this
/// flag isn't set, the `binv_child_hash` field of `btn_index_node_val_t` is
/// unused."
pub const BTNODE_HASHED: u16 = 0x0008;
/// "The B-tree node is stored without an object header. [...] the `btn_o`
/// field of this instance of `btree_node_phys_t` is always zero." Such a node
/// has no Fletcher checksum.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "documents the format; a sealed tree is authenticated by hash whatever this says"
    )
)]
pub const BTNODE_NOHEADER: u16 = 0x0010;

// B-tree flags (`bt_flags` in `btree_info_fixed_t`), same reference,
// "B-Tree Flags"; linux-apfs-rw `apfs_raw.h` agrees on BTREE_PHYSICAL, which
// this crate used to define as 0x1 (BTREE_UINT64_KEYS).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "mirrors the on-disk layout; parsed and kept so the struct documents the format"
    )
)]
pub const BTREE_PHYSICAL: u32 = 0x0000_0010;
/// "The nonleaf nodes of this B-tree store a hash of their child nodes."
pub const BTREE_HASHED: u32 = 0x0000_0080;
/// "The nodes of this B-tree are stored without object headers."
pub const BTREE_NOHEADER: u32 = 0x0000_0100;

/// `BTREE_NODE_HASH_SIZE_MAX`: the reference sizes `binv_child_hash` at 64
/// bytes. Real sealed volumes store only the digest; see
/// [`BTreeNode::child_ref`].
const BTREE_NODE_HASH_SIZE_MAX: usize = 64;

/// B-tree node header — 56 bytes after the object header.
#[derive(Debug, Clone)]
#[expect(
    dead_code,
    reason = "mirrors the on-disk layout; parsed and kept so the struct documents the format"
)]
pub struct BTreeNodeHeader {
    pub btn_flags: u16,
    pub btn_level: u16,
    pub btn_nkeys: u32,
    pub btn_table_space_off: u16,
    pub btn_table_space_len: u16,
    pub btn_free_space_off: u16,
    pub btn_free_space_len: u16,
    pub btn_free_list_off: u16,
    pub btn_free_list_len: u16,
    pub btn_key_free_list_off: u16,
    pub btn_key_free_list_len: u16,
    pub btn_val_free_list_off: u16,
    pub btn_val_free_list_len: u16,
}

impl BTreeNodeHeader {
    pub const SIZE: usize = 24;

    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::SIZE {
            return Err(ApfsError::InvalidBTree(
                "btree node header too short".into(),
            ));
        }
        let mut cursor = Cursor::new(data);
        Ok(BTreeNodeHeader {
            btn_flags: cursor.read_u16::<LittleEndian>()?,
            btn_level: cursor.read_u16::<LittleEndian>()?,
            btn_nkeys: cursor.read_u32::<LittleEndian>()?,
            btn_table_space_off: cursor.read_u16::<LittleEndian>()?,
            btn_table_space_len: cursor.read_u16::<LittleEndian>()?,
            btn_free_space_off: cursor.read_u16::<LittleEndian>()?,
            btn_free_space_len: cursor.read_u16::<LittleEndian>()?,
            btn_free_list_off: cursor.read_u16::<LittleEndian>()?,
            btn_free_list_len: cursor.read_u16::<LittleEndian>()?,
            btn_key_free_list_off: cursor.read_u16::<LittleEndian>()?,
            btn_key_free_list_len: cursor.read_u16::<LittleEndian>()?,
            btn_val_free_list_off: cursor.read_u16::<LittleEndian>()?,
            btn_val_free_list_len: cursor.read_u16::<LittleEndian>()?,
        })
    }

    pub fn is_leaf(&self) -> bool {
        self.btn_flags & BTNODE_LEAF != 0
    }

    pub fn is_root(&self) -> bool {
        self.btn_flags & BTNODE_ROOT != 0
    }

    pub fn is_fixed_kv(&self) -> bool {
        self.btn_flags & BTNODE_FIXED_KV_SIZE != 0
    }

    pub fn is_hashed(&self) -> bool {
        self.btn_flags & BTNODE_HASHED != 0
    }
}

/// BTreeInfo — 40 bytes at the end of a root node (before the footer).
#[derive(Debug, Clone)]
#[expect(
    dead_code,
    reason = "mirrors the on-disk layout; parsed and kept so the struct documents the format"
)]
pub struct BTreeInfo {
    pub bt_fixed: BTreeInfoFixed,
    pub bt_longest_key: u32,
    pub bt_longest_val: u32,
    pub bt_key_count: u64,
    pub bt_node_count: u64,
}

#[derive(Debug, Clone)]
#[expect(
    dead_code,
    reason = "mirrors the on-disk layout; parsed and kept so the struct documents the format"
)]
pub struct BTreeInfoFixed {
    pub bt_flags: u32,
    pub bt_node_size: u32,
    pub bt_key_size: u32,
    pub bt_val_size: u32,
}

impl BTreeInfo {
    pub const SIZE: usize = 40;

    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < Self::SIZE {
            return Err(ApfsError::InvalidBTree("btree info too short".into()));
        }
        let mut cursor = Cursor::new(data);
        let bt_flags = cursor.read_u32::<LittleEndian>()?;
        let bt_node_size = cursor.read_u32::<LittleEndian>()?;
        let bt_key_size = cursor.read_u32::<LittleEndian>()?;
        let bt_val_size = cursor.read_u32::<LittleEndian>()?;
        let bt_longest_key = cursor.read_u32::<LittleEndian>()?;
        let bt_longest_val = cursor.read_u32::<LittleEndian>()?;
        let bt_key_count = cursor.read_u64::<LittleEndian>()?;
        let bt_node_count = cursor.read_u64::<LittleEndian>()?;

        Ok(BTreeInfo {
            bt_fixed: BTreeInfoFixed {
                bt_flags,
                bt_node_size,
                bt_key_size,
                bt_val_size,
            },
            bt_longest_key,
            bt_longest_val,
            bt_key_count,
            bt_node_count,
        })
    }
}

/// A Table of Contents entry (fixed-size KV: 4 bytes, variable-size: 8 bytes)
#[derive(Debug, Clone)]
pub struct TocEntry {
    pub key_off: u16,
    pub key_len: u16, // 0 for fixed-size KV
    pub val_off: u16,
    pub val_len: u16, // 0 for fixed-size KV
}

/// A parsed APFS B-tree node with extracted key-value pairs.
pub struct BTreeNode {
    pub header: ObjectHeader,
    pub node_header: BTreeNodeHeader,
    pub toc: Vec<TocEntry>,
    pub block_data: Vec<u8>,
    pub key_area_off: usize, // Absolute offset within block_data where key area starts
    pub val_area_end: usize, // Absolute offset within block_data where val area ends
    pub info: Option<BTreeInfo>,
}

impl BTreeNode {
    /// Parse a B-tree node from a raw block.
    pub fn parse(block: &[u8]) -> Result<Self> {
        let header = ObjectHeader::parse(block)?;
        let node_header = BTreeNodeHeader::parse(&block[ObjectHeader::SIZE..])?;

        let fixed_kv = node_header.is_fixed_kv();

        // Every offset below is derived from untrusted on-disk u16 fields, and
        // this block is not guaranteed to be a B-tree node: object::read_object
        // verifies the Fletcher checksum but not the object type, so a stale or
        // foreign pointer (a volume's own OMAP can outlive the node it mapped)
        // delivers a checksummed block of some other type here. Each offset is
        // therefore range-checked and must fail with an error, never panic.

        // A root node ends with a 40-byte BTreeInfo footer; the value area ends
        // in front of it. A block too small to hold the footer is not a node.
        let val_area_end = if node_header.is_root() {
            block.len().checked_sub(BTreeInfo::SIZE).ok_or_else(|| {
                ApfsError::InvalidBTree(format!(
                    "root node too small for btree info: {} bytes",
                    block.len()
                ))
            })?
        } else {
            block.len()
        };

        // Parse BTreeInfo if this is a root node (it sits at val_area_end).
        let info = if node_header.is_root() {
            Some(BTreeInfo::parse(&block[val_area_end..])?)
        } else {
            None
        };

        let toc_start =
            ObjectHeader::SIZE + BTreeNodeHeader::SIZE + node_header.btn_table_space_off as usize;
        // Key area starts right after the table space.
        let key_area_off = toc_start + node_header.btn_table_space_len as usize;
        if toc_start > block.len() || key_area_off > block.len() {
            return Err(ApfsError::InvalidBTree(format!(
                "btree node table space out of bounds: toc_start={toc_start}, \
                 key_area_off={key_area_off}, block_size={}",
                block.len()
            )));
        }

        // Do not let btn_nkeys size the allocation: a u32 count would ask for
        // tens of gigabytes and abort before any read. Each TOC entry occupies
        // at least 4 bytes on disk, so the real count cannot exceed
        // block_size / 4; the read loop still fails cleanly if the block runs
        // out of TOC bytes before btn_nkeys entries.
        let toc_capacity = (node_header.btn_nkeys as usize).min(block.len() / 4);
        let mut toc = Vec::with_capacity(toc_capacity);
        let mut cursor = Cursor::new(&block[toc_start..]);

        for _ in 0..node_header.btn_nkeys {
            if fixed_kv {
                let key_off = cursor.read_u16::<LittleEndian>()?;
                let val_off = cursor.read_u16::<LittleEndian>()?;
                toc.push(TocEntry {
                    key_off,
                    key_len: 0,
                    val_off,
                    val_len: 0,
                });
            } else {
                let key_off = cursor.read_u16::<LittleEndian>()?;
                let key_len = cursor.read_u16::<LittleEndian>()?;
                let val_off = cursor.read_u16::<LittleEndian>()?;
                let val_len = cursor.read_u16::<LittleEndian>()?;
                toc.push(TocEntry {
                    key_off,
                    key_len,
                    val_off,
                    val_len,
                });
            }
        }

        Ok(BTreeNode {
            header,
            node_header,
            toc,
            block_data: block.to_vec(),
            key_area_off,
            val_area_end,
            info,
        })
    }

    /// Get the key bytes for a given TOC index.
    pub fn key(&self, index: usize, fixed_key_size: u32) -> Result<&[u8]> {
        let entry = &self.toc[index];
        let start = self.key_area_off + entry.key_off as usize;
        let len = if self.node_header.is_fixed_kv() {
            fixed_key_size as usize
        } else {
            entry.key_len as usize
        };
        let end = start + len;
        if end > self.block_data.len() {
            return Err(ApfsError::InvalidBTree(format!(
                "key out of bounds: start={}, len={}, block_size={}",
                start,
                len,
                self.block_data.len()
            )));
        }
        Ok(&self.block_data[start..end])
    }

    /// Get the value bytes for a given TOC index.
    ///
    /// val_off is an offset from val_area_end to the START of the value data.
    /// i.e., value bytes are at block_data[val_area_end - val_off .. val_area_end - val_off + len].
    ///
    /// For internal (non-leaf) nodes, the value is always an oid_t (u64, 8 bytes).
    pub fn value(&self, index: usize, fixed_val_size: u32) -> Result<&[u8]> {
        let entry = &self.toc[index];
        let len = if !self.node_header.is_leaf() {
            // Internal node values are always an oid_t (8 bytes)
            8
        } else if self.node_header.is_fixed_kv() {
            fixed_val_size as usize
        } else {
            entry.val_len as usize
        };
        self.value_bytes(index, len)
    }

    /// The `len` value bytes of TOC entry `index`, bounds-checked.
    fn value_bytes(&self, index: usize, len: usize) -> Result<&[u8]> {
        let entry = &self.toc[index];
        let val_off = entry.val_off as usize;
        // val_off is measured back from val_area_end; an oversized offset would
        // underflow. Fail closed rather than panic (and keep debug and release
        // in step — release would otherwise wrap and reject it one check later).
        let start = self.val_area_end.checked_sub(val_off).ok_or_else(|| {
            ApfsError::InvalidBTree(format!(
                "value offset {} exceeds value area end {}",
                val_off, self.val_area_end
            ))
        })?;
        let end = start + len;
        if end > self.block_data.len() || start < self.key_area_off {
            return Err(ApfsError::InvalidBTree(format!(
                "value out of bounds: start={}, len={}, val_area_end={}, block_size={}",
                start,
                len,
                self.val_area_end,
                self.block_data.len()
            )));
        }
        Ok(&self.block_data[start..end])
    }

    /// For index nodes, get the child OID at a given index.
    /// The value for index nodes is always an oid_t (u64, 8 bytes).
    pub fn child_oid(&self, index: usize) -> Result<u64> {
        let val = self.value(index, 8)?;
        if val.len() < 8 {
            return Err(ApfsError::InvalidBTree("child oid too short".into()));
        }
        Ok(u64::from_le_bytes([
            val[0], val[1], val[2], val[3], val[4], val[5], val[6], val[7],
        ]))
    }

    /// The child an index entry points at, and the hash it records for that
    /// child when the tree is sealed.
    ///
    /// Without a seal this is [`Self::child_oid`]. With one, the value is a
    /// `btn_index_node_val_t { oid_t binv_child_oid; uint8_t
    /// binv_child_hash[BTREE_NODE_HASH_SIZE_MAX]; }` (reference,
    /// "btn_index_node_val_t"). Two departures from the reference text, both
    /// as linux-apfs-rw reads it and as both real cryptexes store it:
    ///
    /// - The value is `8 + digest size` bytes, 40 for SHA-256, not 72.
    ///   linux-apfs-rw sizes `binv_child_hash` at `APFS_HASH_CCSHA256_SIZE`
    ///   ("The reference seems to be wrong about the hash size") and rejects
    ///   any other length (`apfs_child_from_query`). The reference's 72-byte
    ///   form is accepted too, its tail being padding.
    /// - `binv_child_oid` is relative to the tree's own virtual OID:
    ///   `*child = le64_to_cpu(index_val->binv_child_oid) +
    ///   apfs_catalog_base_oid(query);` where the base is the root node's OID.
    pub(crate) fn child_ref(&self, index: usize, seal: Option<&Seal>) -> Result<ChildRef<'_>> {
        let Some(seal) = seal else {
            return Ok(ChildRef {
                oid: self.child_oid(index)?,
                hash: None,
            });
        };
        if !self.node_header.is_hashed() {
            // The reference requires BTNODE_HASHED on every nonroot node of a
            // sealed volume's tree. Without it there is no hash to check the
            // child against, so the child cannot be read verified.
            return Err(ApfsError::CorruptedData(
                "index node of a sealed tree is not hashed".into(),
            ));
        }
        if self.node_header.is_fixed_kv() {
            // Not seen on a real volume: the hashed catalog has variable-size
            // keys, so the TOC records each value's length. A fixed-size
            // hashed index node would need the length from elsewhere.
            return Err(ApfsError::Unsupported(
                "hashed index node with fixed-size values".into(),
            ));
        }
        let digest = seal.hash.size();
        let len = self.toc[index].val_len as usize;
        if len != 8 + digest && len != 8 + BTREE_NODE_HASH_SIZE_MAX {
            return Err(ApfsError::InvalidBTree(format!(
                "hashed index value is {len} bytes, expected {}",
                8 + digest
            )));
        }
        let val = self.value_bytes(index, len)?;
        let (oid, hash) = val.split_at(8);
        let relative = u64::from_le_bytes([
            oid[0], oid[1], oid[2], oid[3], oid[4], oid[5], oid[6], oid[7],
        ]);
        let oid = relative.checked_add(seal.base_oid).ok_or_else(|| {
            ApfsError::InvalidBTree(format!(
                "child OID {relative} overflows past base OID {}",
                seal.base_oid
            ))
        })?;
        Ok(ChildRef {
            oid,
            hash: Some(&hash[..digest]),
        })
    }
}

/// An index entry's child: its OID and, in a sealed tree, its expected hash.
pub(crate) struct ChildRef<'a> {
    pub(crate) oid: u64,
    pub(crate) hash: Option<&'a [u8]>,
}

/// Deepest B-tree level accepted. Real APFS trees are a handful of levels deep;
/// the bound keeps a crafted tree from driving the recursive descent deep
/// enough to overflow the stack, which `catch_unwind` cannot intercept.
pub(crate) const MAX_BTREE_DEPTH: u16 = 16;

/// Reject a node whose level is implausible or disagrees with its leaf flag.
///
/// A leaf sits at level 0 and nothing else does. Checking that, plus requiring
/// each child to sit exactly one level below its parent (see [`check_child`]),
/// makes every descent strictly decreasing, so a node that points back at
/// itself or an ancestor fails here instead of recursing forever.
fn check_node_level(node: &BTreeNode) -> Result<()> {
    let header = &node.node_header;
    if header.btn_level >= MAX_BTREE_DEPTH {
        return Err(ApfsError::InvalidBTree(format!(
            "node level {} exceeds the {MAX_BTREE_DEPTH}-level limit",
            header.btn_level
        )));
    }
    if header.is_leaf() != (header.btn_level == 0) {
        return Err(ApfsError::InvalidBTree(format!(
            "node level {} disagrees with its leaf flag",
            header.btn_level
        )));
    }
    Ok(())
}

/// Read, parse and validate the child `child` of `parent`.
fn read_child<R: Read + Seek>(
    reader: &mut R,
    cache: &mut NodeCache,
    parent: &BTreeNode,
    child: &ChildRef<'_>,
    params: &BTreeParams,
) -> Result<(u64, Arc<BTreeNode>)> {
    let child_block = resolve_child_oid(
        reader,
        cache,
        child.oid,
        params.block_size,
        params.omap_root,
    )?;
    let child = read_node(reader, cache, child_block, params, child.hash)?;
    check_node_level(&child)?;
    if child.node_header.btn_level + 1 != parent.node_header.btn_level {
        return Err(ApfsError::InvalidBTree(format!(
            "child at block {child_block} has level {}, expected {}",
            child.node_header.btn_level,
            parent.node_header.btn_level - 1
        )));
    }
    Ok((child_block, child))
}

/// Tree-shape constants passed through recursive B-tree traversal.
struct BTreeParams<'a> {
    block_size: u32,
    fixed_key_size: u32,
    fixed_val_size: u32,
    omap_root: Option<u64>,
    /// When set, every node must be a physical B-tree node object of this
    /// subtype; see [`read_node`].
    subtype: Option<u32>,
    /// Set for a sealed volume's catalog, whose nodes are authenticated by
    /// hash instead of Fletcher checksum; see [`read_node`].
    seal: Option<&'a Seal>,
}

/// Count a node block read, for benchmarks; a no-op in default builds.
#[inline(always)]
fn count_node_read() {
    #[cfg(any(test, apfs_stats))]
    crate::stats::count_node_read();
}

/// Count a node block hashed against a seal; a no-op in default builds.
#[inline(always)]
fn count_node_hash() {
    #[cfg(any(test, apfs_stats))]
    crate::stats::count_node_hash();
}

/// Read a node block, verify its checksum and parse it.
///
/// With `params.subtype` set, the object header must also say this is a
/// physical B-tree node (`OBJECT_TYPE_BTREE` or `OBJECT_TYPE_BTREE_NODE`) of
/// that subtype. A physical tree's child pointers are raw block numbers, so
/// without this check a stray pointer at any checksummed object (a volume
/// superblock, an OMAP node) would be parsed as part of the tree.
///
/// With `params.seal` set, the node is a sealed catalog node: stored without
/// an object header (`BTNODE_NOHEADER`, so "`btn_o` [...] is always zero" and
/// there is no Fletcher checksum to verify), and authenticated instead by
/// `expected_hash`, which its parent's index value or, for the root, the
/// integrity metadata records. The reference: "To compute the hash, use the
/// entire child node object as the input for the hash algorithm specified for
/// this tree." The whole block must match before any of it is parsed. A
/// sealed node without an expected hash is an internal error, never a reason
/// to read it unverified.
///
/// Verified nodes are served from and added to `cache`; see [`cache`] for why
/// a hit is checked exactly as a fresh read would be, and why a node read
/// with seal verification off is never cached.
fn read_node<R: Read + Seek>(
    reader: &mut R,
    cache: &mut NodeCache,
    block: u64,
    params: &BTreeParams,
    expected_hash: Option<&[u8]>,
) -> Result<Arc<BTreeNode>> {
    if let Some(seal) = params.seal {
        let expected = expected_hash.ok_or_else(|| {
            ApfsError::InvalidBTree(format!("no hash to verify sealed node at block {block}"))
        })?;
        if let Some((node, digest)) = cache.get_hashed(block, seal.hash) {
            seal.check_digest(block, digest, expected)?;
            return Ok(node);
        }
        let data = object::read_block(reader, block, params.block_size)?;
        count_node_read();
        if seal.verify {
            count_node_hash();
        }
        let digest = seal.verify_node(block, &data, expected)?;
        let node = Arc::new(BTreeNode::parse(&data)?);
        if let Some(digest) = digest {
            cache.insert_hashed(block, seal.hash, digest, Arc::clone(&node));
        }
        return Ok(node);
    }
    let node = match cache.get_checksummed(block) {
        Some(node) => node,
        None => {
            let (header, data) = object::read_object(reader, block, params.block_size)?;
            count_node_read();
            check_subtype(&header, block, params)?;
            let node = Arc::new(BTreeNode::parse(&data)?);
            cache.insert_checksummed(block, Arc::clone(&node));
            node
        }
    };
    // Checked on every use, not only when read: the cache holds a node for
    // its checksum alone, and one tree's node may be a stray pointer's
    // target in another.
    check_subtype(&node.header, block, params)?;
    Ok(node)
}

/// With `params.subtype` set, require a physical B-tree node of that subtype;
/// see [`read_node`].
fn check_subtype(header: &ObjectHeader, block: u64, params: &BTreeParams) -> Result<()> {
    if let Some(subtype) = params.subtype {
        let ty = header.object_type();
        if !header.is_physical()
            || !(ty == object::OBJECT_TYPE_BTREE || ty == object::OBJECT_TYPE_BTREE_NODE)
            || header.subtype != subtype
        {
            return Err(ApfsError::InvalidBTree(format!(
                "block {block} is not a physical B-tree node of subtype {subtype:#x} \
                 (type {:#x}, subtype {:#x})",
                header.type_and_flags, header.subtype
            )));
        }
    }
    Ok(())
}

/// Read and check a tree's root node, and settle the fixed key and value
/// sizes: the root's BTreeInfo wins over the caller's defaults when it records
/// them.
fn read_root<'a, R: Read + Seek>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    mut params: BTreeParams<'a>,
) -> Result<(Arc<BTreeNode>, BTreeParams<'a>)> {
    let root_hash = params.seal.map(|seal| seal.root_hash.as_slice());
    let node = read_node(reader, cache, root_block, &params, root_hash)?;
    // Reference, "Sealed Volumes": on a sealed volume "The BTREE_HASHED and
    // BTREE_NOHEADER flags are set on the B-tree object that stores the
    // volume's file system." The root is already authenticated here, so a
    // root without them is a genuine sealed tree in a form this reader does
    // not know, not damage.
    if params.seal.is_some() {
        let flags = node.info.as_ref().map_or(0, |info| info.bt_fixed.bt_flags);
        if flags & (BTREE_HASHED | BTREE_NOHEADER) != BTREE_HASHED | BTREE_NOHEADER {
            return Err(ApfsError::Unsupported(format!(
                "sealed catalog root has B-tree flags {flags:#x}, \
                 without BTREE_HASHED and BTREE_NOHEADER"
            )));
        }
    }
    if let Some(ref info) = node.info {
        if info.bt_fixed.bt_key_size > 0 {
            params.fixed_key_size = info.bt_fixed.bt_key_size;
        }
        if info.bt_fixed.bt_val_size > 0 {
            params.fixed_val_size = info.bt_fixed.bt_val_size;
        }
    }
    check_node_level(&node)?;
    Ok((node, params))
}

/// Resolve a child OID to a physical block number.
/// If `omap_root` is Some, the OID is virtual and needs OMAP resolution.
/// If `omap_root` is None, the OID is already a physical block number.
fn resolve_child_oid<R: Read + Seek>(
    reader: &mut R,
    cache: &mut NodeCache,
    child_oid: u64,
    block_size: u32,
    omap_root: Option<u64>,
) -> Result<u64> {
    match omap_root {
        Some(omap) => omap::omap_lookup_in(reader, cache, omap, block_size, child_oid),
        None => Ok(child_oid),
    }
}

/// Look up a key in a B-tree.
///
/// `compare_fn` takes key bytes and returns Ordering of the node key relative to the search key:
/// - Less: node key < search key
/// - Equal: match
/// - Greater: node key > search key
///
/// `compare_fn` must reproduce the tree's on-disk ordering, and is not an
/// equality test. Internal nodes hold separator keys that never equal the
/// search key, so the descent picks the last separator ordering `Less` or
/// `Equal` and follows its child pointer; a predicate that only recognises
/// matches gives the descent no direction. Leaf scans stop at the first key
/// ordering `Greater`, on the assumption that the search key would already
/// have appeared. A comparator that disagrees with the on-disk order therefore
/// does not merely slow the lookup down — it returns `Ok(None)` for keys that
/// are present, with no error to distinguish that from a genuine miss.
///
/// `omap_root`: Some(block) for virtual B-trees (catalog), None for physical (OMAP).
///
/// Returns the raw value bytes if found.
#[expect(
    clippy::too_many_arguments,
    reason = "crate-private; each argument is one property of the tree being read"
)]
pub fn btree_lookup<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    fixed_key_size: u32,
    fixed_val_size: u32,
    compare_fn: &F,
    omap_root: Option<u64>,
) -> Result<Option<Vec<u8>>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let params = BTreeParams {
        block_size,
        fixed_key_size,
        fixed_val_size,
        omap_root,
        subtype: None,
        seal: None,
    };
    let (node, params) = read_root(reader, cache, root_block, params)?;
    btree_lookup_node(reader, cache, &node, &params, compare_fn)
}

/// Debug-only check that `compare_fn` agrees with the node's on-disk key order.
///
/// Stored keys ascend, so comparing each of them against one fixed search key
/// must produce a non-decreasing run of `Less`, then `Equal`, then `Greater`.
/// An inversion proves the comparator orders keys differently than the tree
/// does, which makes both the leaf scan's early exit and the descent's choice
/// of child unsound: the lookup reports a miss for a key that is present, with
/// nothing to distinguish that from a genuine absence.
///
/// A node whose keys are stored out of order produces the same inversion, and
/// that is untrusted input rather than a programming error, so it is reported
/// as [`ApfsError::InvalidBTree`] instead of asserted.
#[cfg(debug_assertions)]
fn debug_assert_comparator_matches_node_order<F>(
    node: &BTreeNode,
    params: &BTreeParams,
    compare_fn: &F,
) -> Result<()>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let mut prev: Option<(usize, std::cmp::Ordering)> = None;
    for i in 0..node.node_header.btn_nkeys as usize {
        let ord = compare_fn(node.key(i, params.fixed_key_size)?)?;
        if let Some((prev_i, prev_ord)) = prev
            && ord < prev_ord
        {
            return Err(ApfsError::InvalidBTree(format!(
                "keys out of order: key {prev_i} orders {prev_ord:?} against the search key \
                 but key {i} orders {ord:?}"
            )));
        }
        prev = Some((i, ord));
    }
    Ok(())
}

fn btree_lookup_node<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    node: &BTreeNode,
    params: &BTreeParams,
    compare_fn: &F,
) -> Result<Option<Vec<u8>>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    #[cfg(debug_assertions)]
    debug_assert_comparator_matches_node_order(node, params, compare_fn)?;

    if node.node_header.is_leaf() {
        // Search leaf for exact match
        for i in 0..node.node_header.btn_nkeys as usize {
            let key = node.key(i, params.fixed_key_size)?;
            match compare_fn(key)? {
                std::cmp::Ordering::Equal => {
                    let val = node.value(i, params.fixed_val_size)?;
                    return Ok(Some(val.to_vec()));
                }
                std::cmp::Ordering::Greater => return Ok(None),
                std::cmp::Ordering::Less => continue,
            }
        }
        Ok(None)
    } else {
        // Internal node: find the last key <= search key, follow child pointer
        let mut child_idx: Option<usize> = None;

        for i in 0..node.node_header.btn_nkeys as usize {
            let key = node.key(i, params.fixed_key_size)?;
            match compare_fn(key)? {
                std::cmp::Ordering::Less | std::cmp::Ordering::Equal => {
                    child_idx = Some(i);
                }
                std::cmp::Ordering::Greater => break,
            }
        }

        let child_idx = match child_idx {
            Some(i) => i,
            None => return Ok(None),
        };

        let child = node.child_ref(child_idx, params.seal)?;
        let (_, child_node) = read_child(reader, cache, node, &child, params)?;

        btree_lookup_node(reader, cache, &child_node, params, compare_fn)
    }
}

/// Scan a B-tree, collecting every key-value pair whose key orders `Equal`.
///
/// `compare_fn` is the same comparator [`btree_lookup`] takes, and carries the
/// same contract: it must reproduce the tree's on-disk ordering. The scan reads
/// it as a range — `Less` is before the range, `Equal` is in it, and `Greater`
/// ends the scan — so a comparator that disagrees with the on-disk order
/// silently truncates the results.
///
/// `omap_root`: Some(block) for virtual B-trees, None for physical.
#[expect(
    clippy::too_many_arguments,
    reason = "crate-private; each argument is one property of the tree being read"
)]
pub fn btree_scan<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    fixed_key_size: u32,
    fixed_val_size: u32,
    compare_fn: &F,
    omap_root: Option<u64>,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let params = BTreeParams {
        block_size,
        fixed_key_size,
        fixed_val_size,
        omap_root,
        subtype: None,
        seal: None,
    };
    scan_tree(reader, cache, root_block, params, compare_fn)
}

/// [`btree_scan`] over a physical tree whose every node must be a B-tree node
/// object of `subtype`. Same comparator contract.
#[expect(
    clippy::too_many_arguments,
    reason = "crate-private; each argument is one property of the tree being read"
)]
pub fn btree_scan_physical<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    fixed_key_size: u32,
    fixed_val_size: u32,
    compare_fn: &F,
    subtype: u32,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let params = BTreeParams {
        block_size,
        fixed_key_size,
        fixed_val_size,
        omap_root: None,
        subtype: Some(subtype),
        seal: None,
    };
    scan_tree(reader, cache, root_block, params, compare_fn)
}

/// Parameters for a sealed volume's catalog: variable-size keys and values,
/// virtual child OIDs resolved through `omap_root`, every node verified
/// against `seal`.
fn sealed_params(block_size: u32, omap_root: u64, seal: &Seal) -> BTreeParams<'_> {
    BTreeParams {
        block_size,
        fixed_key_size: 0,
        fixed_val_size: 0,
        omap_root: Some(omap_root),
        subtype: None,
        seal: Some(seal),
    }
}

/// [`btree_lookup`] over a sealed volume's catalog, every node on the path
/// verified by hash; see [`read_node`]. Same comparator contract.
pub(crate) fn btree_lookup_sealed<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    compare_fn: &F,
    omap_root: u64,
    seal: &Seal,
) -> Result<Option<Vec<u8>>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let params = sealed_params(block_size, omap_root, seal);
    let (node, params) = read_root(reader, cache, root_block, params)?;
    btree_lookup_node(reader, cache, &node, &params, compare_fn)
}

/// [`btree_scan`] over a sealed volume's catalog, every node visited
/// verified by hash; see [`read_node`]. Same comparator contract.
pub(crate) fn btree_scan_sealed<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    compare_fn: &F,
    omap_root: u64,
    seal: &Seal,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    scan_tree(
        reader,
        cache,
        root_block,
        sealed_params(block_size, omap_root, seal),
        compare_fn,
    )
}

fn scan_tree<R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    params: BTreeParams,
    compare_fn: &F,
) -> Result<Vec<(Vec<u8>, Vec<u8>)>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let mut cursor = RangeCursor::seek(reader, cache, root_block, params, compare_fn, None)?;
    let mut results = Vec::new();
    while let Some(record) = cursor.next(reader, cache, compare_fn)? {
        results.push(record);
    }
    Ok(results)
}

/// A predicate on a key, for [`RangeCursor::seek`]'s `is_least`.
pub(crate) type KeyTest = dyn Fn(&[u8]) -> Result<bool>;

/// A cursor over the records a comparator orders `Equal`, in key order.
///
/// [`RangeCursor::seek`] makes one root-to-leaf descent, through the child
/// of the last separator ordering `Less` at each level (a separator ordering
/// `Equal` may have matching keys just before it, in the previous child), so
/// no node left of the range is read. [`RangeCursor::next`] then walks
/// forward. APFS leaves have no sibling pointers, so when a leaf runs out the
/// cursor unwinds to the nearest ancestor with a child left, steps to that
/// child and descends its leftmost path. A range that straddles a leaf
/// boundary, or several, is read whole, never cut short at the end of the
/// first leaf.
///
/// The comparator carries [`btree_lookup`]'s contract, read as a range:
/// `Less` before it, `Equal` in it, `Greater` past it. The cursor stops at the
/// first record ordering `Greater`, and does not descend into a child whose
/// separator already orders `Greater`, so a range costs one descent plus the
/// nodes holding it.
pub(crate) struct RangeCursor<'a> {
    params: BTreeParams<'a>,
    /// The nodes from the root to the current leaf. In a leaf the index is
    /// the next record to return; in an index node it is the child the path
    /// continues through.
    path: Vec<(Arc<BTreeNode>, usize)>,
    /// Every node this cursor has entered; see [`RangeCursor::enter`].
    visited: HashSet<u64>,
    done: bool,
}

impl<'a> RangeCursor<'a> {
    /// Descend from the root to the leaf that can hold the start of the
    /// range.
    ///
    /// `is_least`, when given, recognises the least key the range can hold.
    /// A separator that is that key starts a child holding the range's first
    /// record, and everything before it orders `Less`, so the descent goes
    /// straight there instead of through the previous child. Without it a
    /// separator ordering `Equal` may have matching keys before it, and the
    /// previous child has to be read.
    fn seek<R: Read + Seek, F>(
        reader: &mut R,
        cache: &mut NodeCache,
        root_block: u64,
        params: BTreeParams<'a>,
        compare_fn: &F,
        is_least: Option<&KeyTest>,
    ) -> Result<Self>
    where
        F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
    {
        let (root, params) = read_root(reader, cache, root_block, params)?;
        let mut cursor = RangeCursor {
            params,
            path: Vec::new(),
            visited: HashSet::from([root_block]),
            done: false,
        };
        let mut node = root;
        loop {
            #[cfg(debug_assertions)]
            debug_assert_comparator_matches_node_order(&node, &cursor.params, compare_fn)?;
            if node.node_header.is_leaf() {
                cursor.path.push((node, 0));
                return Ok(cursor);
            }
            let nkeys = node.node_header.btn_nkeys as usize;
            let mut first = 0;
            for i in 0..nkeys {
                let key = node.key(i, cursor.params.fixed_key_size)?;
                match compare_fn(key)? {
                    std::cmp::Ordering::Less => first = i,
                    _ => {
                        if i > 0 && is_least.map_or(Ok(false), |is_least| is_least(key))? {
                            first = i;
                        }
                        break;
                    }
                }
            }
            // No children, or the first is already past the range: nothing
            // matches.
            if nkeys == 0
                || compare_fn(node.key(first, cursor.params.fixed_key_size)?)?
                    == std::cmp::Ordering::Greater
            {
                cursor.done = true;
                return Ok(cursor);
            }
            let child = cursor.enter(reader, cache, &node, first)?;
            cursor.path.push((node, first));
            node = child;
        }
    }

    /// Read child `index` of `parent`.
    ///
    /// A valid tree reaches each node once. A node reached twice means
    /// several pointers share a subtree, and a scan would collect its records
    /// once per pointer: a small crafted tree could multiply a leaf into
    /// gigabytes of results.
    fn enter<R: Read + Seek>(
        &mut self,
        reader: &mut R,
        cache: &mut NodeCache,
        parent: &BTreeNode,
        index: usize,
    ) -> Result<Arc<BTreeNode>> {
        let child = parent.child_ref(index, self.params.seal)?;
        let (child_block, child_node) = read_child(reader, cache, parent, &child, &self.params)?;
        if !self.visited.insert(child_block) {
            return Err(ApfsError::InvalidBTree(format!(
                "node at block {child_block} is reachable from more than one parent"
            )));
        }
        Ok(child_node)
    }

    /// The next record in the range, or `None` once past it.
    pub(crate) fn next<R: Read + Seek, F>(
        &mut self,
        reader: &mut R,
        cache: &mut NodeCache,
        compare_fn: &F,
    ) -> Result<Option<(Vec<u8>, Vec<u8>)>>
    where
        F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
    {
        while !self.done {
            let Some((node, index)) = self.path.last_mut() else {
                // Unwound past the root: the tree is exhausted.
                self.done = true;
                break;
            };
            let node = Arc::clone(node);
            let nkeys = node.node_header.btn_nkeys as usize;
            if node.node_header.is_leaf() {
                if *index >= nkeys {
                    self.path.pop();
                    continue;
                }
                let i = *index;
                *index += 1;
                let key = node.key(i, self.params.fixed_key_size)?;
                match compare_fn(key)? {
                    std::cmp::Ordering::Less => {}
                    std::cmp::Ordering::Equal => {
                        let val = node.value(i, self.params.fixed_val_size)?;
                        return Ok(Some((key.to_vec(), val.to_vec())));
                    }
                    std::cmp::Ordering::Greater => self.done = true,
                }
                continue;
            }
            // An index node whose current child is finished: step to the
            // next child, unless there is none or it lies past the range.
            *index += 1;
            let i = *index;
            if i >= nkeys {
                self.path.pop();
                continue;
            }
            if compare_fn(node.key(i, self.params.fixed_key_size)?)? == std::cmp::Ordering::Greater
            {
                self.done = true;
                continue;
            }
            // Descend the new child's leftmost path to a leaf.
            let mut child = self.enter(reader, cache, &node, i)?;
            loop {
                #[cfg(debug_assertions)]
                debug_assert_comparator_matches_node_order(&child, &self.params, compare_fn)?;
                if child.node_header.is_leaf() || child.node_header.btn_nkeys == 0 {
                    self.path.push((child, 0));
                    break;
                }
                let grandchild = self.enter(reader, cache, &child, 0)?;
                self.path.push((child, 0));
                child = grandchild;
            }
        }
        Ok(None)
    }
}

/// A [`RangeCursor`] over a catalog, sealed or not: variable-size keys and
/// values, child OIDs resolved through `omap_root`. `is_least` is as for
/// [`RangeCursor::seek`].
#[expect(
    clippy::too_many_arguments,
    reason = "crate-private; each argument is one property of the tree being read"
)]
pub(crate) fn catalog_cursor<'a, R: Read + Seek, F>(
    reader: &mut R,
    cache: &mut NodeCache,
    root_block: u64,
    block_size: u32,
    omap_root: u64,
    seal: Option<&'a Seal>,
    compare_fn: &F,
    is_least: Option<&KeyTest>,
) -> Result<RangeCursor<'a>>
where
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    let params = match seal {
        Some(seal) => sealed_params(block_size, omap_root, seal),
        None => BTreeParams {
            block_size,
            fixed_key_size: 0,
            fixed_val_size: 0,
            omap_root: Some(omap_root),
            subtype: None,
            seal: None,
        },
    };
    RangeCursor::seek(reader, cache, root_block, params, compare_fn, is_least)
}

#[cfg(test)]
mod tests;
