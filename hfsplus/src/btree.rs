use byteorder::{BigEndian, ReadBytesExt};
use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};

use crate::error::{HfsPlusError, Result};
use crate::extent_map::{EXCEEDS_EXTENT_CAPACITY_MSG, ExtentMap};
use crate::extents;
use crate::volume::ForkData;

/// Deepest B-tree a descent will follow: Apple's `kMaxTreeDepth`
/// (`BTreesPrivate.h`). Real trees are a handful of levels.
pub const MAX_TREE_DEPTH: usize = 16;

/// Guards a root-to-leaf descent against a node that points back up the tree.
///
/// Each step must land on a node lower than the last (`height` is 1 for a
/// leaf and one more per level above), and the descent may take at most
/// [`MAX_TREE_DEPTH`] steps. An index record pointing at itself or at an
/// ancestor fails the first rule, so a crafted tree errors instead of looping.
#[derive(Default)]
pub(crate) struct Descent {
    steps: usize,
    last_height: Option<u8>,
}

impl Descent {
    pub(crate) fn step(&mut self, node_num: u32, node: &BTreeNode) -> Result<()> {
        self.steps += 1;
        if self.steps > MAX_TREE_DEPTH {
            return Err(HfsPlusError::InvalidBTree(format!(
                "descent passed {MAX_TREE_DEPTH} levels at node {node_num}"
            )));
        }
        let height = node.descriptor.height;
        if let Some(parent) = self.last_height
            && height >= parent
        {
            return Err(HfsPlusError::InvalidBTree(format!(
                "node {node_num} at height {height} is a child of a node at height {parent}"
            )));
        }
        self.last_height = Some(height);
        Ok(())
    }
}

/// Guards a walk along leaf `forward_link`s against a chain that loops.
#[derive(Default)]
pub(crate) struct LeafChain {
    visited: HashSet<u32>,
}

impl LeafChain {
    pub(crate) fn visit(&mut self, node_num: u32) -> Result<()> {
        if !self.visited.insert(node_num) {
            return Err(HfsPlusError::InvalidBTree(format!(
                "leaf chain revisits node {node_num}"
            )));
        }
        Ok(())
    }
}

/// B-tree node kinds
pub const NODE_KIND_LEAF: u8 = 0xFF; // -1 as i8
pub const NODE_KIND_INDEX: u8 = 0x00;
pub const NODE_KIND_HEADER: u8 = 0x01;
pub const NODE_KIND_MAP: u8 = 0x02;

/// Catalog B-tree `keyCompareType` for case-folding comparison
/// (`kHFSCaseFolding`, `core/hfs_format.h`).
pub const KEY_COMPARE_CASE_FOLDING: u32 = 0xCF;
/// Catalog B-tree `keyCompareType` for binary UTF-16 comparison on HFSX
/// (`kHFSBinaryCompare`, `core/hfs_format.h`).
pub const KEY_COMPARE_BINARY: u32 = 0xBC;

/// B-tree header record (from the header node, record 0)
#[derive(Debug, Clone)]
pub struct BTreeHeaderRecord {
    pub tree_depth: u16,
    pub root_node: u32,
    pub leaf_records: u32,
    pub first_leaf_node: u32,
    pub last_leaf_node: u32,
    pub node_size: u16,
    pub max_key_length: u16,
    pub total_nodes: u32,
    pub free_nodes: u32,
    pub key_compare_type: u32,
    /// Fork data for computing byte offsets into the B-tree file
    pub fork: ForkData,
    /// Block size of the volume
    pub block_size: u32,
    /// Resolved logical-to-physical extent map (inline extents, extended with
    /// overflow extents via [`Self::resolve_overflow_extents`] or
    /// [`read_btree_header_with_extents`]).
    pub(crate) extent_map: ExtentMap,
    /// Whether overflow extent lookup has already run (or is unnecessary
    /// because the inline extents already cover `fork.logical_size`).
    pub(crate) overflow_resolved: bool,
}

