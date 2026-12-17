//! Sealed-volume integrity: the hash algorithm and root hash that
//! authenticate a sealed volume's catalog.
//!
//! A sealed volume's catalog is a hashed, headerless B-tree (Apple File System
//! Reference, 2020-06-22, "Sealed Volumes"): its nodes carry no object header,
//! so no Fletcher checksum, and are authenticated instead by a hash their
//! parent stores in each `btn_index_node_val_t`. The root has no parent; its
//! hash is the "root hash" of the volume's `integrity_meta_phys_t`, at
//! `im_root_hash_offset` from the start of that object.
//!
//! The root-hash rule is not spelled out in the reference beyond the field
//! description ("The offset, in bytes, of the root hash relative to the start
//! of this integrity metadata object"), and linux-apfs-rw does not verify
//! seals at all. It was checked on two real sealed volumes (the iOS 16.5 and
//! macOS 14.6 app cryptexes): on both, the bytes there equal the SHA-256 of
//! the 4 KiB catalog root block, and each child's SHA-256 equals the hash in
//! its parent's index value.

use std::io::{Read, Seek};

use sha2::Digest;

use crate::error::{ApfsError, Result};
use crate::object::{self, ObjectHeader};
use crate::omap;

/// `OBJECT_TYPE_INTEGRITY_META` (reference: "An integrity metadata object
/// (`integrity_meta_phys_t`)"; linux-apfs-rw `apfs_raw.h`: `0x0000001e`).
const OBJECT_TYPE_INTEGRITY_META: u32 = 0x1E;

/// `APFS_SEAL_BROKEN`: "The volume was modified after being sealed, breaking
/// its seal."
const APFS_SEAL_BROKEN: u32 = 1 << 0;

/// `INTEGRITY_META_VERSION_INVALID`. `im_hash_type` and `im_root_hash_offset`
/// "appear in version 1 and later".
const INTEGRITY_META_VERSION_INVALID: u32 = 0;

/// `apfs_hash_type_t`, the algorithms a seal may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum HashType {
    /// `APFS_HASH_SHA256 = 0x1`, 32 bytes.
    Sha256,
    /// `APFS_HASH_SHA512_256 = 0x2`, 32 bytes.
    Sha512_256,
    /// `APFS_HASH_SHA384 = 0x3`, 48 bytes.
    Sha384,
    /// `APFS_HASH_SHA512 = 0x4`, 64 bytes.
    Sha512,
}

impl HashType {
    /// Decode `im_hash_type`. Anything outside `APFS_HASH_MIN..=APFS_HASH_MAX`
    /// is `Unsupported`: a volume using it cannot be verified, so it is not
    /// read.
    pub(crate) fn from_raw(raw: u32) -> Result<Self> {
        match raw {
            0x1 => Ok(Self::Sha256),
            0x2 => Ok(Self::Sha512_256),
            0x3 => Ok(Self::Sha384),
            0x4 => Ok(Self::Sha512),
            _ => Err(ApfsError::Unsupported(format!(
                "sealed volume hash type {raw:#x}"
            ))),
        }
    }

    /// Digest length: `APFS_HASH_CCSHA256_SIZE` 32,
    /// `APFS_HASH_CCSHA512_256_SIZE` 32, `APFS_HASH_CCSHA384_SIZE` 48,
    /// `APFS_HASH_CCSHA512_SIZE` 64.
    pub(crate) fn size(self) -> usize {
        match self {
            Self::Sha256 | Self::Sha512_256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }

    pub(crate) fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => sha2::Sha256::digest(data).to_vec(),
            Self::Sha512_256 => sha2::Sha512_256::digest(data).to_vec(),
            Self::Sha384 => sha2::Sha384::digest(data).to_vec(),
            Self::Sha512 => sha2::Sha512::digest(data).to_vec(),
        }
    }
}

/// What authenticates a sealed volume's catalog tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seal {
    pub(crate) hash: HashType,
    /// The catalog's virtual OID (`apfs_root_tree_oid`). Index values in the
    /// hashed catalog store child OIDs relative to it; see
    /// [`crate::btree::BTreeNode::child_ref`].
    pub(crate) base_oid: u64,
    /// Expected hash of the catalog root node, `hash.size()` bytes.
    pub(crate) root_hash: Vec<u8>,
    /// The integrity metadata sets `APFS_SEAL_BROKEN`.
    pub(crate) broken: bool,
    /// Check catalog nodes against these hashes; see
    /// [`crate::ApfsVolume::set_verify_seal`]. Every other check holds either
    /// way.
    pub(crate) verify: bool,
}

