//! A minimal Mach-O code-signature checker: an oracle for decompressed file
//! contents that owes nothing to the seal or to our decoders.
//!
//! Every `LC_CODE_SIGNATURE` points at a superblob whose CodeDirectories hash
//! each page of the binary. Matching every page hash is strong evidence that
//! the bytes are the ones Apple signed. Thin and fat (32- and 64-bit) files
//! are understood; anything else is [`Sig::None`].
//!
//! It reads untrusted data, so every offset is bounds-checked and every sum
//! checked: a malformed file is [`Sig::Bad`], never a panic.
//!
//! Layouts are from xnu `EXTERNAL_HEADERS/mach-o/loader.h`, `fat.h` and
//! `osfmk/kern/cs_blobs.h`. Ported from the `lzbm-assess` harness, without its
//! dyld shared cache support, which nothing compressed here needs.

use sha1::Sha1;
use sha2::{Digest, Sha256, Sha384};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sig {
    /// Not a Mach-O, or one with no code signature.
    None,
    /// Every page of every CodeDirectory matched.
    Ok { pages: u64 },
    /// A page hash mismatched, or the signature is malformed.
    Bad(String),
}

const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const MH_MAGIC: u32 = 0xfeed_face;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
const CSMAGIC_CODEDIRECTORY: u32 = 0xfade_0c02;
/// `CSSLOT_CODEDIRECTORY`, and the alternate slots after it.
const CSSLOT_CODEDIRECTORY: u32 = 0;
const CSSLOT_ALTERNATE: std::ops::Range<u32> = 0x1000..0x1005;
/// `CS_SUPPORTSSCATTER`, `CS_SUPPORTSCODELIMIT64`.
const CD_SCATTER: u32 = 0x20100;
const CD_CODELIMIT64: u32 = 0x20300;