impl BTreeHeaderRecord {
    /// Resolve overflow extents for this B-tree fork from `extents_btree`.
    ///
    /// A no-op once already resolved or when the eight inline extents already
    /// cover `self.fork.logical_size`. Passing `None` marks overflow as
    /// resolved without reading any overflow records.
    pub fn resolve_overflow_extents<R: Read + Seek>(
        &mut self,
        reader: &mut R,
        extents_btree: Option<&BTreeHeaderRecord>,
        file_id: u32,
    ) -> Result<()> {
        if self.overflow_resolved {
            return Ok(());
        }
        if let Some(ext_btree) = extents_btree {
            let fork = &self.fork;
            let block_size = self.block_size;
            self.extent_map.resolve_overflow(
                reader,
                fork,
                block_size,
                file_id,
                extents::MAX_FORK_EXTENTS,
                |r, start| {
                    extents::lookup_overflow_extents(
                        r,
                        ext_btree,
                        file_id,
                        extents::FORK_TYPE_DATA,
                        start,
                    )
                },
            )?;
        }
        self.overflow_resolved = true;
        Ok(())
    }

    pub(crate) fn needs_overflow(&self) -> bool {
        !self.overflow_resolved && self.extent_map.covered_bytes() < self.fork.logical_size
    }

    pub(crate) fn can_resolve_overflow(&self, err: &HfsPlusError) -> bool {
        self.needs_overflow()
            && matches!(err, HfsPlusError::InvalidBTree(msg) if msg.contains(EXCEEDS_EXTENT_CAPACITY_MSG))
    }
}

/// A B-tree node descriptor (14 bytes at the start of each node)
#[derive(Debug, Clone)]
pub struct NodeDescriptor {
    pub forward_link: u32,
    pub backward_link: u32,
    pub kind: u8,
    pub height: u8,
    pub num_records: u16,
    pub reserved: u16,
}

/// A parsed B-tree node with its raw data
#[derive(Debug)]
pub struct BTreeNode {
    pub descriptor: NodeDescriptor,
    /// Raw node data (node_size bytes)
    pub data: Vec<u8>,
    /// Record offsets (from the offset table at the end of the node)
    pub record_offsets: Vec<u16>,
}

/// Minimum HFS+ B-tree node size (`kMinNodeSize` in Apple's `core/BTree.c`).
const MIN_NODE_SIZE: u64 = 512;

/// Read the B-tree header record from the first node of a fork
pub fn read_btree_header<R: Read + Seek>(
    reader: &mut R,
    fork: &ForkData,
    block_size: u32,
) -> Result<BTreeHeaderRecord> {
    // Matches Apple's `BTOpenPath` (`core/BTree.c:203`:
    // `if (filePtr->fcbEOF < kMinNodeSize) return fsBTInvalidFileErr`) and
    // rejects zero-block forks even if dangling extents remain in the descriptor.
    if fork.total_blocks == 0 {
        return Err(HfsPlusError::InvalidBTree(
            "B-tree fork declares zero total blocks".into(),
        ));
    }
    if fork.logical_size < MIN_NODE_SIZE {
        return Err(HfsPlusError::InvalidBTree(format!(
            "B-tree fork logical size {} is smaller than minimum node size {}",
            fork.logical_size, MIN_NODE_SIZE
        )));
    }
    let physical_size = u64::from(fork.total_blocks)
        .checked_mul(u64::from(block_size))
        .ok_or_else(|| HfsPlusError::InvalidBTree("B-tree fork physical size overflow".into()))?;
    if fork.logical_size > physical_size {
        return Err(HfsPlusError::InvalidBTree(format!(
            "B-tree fork logical size {} exceeds physical allocation {}",
            fork.logical_size, physical_size
        )));
    }

    // The header node is always node 0 (first 512 bytes fit in extent 0 since
    // VolumeHeader::parse enforces block_size >= 512).
    let extent_map = ExtentMap::from_inline(fork, block_size);
    let mut node_data = [0u8; MIN_NODE_SIZE as usize];
    extent_map.read_exact_at(reader, 0, &mut node_data)?;

    // First, we need to figure out the real node size from the header record.
    // The node descriptor is 14 bytes, then record 0 is the header record.
    let mut cursor = Cursor::new(&node_data);

    // Parse node descriptor
    let desc = parse_node_descriptor(&mut cursor)?;
    if desc.kind != NODE_KIND_HEADER {
        return Err(HfsPlusError::InvalidBTree(format!(
            "expected header node, got kind {}",
            desc.kind
        )));
    }

    // Header record starts at offset 14
    let tree_depth = cursor.read_u16::<BigEndian>()?;
    let root_node = cursor.read_u32::<BigEndian>()?;
    let leaf_records = cursor.read_u32::<BigEndian>()?;
    let first_leaf_node = cursor.read_u32::<BigEndian>()?;
    let last_leaf_node = cursor.read_u32::<BigEndian>()?;
    let node_size = cursor.read_u16::<BigEndian>()?;
    let max_key_length = cursor.read_u16::<BigEndian>()?;
    let total_nodes = cursor.read_u32::<BigEndian>()?;
    let free_nodes = cursor.read_u32::<BigEndian>()?;
    let _reserved = cursor.read_u16::<BigEndian>()?;
    let _clump_size = cursor.read_u32::<BigEndian>()?;
    let _btree_type = cursor.read_u8()?;
    let key_compare_type = cursor.read_u8()? as u32;
    let _attributes = cursor.read_u32::<BigEndian>()?;
    // Skip reserved bytes (16 * 4 = 64 bytes)

    let overflow_resolved = extent_map.covered_bytes() >= fork.logical_size;

    Ok(BTreeHeaderRecord {
        tree_depth,
        root_node,
        leaf_records,
        first_leaf_node,
        last_leaf_node,
        node_size,
        max_key_length,
        total_nodes,
        free_nodes,
        key_compare_type,
        fork: fork.clone(),
        block_size,
        extent_map,
        overflow_resolved,
    })
}