impl Seal {
    /// Authenticate the catalog node read from `block` against the hash its
    /// parent, or for the root the integrity metadata, records for it, and
    /// return the digest that authenticated it: `None` with verification
    /// off, when nothing was authenticated.
    ///
    /// A broken seal is `Unsupported` while verifying: the volume was
    /// modified after sealing, so its hashes no longer authenticate it, and
    /// its nodes have no checksum either. With verification off neither the
    /// broken flag nor a mismatch stops the read.
    pub(crate) fn verify_node(
        &self,
        block: u64,
        data: &[u8],
        expected: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        if !self.verify {
            // PROVISIONAL(anomaly-channel): a broken seal or a node that
            // does not match its hash is read without a word. Read and
            // report once there is somewhere to report to. Blast radius:
            // this node and everything found through it.
            return Ok(None);
        }
        self.check_broken()?;
        let digest = self.hash.digest(data);
        self.check_digest(block, &digest, expected)?;
        Ok(Some(digest))
    }

    /// [`Self::verify_node`] for a node whose block is already known to hash
    /// to `digest`, because a verified read cached it.
    pub(crate) fn check_digest(&self, block: u64, digest: &[u8], expected: &[u8]) -> Result<()> {
        if !self.verify {
            return Ok(());
        }
        self.check_broken()?;
        if digest != expected {
            return Err(ApfsError::CorruptedData(format!(
                "sealed node at block {block} does not match its {:?} hash",
                self.hash
            )));
        }
        Ok(())
    }

    fn check_broken(&self) -> Result<()> {
        if self.broken {
            return Err(ApfsError::Unsupported(
                "sealed volume whose seal is broken (APFS_SEAL_BROKEN)".into(),
            ));
        }
        Ok(())
    }
}

/// Read a sealed volume's integrity metadata and build its [`Seal`].
///
/// `im_oid` is the virtual `apfs_integrity_meta_oid`, resolved through the
/// volume object map. The object has a normal header, so its Fletcher
/// checksum is verified like any other.
pub(crate) fn read_seal<R: Read + Seek>(
    reader: &mut R,
    vol_omap_root: u64,
    block_size: u32,
    im_oid: u64,
    catalog_oid: u64,
) -> Result<Seal> {
    if im_oid == 0 {
        return Err(ApfsError::CorruptedData(
            "sealed volume has no integrity metadata".into(),
        ));
    }
    let block = omap::omap_lookup(reader, vol_omap_root, block_size, im_oid)?;
    let (header, data) = object::read_object(reader, block, block_size)?;
    if header.object_type() != OBJECT_TYPE_INTEGRITY_META {
        return Err(ApfsError::CorruptedData(format!(
            "integrity metadata at block {block} has object type {:#x}",
            header.type_and_flags
        )));
    }
    parse_seal(&data, catalog_oid)
}

