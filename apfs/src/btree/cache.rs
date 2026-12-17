//! A bounded cache of parsed, verified B-tree nodes.
//!
//! Keyed by physical block and by how the node was verified: a Fletcher
//! checksum, or a seal hash of a given algorithm. The two never stand in for
//! each other: a headerless sealed node has no checksum, and a checksummed
//! node was never hashed. A sealed entry keeps the digest its block hashed
//! to, so a later read checks its expected hash against that digest exactly
//! as it would against a fresh read of the same block — a hit cannot accept a
//! node that a miss would reject.
//!
//! Only verified nodes get in: the insert functions take the proof of
//! verification (the checksum passed, or the digest computed), and a read
//! that skipped verification, because the seal is not being checked, has no
//! digest to offer. A node that failed verification or did not parse is never
//! inserted. Reads with verification off may still use entries a verified
//! read left; those nodes are no less trustworthy for it.
//!
//! The image is assumed not to change underneath the reader, as everywhere
//! else in this crate: a block's bytes, and so its digest, are fixed.
//!
//! Bounded by an estimate of the bytes each entry holds, with CLOCK eviction
//! (a second-chance approximation of LRU: each hit sets a reference bit, and
//! the eviction hand clears set bits and evicts the first clear one). That
//! needs no linked list and no dependency, and costs one bit store per hit.

use std::collections::HashMap;
use std::sync::Arc;

use super::BTreeNode;
use crate::integrity::HashType;

/// How a cached node was verified, part of its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Proof {
    Checksum,
    Hash(HashType),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    block: u64,
    proof: Proof,
}

struct Slot {
    key: Key,
    node: Arc<BTreeNode>,
    /// What the block hashed to, for a `Proof::Hash` entry.
    digest: Option<Box<[u8]>>,
    referenced: bool,
    cost: usize,
}

/// Per-entry bookkeeping beyond the node's own buffers: the slot, the map
/// entry and the allocation headers, roughly.
const ENTRY_OVERHEAD: usize = 128;

pub(crate) struct NodeCache {
    map: HashMap<Key, usize>,
    slots: Vec<Slot>,
    hand: usize,
    bytes: usize,
    limit: usize,
}

impl NodeCache {
    pub(crate) fn new(limit: usize) -> Self {
        NodeCache {
            map: HashMap::new(),
            slots: Vec::new(),
            hand: 0,
            bytes: 0,
            limit,
        }
    }

    /// A cache that holds nothing, for one-off reads through the public
    /// free functions.
    pub(crate) fn disabled() -> Self {
        Self::new(0)
    }

    /// Change the bound, evicting at once down to it.
    pub(crate) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        while self.bytes > self.limit && !self.slots.is_empty() {
            self.evict_one();
        }
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    fn get(&mut self, key: Key) -> Option<&Slot> {
        let &index = self.map.get(&key)?;
        let slot = &mut self.slots[index];
        slot.referenced = true;
        Some(slot)
    }

    /// The node at `block` if a read already verified its checksum.
    pub(crate) fn get_checksummed(&mut self, block: u64) -> Option<Arc<BTreeNode>> {
        let key = Key {
            block,
            proof: Proof::Checksum,
        };
        self.get(key).map(|slot| Arc::clone(&slot.node))
    }

    /// The node at `block` and the digest it hashed to under `hash`, if a
    /// read already computed it.
    pub(crate) fn get_hashed(
        &mut self,
        block: u64,
        hash: HashType,
    ) -> Option<(Arc<BTreeNode>, &[u8])> {
        let key = Key {
            block,
            proof: Proof::Hash(hash),
        };
        let slot = self.get(key)?;
        Some((Arc::clone(&slot.node), slot.digest.as_deref()?))
    }

    /// Cache a node whose Fletcher checksum was verified.
    pub(crate) fn insert_checksummed(&mut self, block: u64, node: Arc<BTreeNode>) {
        let key = Key {
            block,
            proof: Proof::Checksum,
        };
        self.insert(key, node, None);
    }