/// Read a B-tree header and immediately resolve any overflow extents for its
/// fork using `extents_btree`.
pub fn read_btree_header_with_extents<R: Read + Seek>(
    reader: &mut R,
    fork: &ForkData,
    block_size: u32,
    extents_btree: Option<&BTreeHeaderRecord>,
    file_id: u32,
) -> Result<BTreeHeaderRecord> {
    let mut header = read_btree_header(reader, fork, block_size)?;
    header.resolve_overflow_extents(reader, extents_btree, file_id)?;
    Ok(header)
}

/// Read and parse a B-tree node, splicing pieces across extent boundaries when
/// a node straddles non-adjacent extents.
pub fn read_node<R: Read + Seek>(
    reader: &mut R,
    btree_header: &BTreeHeaderRecord,
    node_number: u32,
) -> Result<BTreeNode> {
    let node_size = btree_header.node_size;
    let byte_offset_in_fork = u64::from(node_number) * u64::from(node_size);
    let mut data = vec![0u8; node_size as usize];
    btree_header
        .extent_map
        .read_exact_at(reader, byte_offset_in_fork, &mut data)?;

    // Parse the node descriptor
    let mut cursor = Cursor::new(&data);
    let descriptor = parse_node_descriptor(&mut cursor)?;

    // Read the record offset table from the end of the node
    // Offsets are stored as u16 values at the very end, growing backwards
    let num_offsets = descriptor.num_records as usize + 1; // +1 for the free space offset
    let mut record_offsets = Vec::with_capacity(num_offsets);

    for i in 0..num_offsets {
        let slot = (i + 1)
            .checked_mul(2)
            .ok_or_else(|| HfsPlusError::CorruptedData("offset table index overflow".into()))?;
        let offset_pos = (node_size as usize)
            .checked_sub(slot)
            .ok_or_else(|| HfsPlusError::CorruptedData("offset table out of bounds".into()))?;
        let pair = data
            .get(
                offset_pos..offset_pos.checked_add(2).ok_or_else(|| {
                    HfsPlusError::CorruptedData("offset table out of bounds".into())
                })?,
            )
            .ok_or_else(|| HfsPlusError::InvalidBTree("offset table out of bounds".into()))?;
        let offset = u16::from_be_bytes([pair[0], pair[1]]);
        record_offsets.push(offset);
    }

    Ok(BTreeNode {
        descriptor,
        data,
        record_offsets,
    })
}