/// Parse an `integrity_meta_phys_t` block:
/// `im_o (32) | im_version u32 | im_flags u32 | im_hash_type u32 |
/// im_root_hash_offset u32 | im_broken_xid u64 | im_reserved[9]`.
fn parse_seal(data: &[u8], catalog_oid: u64) -> Result<Seal> {
    let u32_at = |at: usize| {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| ApfsError::CorruptedData("integrity metadata truncated".into()))
    };
    let base = ObjectHeader::SIZE;
    let version = u32_at(base)?;
    let flags = u32_at(base + 4)?;
    let hash_type = u32_at(base + 8)?;
    let root_hash_offset = u32_at(base + 12)? as usize;

    if version == INTEGRITY_META_VERSION_INVALID {
        return Err(ApfsError::CorruptedData(
            "integrity metadata version is INTEGRITY_META_VERSION_INVALID".into(),
        ));
    }
    // A broken seal fails verified reads, not the open, so the volume can
    // still be read with verification off; see `Seal::check_node`.
    let broken = flags & APFS_SEAL_BROKEN != 0;
    let hash = HashType::from_raw(hash_type)?;
    let root_hash = root_hash_offset
        .checked_add(hash.size())
        .and_then(|end| data.get(root_hash_offset..end))
        .ok_or_else(|| {
            ApfsError::CorruptedData(format!(
                "integrity metadata root hash offset {root_hash_offset} is out of bounds"
            ))
        })?
        .to_vec();
    Ok(Seal {
        hash,
        base_oid: catalog_oid,
        root_hash,
        broken,
        verify: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIST FIPS 180-2 test vector: SHA-256("abc"). Pins the algorithm
    /// selection to the standard rather than to whatever `digest` returns.
    #[test]
    fn sha256_matches_the_fips_vector() {
        let hash = HashType::from_raw(0x1).unwrap();
        assert_eq!(hash.size(), 32);
        assert_eq!(
            hash.digest(b"abc"),
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }

    #[test]
    fn every_spec_hash_type_is_available() {
        for (raw, size) in [(0x1, 32), (0x2, 32), (0x3, 48), (0x4, 64)] {
            let hash = HashType::from_raw(raw).unwrap();
            assert_eq!(hash.size(), size);
            assert_eq!(hash.digest(b"").len(), size);
        }
    }

    #[test]
    fn unknown_hash_types_are_unsupported() {
        for raw in [0, 5, 0xFFFF_FFFF] {
            assert!(matches!(
                HashType::from_raw(raw),
                Err(ApfsError::Unsupported(_))
            ));
        }
    }

    /// An integrity metadata block laid out from the reference, with the
    /// values the iOS 16.5 cryptex uses: version 2, SHA-256, root hash at 128.
    fn meta(version: u32, flags: u32, hash_type: u32, offset: u32) -> Vec<u8> {
        let mut block = vec![0u8; 4096];
        block[32..36].copy_from_slice(&version.to_le_bytes());
        block[36..40].copy_from_slice(&flags.to_le_bytes());
        block[40..44].copy_from_slice(&hash_type.to_le_bytes());
        block[44..48].copy_from_slice(&offset.to_le_bytes());
        block[128..160].copy_from_slice(&[0xAB; 32]);
        block
    }

    #[test]
    fn parses_the_root_hash() {
        let seal = parse_seal(&meta(2, 0, 1, 128), 1135).unwrap();
        assert_eq!(seal.hash, HashType::Sha256);
        assert_eq!(seal.base_oid, 1135);
        assert_eq!(seal.root_hash, vec![0xAB; 32]);
    }

    /// A broken seal opens, and fails each verified node read instead.
    #[test]
    fn a_broken_seal_fails_verified_reads_only() {
        let mut seal = parse_seal(&meta(2, 1, 1, 128), 1).unwrap();
        assert!(seal.broken);
        assert!(matches!(
            seal.verify_node(7, &[], &[0xAB; 32]),
            Err(ApfsError::Unsupported(_))
        ));
        seal.verify = false;
        assert!(seal.verify_node(7, &[], &[0xAB; 32]).is_ok());
    }

    #[test]
    fn a_node_must_match_its_hash_while_verifying() {
        let mut seal = parse_seal(&meta(2, 0, 1, 128), 1).unwrap();
        let data = b"abc";
        let digest = HashType::Sha256.digest(data);
        assert_eq!(
            seal.verify_node(7, data, &digest).unwrap(),
            Some(digest.clone())
        );
        assert!(matches!(
            seal.verify_node(7, b"abd", &digest),
            Err(ApfsError::CorruptedData(_))
        ));
        seal.verify = false;
        // Nothing was verified, so there is no digest to cache it under.
        assert_eq!(seal.verify_node(7, b"abd", &digest).unwrap(), None);
        assert_eq!(seal.verify_node(7, data, &digest).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_and_out_of_bounds_seals() {
        assert!(matches!(
            parse_seal(&meta(0, 0, 1, 128), 1),
            Err(ApfsError::CorruptedData(_))
        ));
        assert!(matches!(
            parse_seal(&meta(2, 0, 1, 4090), 1),
            Err(ApfsError::CorruptedData(_))
        ));
        assert!(matches!(
            parse_seal(&meta(2, 0, 1, u32::MAX), 1),
            Err(ApfsError::CorruptedData(_))
        ));
    }
}
