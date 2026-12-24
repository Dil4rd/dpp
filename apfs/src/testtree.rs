//! Test-only builder for multi-level B-trees and catalogs.
//!
//! Lays sorted records out as checksummed 4 KiB nodes, bottom-up: leaves of
//! at most `per_node` records, then index levels whose entries are each
//! child's first key and a pointer to it. Big enough trees to show how many
//! nodes a lookup or scan reads, which the few-hundred-entry fixtures cannot.
//!
//! The catalog is a virtual tree: every child pointer is an OID, resolved
//! through an object map built alongside it, as on a real volume.

use crate::btree::{BTNODE_FIXED_KV_SIZE, BTNODE_LEAF, BTNODE_ROOT, BTreeInfo, BTreeNodeHeader};
use crate::catalog::{J_TYPE_DIR_REC, J_TYPE_INODE, J_TYPE_XATTR};
use crate::fletcher;
use crate::object::{self, ObjectHeader};
use std::io::Cursor;

pub(crate) const BLOCK_SIZE: u32 = 4096;
const BS: usize = BLOCK_SIZE as usize;

/// One record: key bytes and value bytes.
pub(crate) type Record = (Vec<u8>, Vec<u8>);

/// A disk image under construction, one `Vec` per block.
pub(crate) struct Disk {
    pub(crate) blocks: Vec<Vec<u8>>,
}

impl Disk {
    /// Block 0 is reserved, as for the container superblock.
    pub(crate) fn new() -> Self {
        Disk {
            blocks: vec![vec![0u8; BS]],
        }
    }

    pub(crate) fn reader(&self) -> Cursor<Vec<u8>> {
        Cursor::new(self.blocks.concat())
    }

    fn next_block(&self) -> u64 {
        self.blocks.len() as u64
    }

    /// Write one node and return its block. `fixed` gives the key and value
    /// sizes of a fixed-size tree; an index node's values are 8-byte child
    /// pointers either way.
    fn node(
        &mut self,
        root: bool,
        level: u16,
        records: &[Record],
        fixed: Option<(usize, usize)>,
    ) -> u64 {
        let mut block = vec![0u8; BS];
        let n = records.len();
        let leaf = level == 0;
        let mut flags = 0u16;
        if root {
            flags |= BTNODE_ROOT;
        }
        if leaf {
            flags |= BTNODE_LEAF;
        }
        if fixed.is_some() {
            flags |= BTNODE_FIXED_KV_SIZE;
        }
        let toc_entry = if fixed.is_some() { 4 } else { 8 };
        let block_no = self.next_block();
        block[8..16].copy_from_slice(&block_no.to_le_bytes());
        block[16..24].copy_from_slice(&1u64.to_le_bytes());
        let ty = if root {
            object::OBJECT_TYPE_BTREE
        } else {
            object::OBJECT_TYPE_BTREE_NODE
        };
        block[24..28].copy_from_slice(&ty.to_le_bytes());

        let nh = ObjectHeader::SIZE;
        block[nh..nh + 2].copy_from_slice(&flags.to_le_bytes());
        block[nh + 2..nh + 4].copy_from_slice(&level.to_le_bytes());
        block[nh + 4..nh + 8].copy_from_slice(&(n as u32).to_le_bytes());
        let toc_len = toc_entry * n;
        block[nh + 10..nh + 12].copy_from_slice(&(toc_len as u16).to_le_bytes());

        let val_area_end = if root { BS - BTreeInfo::SIZE } else { BS };
        let toc = nh + BTreeNodeHeader::SIZE;
        let key_area = toc + toc_len;
        let mut key_off = 0usize;
        let mut val_off = 0usize;
        for (i, (key, value)) in records.iter().enumerate() {
            val_off += value.len();
            let k = key_area + key_off;
            let v = val_area_end - val_off;
            assert!(k + key.len() <= v, "node overflows; lower per_node");
            block[k..k + key.len()].copy_from_slice(key);
            block[v..v + value.len()].copy_from_slice(value);
            let t = toc + toc_entry * i;
            if fixed.is_some() {
                block[t..t + 2].copy_from_slice(&(key_off as u16).to_le_bytes());
                block[t + 2..t + 4].copy_from_slice(&(val_off as u16).to_le_bytes());
            } else {
                block[t..t + 2].copy_from_slice(&(key_off as u16).to_le_bytes());
                block[t + 2..t + 4].copy_from_slice(&(key.len() as u16).to_le_bytes());
                block[t + 4..t + 6].copy_from_slice(&(val_off as u16).to_le_bytes());
                block[t + 6..t + 8].copy_from_slice(&(value.len() as u16).to_le_bytes());
            }
            key_off += key.len();
        }
        if root {
            let info = val_area_end;
            block[info + 4..info + 8].copy_from_slice(&BLOCK_SIZE.to_le_bytes());
            if let Some((k, v)) = fixed {
                block[info + 8..info + 12].copy_from_slice(&(k as u32).to_le_bytes());
                block[info + 12..info + 16].copy_from_slice(&(v as u32).to_le_bytes());
            }
        }
        let checksum = fletcher::fletcher64(&block[8..]);
        block[..8].copy_from_slice(&checksum.to_le_bytes());
        self.blocks.push(block);
        block_no
    }