impl BTreeNode {
    /// Get the raw bytes for record `index` in this node
    pub fn record_data(&self, index: usize) -> Result<&[u8]> {
        if index >= self.descriptor.num_records as usize {
            return Err(HfsPlusError::InvalidBTree(format!(
                "record index {} >= num_records {}",
                index, self.descriptor.num_records
            )));
        }
        let start = *self.record_offsets.get(index).ok_or_else(|| {
            HfsPlusError::InvalidBTree(format!("record offset index {} out of bounds", index))
        })? as usize;
        let end = *self.record_offsets.get(index + 1).ok_or_else(|| {
            HfsPlusError::InvalidBTree(format!("record offset index {} out of bounds", index + 1))
        })? as usize;
        if start > end || end > self.data.len() {
            return Err(HfsPlusError::InvalidBTree(format!(
                "invalid record offsets: start={}, end={}, len={}",
                start,
                end,
                self.data.len()
            )));
        }
        self.data.get(start..end).ok_or_else(|| {
            HfsPlusError::InvalidBTree(format!(
                "record data out of bounds: start={}, end={}, len={}",
                start,
                end,
                self.data.len()
            ))
        })
    }
}

fn parse_node_descriptor<R: Read>(reader: &mut R) -> Result<NodeDescriptor> {
    Ok(NodeDescriptor {
        forward_link: reader.read_u32::<BigEndian>()?,
        backward_link: reader.read_u32::<BigEndian>()?,
        kind: reader.read_u8()?,
        height: reader.read_u8()?,
        num_records: reader.read_u16::<BigEndian>()?,
        reserved: reader.read_u16::<BigEndian>()?,
    })
}

/// Compute the absolute byte offset in the volume for a given byte offset
/// within a fork's eight inline extent descriptors.
///
/// This helper inspects only `fork.extents` (inline descriptors). Full
/// multi-extent B-tree reads (including overflow extents and nodes straddling
/// non-adjacent extents) go through [`read_node`] and [`BTreeHeaderRecord`].
pub fn compute_fork_offset(fork: &ForkData, block_size: u32, offset_in_fork: u64) -> Result<u64> {
    let block_size = block_size as u64;
    let mut remaining = offset_in_fork;

    for extent in &fork.extents {
        if extent.block_count == 0 {
            break;
        }
        // Cannot overflow: a u32 count times a block size of at most 2^31.
        let extent_bytes = extent.block_count as u64 * block_size;
        if remaining < extent_bytes {
            // With 2 GiB blocks a far start block puts the byte offset past
            // u64, so convert with checked arithmetic.
            return (extent.start_block as u64)
                .checked_mul(block_size)
                .and_then(|start| start.checked_add(remaining))
                .ok_or_else(|| {
                    HfsPlusError::InvalidBTree(format!(
                        "fork offset {offset_in_fork} lies beyond any byte offset"
                    ))
                });
        }
        remaining -= extent_bytes;
    }

    Err(HfsPlusError::InvalidBTree(format!(
        "fork offset {} exceeds extent capacity",
        offset_in_fork
    )))
}