fn bytes<const N: usize>(d: &[u8], at: usize) -> Option<[u8; N]> {
    d.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn be32(d: &[u8], at: usize) -> Option<u32> {
    bytes(d, at).map(u32::from_be_bytes)
}
fn be64(d: &[u8], at: usize) -> Option<u64> {
    bytes(d, at).map(u64::from_be_bytes)
}
fn le32(d: &[u8], at: usize) -> Option<u32> {
    bytes(d, at).map(u32::from_le_bytes)
}

fn bad(why: impl Into<String>) -> Sig {
    Sig::Bad(why.into())
}

/// Check every page hash of a thin or fat Mach-O.
pub fn verify(data: &[u8]) -> Sig {
    let magic = be32(data, 0);
    if magic != Some(FAT_MAGIC) && magic != Some(FAT_MAGIC_64) {
        return thin(data);
    }
    let is64 = magic == Some(FAT_MAGIC_64);
    let Some(count) = be32(data, 4) else {
        return Sig::None;
    };
    // Java class files share 0xcafebabe; their minor version is far larger.
    if count == 0 || count > 64 {
        return Sig::None;
    }
    let (mut pages, mut signed) = (0, false);
    for i in 0..count as usize {
        let (offset, size) = if is64 {
            let entry = 8 + i * 32;
            (be64(data, entry + 8), be64(data, entry + 16))
        } else {
            let entry = 8 + i * 20;
            (
                be32(data, entry + 8).map(u64::from),
                be32(data, entry + 12).map(u64::from),
            )
        };
        let (Some(offset), Some(size)) = (offset, size) else {
            return bad(format!("fat arch {i} past end of header"));
        };
        let slice = usize::try_from(offset)
            .ok()
            .zip(usize::try_from(size).ok())
            .and_then(|(at, len)| data.get(at..at.checked_add(len)?));
        let Some(slice) = slice else {
            return bad(format!("fat slice {i} out of range"));
        };
        match thin(slice) {
            Sig::Ok { pages: p } => {
                pages += p;
                signed = true;
            }
            // A fat file signs every slice; an unsigned one is not an oracle.
            Sig::None => return bad(format!("fat slice {i} is unsigned")),
            other => return other,
        }
    }
    if signed { Sig::Ok { pages } } else { Sig::None }
}

/// Check one thin Mach-O: little-endian, as every Apple platform in use.
fn thin(d: &[u8]) -> Sig {
    let header = match le32(d, 0) {
        Some(MH_MAGIC_64) => 32,
        Some(MH_MAGIC) => 28,
        _ => return Sig::None,
    };
    let Some(ncmds) = le32(d, 16) else {
        return bad("short Mach-O header");
    };
    let mut at: usize = header;
    for _ in 0..ncmds {
        let (Some(cmd), Some(size)) = (le32(d, at), le32(d, at.saturating_add(4))) else {
            return bad("load command out of range");
        };
        if cmd == LC_CODE_SIGNATURE {
            return match le32(d, at + 8) {
                Some(offset) => superblob(d, offset as usize),
                None => bad("short LC_CODE_SIGNATURE"),
            };
        }
        if size < 8 {
            return bad("load command size < 8");
        }
        let Some(next) = at.checked_add(size as usize) else {
            return bad("load command size overflows");
        };
        at = next;
    }
    Sig::None
}

fn superblob(file: &[u8], offset: usize) -> Sig {
    let Some(blob) = file.get(offset..) else {
        return bad("signature offset past end");
    };
    if be32(blob, 0) != Some(CSMAGIC_EMBEDDED_SIGNATURE) {
        return bad(format!("superblob magic {:x?}", be32(blob, 0)));
    }
    let Some(count) = be32(blob, 8) else {
        return bad("short superblob");
    };
    let (mut pages, mut directories) = (0, 0);
    for i in 0..count.min(64) as usize {
        let (Some(slot), Some(at)) = (be32(blob, 12 + i * 8), be32(blob, 16 + i * 8)) else {
            return bad("blob index out of range");
        };
        if slot != CSSLOT_CODEDIRECTORY && !CSSLOT_ALTERNATE.contains(&slot) {
            continue;
        }
        let Some(cd) = blob.get(at as usize..) else {
            return bad("CodeDirectory offset past end");
        };
        if be32(cd, 0) != Some(CSMAGIC_CODEDIRECTORY) {
            continue;
        }
        match code_directory(file, cd) {
            Ok(p) => {
                pages += p;
                directories += 1;
            }
            Err(why) => return Sig::Bad(why),
        }
    }
    if directories == 0 {
        bad("no CodeDirectory")
    } else {
        Sig::Ok { pages }
    }
}

/// Check every code page `cd` hashes; returns the page count.
fn code_directory(file: &[u8], cd: &[u8]) -> Result<u64, String> {
    let short = || "short CodeDirectory".to_string();
    let field = |at| be32(cd, at).ok_or_else(short);
    let version = field(8)?;
    let hash_offset = field(16)? as usize;
    let code_slots = field(28)? as usize;
    let mut limit = u64::from(field(32)?);
    let hash_size = usize::from(*cd.get(36).ok_or_else(short)?);
    let hash_type = *cd.get(37).ok_or_else(short)?;
    let page_shift = *cd.get(39).ok_or_else(short)?;
    if version >= CD_SCATTER && field(44)? != 0 {
        return Err("scatter vector unsupported".into());
    }
    if version >= CD_CODELIMIT64 {
        let limit64 = be64(cd, 56).ok_or_else(short)?;
        if limit64 != 0 {
            limit = limit64;
        }
    }
    let limit = usize::try_from(limit).map_err(|_| "code limit too large")?;
    let page = match page_shift {
        0 => limit.max(1),
        1..32 => 1usize << page_shift,
        _ => return Err(format!("page shift {page_shift}")),
    };
    for i in 0..code_slots {
        let start = i.checked_mul(page).ok_or("page offset overflows")?;
        let end = start.saturating_add(page).min(limit);
        let chunk = file
            .get(start..end)
            .ok_or_else(|| format!("page {i} past end of file"))?;
        let slot = i
            .checked_mul(hash_size)
            .and_then(|at| at.checked_add(hash_offset))
            .and_then(|at| cd.get(at..at.checked_add(hash_size)?))
            .ok_or("hash slot out of range")?;
        let got = match hash_type {
            1 => Sha1::digest(chunk).to_vec(),
            // SHA-256, and SHA-256 truncated to 20 bytes.
            2 | 3 => Sha256::digest(chunk).to_vec(),
            4 => Sha384::digest(chunk).to_vec(),
            t => return Err(format!("hash type {t}")),
        };
        if got.get(..hash_size) != Some(slot) {
            return Err(format!("page {i} hash mismatch (hash type {hash_type})"));
        }
    }
    Ok(code_slots as u64)
}