    /// Lay out sorted `records` as a tree and return its root block and the
    /// blocks of every node (root included), in write order. An index entry
    /// points at its child with `pointer(child_block)`.
    pub(crate) fn tree(
        &mut self,
        records: &[Record],
        per_node: usize,
        fixed: Option<(usize, usize)>,
        pointer: impl Fn(u64) -> u64,
    ) -> (u64, Vec<u64>) {
        let mut written = Vec::new();
        let mut level = 0u16;
        let mut current: Vec<Record> = records.to_vec();
        loop {
            let chunks: Vec<&[Record]> = current.chunks(per_node.max(1)).collect();
            if chunks.len() <= 1 {
                let root = self.node(true, level, &current, fixed);
                written.push(root);
                return (root, written);
            }
            let mut parents = Vec::new();
            for chunk in chunks {
                let block = self.node(false, level, chunk, fixed);
                written.push(block);
                let mut key = chunk[0].0.clone();
                if let Some((k, _)) = fixed {
                    key.resize(k, 0);
                }
                parents.push((key, pointer(block).to_le_bytes().to_vec()));
            }
            current = parents;
            level += 1;
        }
    }
}

/// `(oid, type)` packed into `obj_id_and_type`.
pub(crate) fn cat_key(oid: u64, j_type: u8) -> Vec<u8> {
    (oid | (u64::from(j_type) << 60)).to_le_bytes().to_vec()
}

pub(crate) fn inode(oid: u64, parent: u64, mode: u16) -> Record {
    let mut val = vec![0u8; 92];
    val[0..8].copy_from_slice(&parent.to_le_bytes());
    val[8..16].copy_from_slice(&oid.to_le_bytes());
    val[80..82].copy_from_slice(&mode.to_le_bytes());
    // uncompressed_size doubles as the size without a dstream xfield.
    val[84..92].copy_from_slice(&oid.to_le_bytes());
    (cat_key(oid, J_TYPE_INODE), val)
}

pub(crate) fn drec(parent: u64, name: &str, file_id: u64, dt: u16) -> Record {
    drec_bytes(parent, name.as_bytes(), file_id, dt)
}

/// [`drec`] for a name that need not be UTF-8.
pub(crate) fn drec_bytes(parent: u64, name: &[u8], file_id: u64, dt: u16) -> Record {
    let mut key = cat_key(parent, J_TYPE_DIR_REC);
    let len = name.len() as u32 + 1;
    key.extend_from_slice(&len.to_le_bytes());
    key.extend_from_slice(name);
    key.push(0);
    let mut val = Vec::new();
    val.extend_from_slice(&file_id.to_le_bytes());
    val.extend_from_slice(&0i64.to_le_bytes());
    val.extend_from_slice(&dt.to_le_bytes());
    (key, val)
}

/// An embedded xattr record.
pub(crate) fn xattr(oid: u64, name: &str, data: &[u8]) -> Record {
    let mut key = cat_key(oid, J_TYPE_XATTR);
    key.extend_from_slice(&(name.len() as u16 + 1).to_le_bytes());
    key.extend_from_slice(name.as_bytes());
    key.push(0);
    let mut val = Vec::new();
    val.extend_from_slice(&2u16.to_le_bytes()); // XATTR_DATA_EMBEDDED
    val.extend_from_slice(&(data.len() as u16).to_le_bytes());
    val.extend_from_slice(data);
    (key, val)
}

/// Sort catalog records into on-disk order: OID, then type, then the name
/// (xattr names compared after their length field, as the crate does).
pub(crate) fn sort_catalog(records: &mut [Record]) {
    let sort_key = |key: &[u8]| {
        let word = u64::from_le_bytes(key[..8].try_into().unwrap());
        let (oid, ty) = (word & 0x0FFF_FFFF_FFFF_FFFF, (word >> 60) as u8);
        let rest = if ty == J_TYPE_XATTR {
            key[10..].to_vec()
        } else {
            key[8..].to_vec()
        };
        (oid, ty, rest)
    };
    records.sort_by_key(|(key, _)| sort_key(key));
}

/// A catalog and its object map.
pub(crate) struct Catalog {
    pub(crate) disk: Disk,
    pub(crate) root: u64,
    pub(crate) omap_root: u64,
    /// Catalog nodes, root included.
    pub(crate) nodes: usize,
}

/// Build a virtual catalog from sorted `records`, `per_node` records to a
/// node. Each node's OID is its block number plus a fixed offset, so OIDs and
/// blocks never coincide by accident; the object map translates.
pub(crate) fn catalog(records: &[Record], per_node: usize) -> Catalog {
    const OID_BASE: u64 = 0x10_0000;
    let mut disk = Disk::new();
    let (root, nodes) = disk.tree(records, per_node, None, |block| block + OID_BASE);
    let mut mappings: Vec<Record> = nodes
        .iter()
        .map(|&block| {
            let mut key = (block + OID_BASE).to_le_bytes().to_vec();
            key.extend_from_slice(&1u64.to_le_bytes());
            let mut val = vec![0u8; 8];
            val.extend_from_slice(&block.to_le_bytes());
            (key, val)
        })
        .collect();
    mappings.sort_by_key(|(key, _)| u64::from_le_bytes(key[..8].try_into().unwrap()));
    let (omap_root, _) = disk.tree(&mappings, 100, Some((16, 16)), |block| block);
    Catalog {
        disk,
        root,
        omap_root,
        nodes: nodes.len(),
    }
}