/// Search a B-tree for a key. Returns the leaf node and record index where the key
/// was found, or where it would be inserted.
///
/// `compare_key` takes raw record bytes and returns Ordering relative to the search key:
/// - Less means the record key is less than the search key
/// - Greater means the record key is greater than the search key
/// - Equal means exact match
///
/// A comparator that cannot decode a key must return `Err` rather than an
/// ordering. Any ordering it guessed would steer the descent or end the leaf
/// scan on a damaged key, reporting a record that exists as absent — a false
/// negative indistinguishable from a genuine miss.
pub fn search_btree<R, F>(
    reader: &mut R,
    btree_header: &BTreeHeaderRecord,
    compare_key: &F,
) -> Result<Option<(BTreeNode, usize)>>
where
    R: Read + Seek,
    F: Fn(&[u8]) -> Result<std::cmp::Ordering>,
{
    if btree_header.root_node == 0 {
        return Ok(None);
    }

    let mut current_node_num = btree_header.root_node;
    let mut descent = Descent::default();

    loop {
        let node = read_node(reader, btree_header, current_node_num)?;
        descent.step(current_node_num, &node)?;

        match node.descriptor.kind {
            NODE_KIND_LEAF => {
                // Search through leaf records for an exact match
                for i in 0..node.descriptor.num_records as usize {
                    let record_data = node.record_data(i)?;
                    match compare_key(record_data)? {
                        std::cmp::Ordering::Equal => return Ok(Some((node, i))),
                        std::cmp::Ordering::Greater => return Ok(None),
                        std::cmp::Ordering::Less => continue,
                    }
                }
                return Ok(None);
            }
            NODE_KIND_INDEX => {
                // In index nodes, find the last record whose key is <= search key.
                // Each record's data (after the key) is a u32 child node number.
                let mut child_node = 0u32;
                let mut found = false;

                for i in 0..node.descriptor.num_records as usize {
                    let record_data = node.record_data(i)?;
                    match compare_key(record_data)? {
                        std::cmp::Ordering::Less | std::cmp::Ordering::Equal => {
                            // Extract child node pointer from the end of the record
                            child_node = extract_index_child(record_data)?;
                            found = true;
                        }
                        std::cmp::Ordering::Greater => {
                            break;
                        }
                    }
                }

                if !found {
                    return Ok(None);
                }

                current_node_num = child_node;
            }
            other => {
                return Err(HfsPlusError::InvalidBTree(format!(
                    "unexpected node kind {} during search",
                    other
                )));
            }
        }
    }
}

/// Scan leaf nodes to find all records matching a predicate.
/// Starts from the first leaf and scans forward.
/// `match_fn` returns:
/// - Some(true) to include this record
/// - Some(false) to skip
/// - None to stop scanning (all subsequent records will also not match)
pub fn scan_leaves<R, F, T, P>(
    reader: &mut R,
    btree_header: &BTreeHeaderRecord,
    start_node: u32,
    match_fn: &F,
    parse_fn: &P,
) -> Result<Vec<T>>
where
    R: Read + Seek,
    F: Fn(&[u8]) -> Option<bool>,
    P: Fn(&[u8]) -> Result<T>,
{
    let mut results = Vec::new();
    let mut current_node_num = start_node;
    let mut chain = LeafChain::default();

    while current_node_num != 0 {
        chain.visit(current_node_num)?;
        let node = read_node(reader, btree_header, current_node_num)?;

        if node.descriptor.kind != NODE_KIND_LEAF {
            return Err(HfsPlusError::InvalidBTree(format!(
                "expected leaf node, got kind {}",
                node.descriptor.kind
            )));
        }

        for i in 0..node.descriptor.num_records as usize {
            let record_data = node.record_data(i)?;
            match match_fn(record_data) {
                Some(true) => {
                    results.push(parse_fn(record_data)?);
                }
                Some(false) => continue,
                None => return Ok(results), // stop scanning
            }
        }

        current_node_num = node.descriptor.forward_link;
    }

    Ok(results)
}

/// Extract the child node number from an index node record (public alias).
pub fn extract_index_child_pub(record_data: &[u8]) -> Result<u32> {
    extract_index_child(record_data)
}

/// Extract the child node number from an index node record.
/// In HFS+ B-trees, the key is followed by a u32 node number.
fn extract_index_child(record_data: &[u8]) -> Result<u32> {
    // Record format: [key_length: u16] [key_data: key_length bytes] [child_node: u32]
    if record_data.len() < 2 {
        return Err(HfsPlusError::InvalidBTree("index record too short".into()));
    }
    let key_length = u16::from_be_bytes([record_data[0], record_data[1]]) as usize;
    let child_offset = 2 + key_length;
    if child_offset + 4 > record_data.len() {
        return Err(HfsPlusError::InvalidBTree(format!(
            "index record too short for child pointer: key_len={}, record_len={}",
            key_length,
            record_data.len()
        )));
    }
    Ok(u32::from_be_bytes([
        record_data[child_offset],
        record_data[child_offset + 1],
        record_data[child_offset + 2],
        record_data[child_offset + 3],
    ]))
}

#[cfg(test)]
mod tests {}