    /// Cache a node whose block hashed to `digest` under `hash`, after that
    /// digest matched the hash the tree recorded for it.
    pub(crate) fn insert_hashed(
        &mut self,
        block: u64,
        hash: HashType,
        digest: Vec<u8>,
        node: Arc<BTreeNode>,
    ) {
        let key = Key {
            block,
            proof: Proof::Hash(hash),
        };
        self.insert(key, node, Some(digest.into_boxed_slice()));
    }

    fn insert(&mut self, key: Key, node: Arc<BTreeNode>, digest: Option<Box<[u8]>>) {
        let cost = node.block_data.capacity()
            + node.toc.capacity() * std::mem::size_of::<super::TocEntry>()
            + std::mem::size_of::<BTreeNode>()
            + digest.as_ref().map_or(0, |d| d.len())
            + ENTRY_OVERHEAD;
        if cost > self.limit || self.map.contains_key(&key) {
            return;
        }
        while self.bytes + cost > self.limit {
            self.evict_one();
        }
        self.map.insert(key, self.slots.len());
        self.slots.push(Slot {
            key,
            node,
            digest,
            referenced: false,
            cost,
        });
        self.bytes += cost;
    }

    /// Advance the hand to the first unreferenced slot, clearing reference
    /// bits on the way, and evict it.
    fn evict_one(&mut self) {
        loop {
            if self.hand >= self.slots.len() {
                self.hand = 0;
            }
            let slot = &mut self.slots[self.hand];
            if slot.referenced {
                slot.referenced = false;
                self.hand += 1;
                continue;
            }
            let evicted = self.slots.swap_remove(self.hand);
            self.map.remove(&evicted.key);
            self.bytes -= evicted.cost;
            if let Some(moved) = self.slots.get(self.hand) {
                self.map.insert(moved.key, self.hand);
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node() -> Arc<BTreeNode> {
        let block = super::super::tests::synthetic_root_leaf(1, 1);
        Arc::new(BTreeNode::parse(&block).unwrap())
    }

    fn cost() -> usize {
        let mut cache = NodeCache::new(usize::MAX);
        cache.insert_checksummed(0, node());
        cache.bytes()
    }

    #[test]
    fn checksummed_and_hashed_entries_never_stand_in_for_each_other() {
        let mut cache = NodeCache::new(1 << 20);
        cache.insert_checksummed(5, node());
        assert!(cache.get_hashed(5, HashType::Sha256).is_none());
        cache.insert_hashed(6, HashType::Sha256, vec![1; 32], node());
        assert!(cache.get_checksummed(6).is_none());
        assert!(cache.get_hashed(6, HashType::Sha384).is_none());
        let (_, digest) = cache.get_hashed(6, HashType::Sha256).unwrap();
        assert_eq!(digest, &[1; 32][..]);
    }

    #[test]
    fn the_bound_holds_and_evicts_unreferenced_entries_first() {
        let mut cache = NodeCache::new(3 * cost());
        for block in 0..3 {
            cache.insert_checksummed(block, node());
        }
        assert_eq!(cache.len(), 3);
        // Block 0 is used again, so the next insert evicts another one.
        assert!(cache.get_checksummed(0).is_some());
        cache.insert_checksummed(3, node());
        assert_eq!(cache.len(), 3);
        assert!(cache.bytes() <= 3 * cost());
        assert!(cache.get_checksummed(0).is_some());
        assert!(cache.get_checksummed(3).is_some());
        for block in 4..100 {
            cache.insert_checksummed(block, node());
            assert!(cache.bytes() <= 3 * cost());
        }
    }

    #[test]
    fn a_zero_limit_caches_nothing_and_shrinking_evicts() {
        let mut cache = NodeCache::disabled();
        cache.insert_checksummed(1, node());
        assert!(cache.get_checksummed(1).is_none());

        let mut cache = NodeCache::new(10 * cost());
        for block in 0..10 {
            cache.insert_checksummed(block, node());
        }
        cache.set_limit(2 * cost());
        assert_eq!(cache.len(), 2);
        cache.set_limit(0);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.bytes(), 0);
    }
}
