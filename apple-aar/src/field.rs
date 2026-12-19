//! Entry headers and their fields.

use std::collections::HashSet;

use crate::error::{Error, Result};

/// A three-character field key, such as `*b"PAT"`.
pub type Key = [u8; 3];

/// Size of an entry's magic plus its u16 header size.
pub(crate) const PREFIX_LEN: usize = 6;

/// Which entry magic a header carries.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Magic {
    /// `AA01`, written by `aa archive`.
    Aa01,
    /// `YAA1`, used in iOS OTA payloads. Its header layout is the same.
    Yaa1,
}

impl Magic {
    pub(crate) fn from_bytes(b: [u8; 4]) -> Option<Self> {
        match &b {
            b"AA01" => Some(Self::Aa01),
            b"YAA1" => Some(Self::Yaa1),
            _ => None,
        }
    }

    /// The four magic bytes.
    pub fn bytes(self) -> [u8; 4] {
        match self {
            Self::Aa01 => *b"AA01",
            Self::Yaa1 => *b"YAA1",
        }
    }
}

/// A time as the archive stores it.
///
/// Type `T` fields carry seconds and nanoseconds; type `S` fields carry
/// seconds only, and `nanos` is `None` for them. OTA payloads use `S`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Timestamp {
    /// Seconds since the Unix epoch.
    pub secs: i64,
    /// Nanoseconds, when the field has them.
    pub nanos: Option<u32>,
}

/// A field's decoded value.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    /// Type `*`: present, with no value.
    Flag,
    /// Types `1`, `2`, `4`, `8`: a little-endian unsigned integer.
    UInt(u64),
    /// Types `S` and `T`.
    Timestamp(Timestamp),
    /// Types `F`, `G`, `H`, `I`, `J`: 4, 20, 32, 48 or 64 raw bytes, the
    /// sizes of CRC-32, SHA-1, SHA-256, SHA-384 and SHA-512.
    Bytes(Vec<u8>),
    /// Type `P`: a u16-length string. Not necessarily UTF-8.
    String(Vec<u8>),
    /// Types `A`, `B`, `C`: the size of a blob that follows the header.
    Blob(u64),
}

/// One field of a header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    key: Key,
    ty: u8,
    value: FieldValue,
}

/// Keys this crate gives a meaning to. Observed in the samples, except
/// `DEV`, `BTM`, `SH3` and `SH5`, which follow the observed naming of their
/// siblings (`CTM`/`MTM`, `SH1`/`SH2`) and are provisional.
const MODELLED: &[&Key] = &[
    b"TYP", b"PAT", b"LNK", b"DEV", b"UID", b"GID", b"MOD", b"FLG", b"MTM", b"CTM", b"BTM", b"SIZ",
    b"CKS", b"SH1", b"SH2", b"SH3", b"SH5", b"DAT", b"XAT", b"HLC",
];

impl Field {
    /// The three-character key.
    pub fn key(&self) -> Key {
        self.key
    }

    /// The type character, as stored.
    pub fn type_char(&self) -> u8 {
        self.ty
    }

    /// The decoded value.
    pub fn value(&self) -> &FieldValue {
        &self.value
    }

    /// Whether this crate models the key. An unmodelled key with a known type
    /// is kept and listed; only its meaning is unknown. `AFT`, `YAF` and `YEC`
    /// in OTA payloads are examples.
    pub fn is_modelled(&self) -> bool {
        MODELLED.contains(&&self.key)
    }
}

/// The type of entry, from the `TYP` field.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    /// `F`
    File,
    /// `D`
    Directory,
    /// `L`
    Symlink,
    /// `M`: metadata, such as the first entry of an OTA `.ecc` stream.
    Metadata,
    /// `P`. Provisional: unobserved; the letter is from `aa`'s entry types.
    Fifo,
    /// `C`. Provisional, as for `Fifo`.
    CharDevice,
    /// `B`. Provisional, as for `Fifo`.
    BlockDevice,
    /// `S`. Provisional, as for `Fifo`.
    Socket,
    /// Any other letter. Listed and counted, not refused.
    Unmodelled(u8),
}

impl EntryKind {
    fn from_byte(b: u8) -> Self {
        match b {
            b'F' => Self::File,
            b'D' => Self::Directory,
            b'L' => Self::Symlink,
            b'M' => Self::Metadata,
            b'P' => Self::Fifo,
            b'C' => Self::CharDevice,
            b'B' => Self::BlockDevice,
            b'S' => Self::Socket,
            other => Self::Unmodelled(other),
        }
    }
}

/// An entry header: the fields between the magic and the blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    magic: Magic,
    offset: u64,
    size: u16,
    fields: Vec<Field>,
}

impl Header {
    /// Parse the fields of a header whose magic and size were already read.
    ///
    /// `body` is the `size - 6` bytes after the size field; `offset` is the
    /// entry's stream offset, for errors.
    pub(crate) fn parse(magic: Magic, offset: u64, size: u16, body: &[u8]) -> Result<Self> {
        let mut fields = Vec::new();
        let mut seen = HashSet::new();
        let mut p = 0usize;
        while p < body.len() {
            let at = offset + (PREFIX_LEN + p) as u64;
            let mut key = [0u8; 3];
            let got = body.get(p..).unwrap_or_default();
            let n = got.len().min(3);
            key[..n].copy_from_slice(&got[..n]);
            let overrun = || Error::FieldOverrun { offset: at, key };
            let ty = *body.get(p + 3).ok_or_else(overrun)?;
            p += 4;
            let mut take = |len: usize| -> Result<&[u8]> {
                let end = p.checked_add(len).ok_or_else(overrun)?;
                let bytes = body.get(p..end).ok_or_else(overrun)?;
                p = end;
                Ok(bytes)
            };
            let uint = |b: &[u8]| {
                let mut v = [0u8; 8];
                v[..b.len()].copy_from_slice(b);
                u64::from_le_bytes(v)
            };
            let value = match ty {
                // Unobserved, but the only fixed-size type with no payload.
                b'*' => FieldValue::Flag,
                b'1' | b'2' | b'4' | b'8' => FieldValue::UInt(uint(take((ty - b'0') as usize)?)),
                b'S' => FieldValue::Timestamp(Timestamp {
                    secs: uint(take(8)?) as i64,
                    nanos: None,
                }),
                b'T' => {
                    let b = take(12)?;
                    FieldValue::Timestamp(Timestamp {
                        secs: uint(&b[..8]) as i64,
                        nanos: Some(uint(&b[8..]) as u32),
                    })
                }
                b'F' => FieldValue::Bytes(take(4)?.to_vec()),
                b'G' => FieldValue::Bytes(take(20)?.to_vec()),
                b'H' => FieldValue::Bytes(take(32)?.to_vec()),
                b'I' => FieldValue::Bytes(take(48)?.to_vec()),
                b'J' => FieldValue::Bytes(take(64)?.to_vec()),
                b'P' => {
                    let len = uint(take(2)?) as usize;
                    FieldValue::String(take(len)?.to_vec())
                }
                b'A' => FieldValue::Blob(uint(take(2)?)),
                b'B' => FieldValue::Blob(uint(take(4)?)),
                b'C' => FieldValue::Blob(uint(take(8)?)),
                // DELIBERATE(fatal): the type character is the field's size,
                // so an unknown one leaves the rest of the header, and the
                // blobs after it, unreadable.
                _ => {
                    return Err(Error::UnknownFieldType {
                        offset: at,
                        key,
                        ty,
                    });
                }
            };
            // PROVISIONAL(anomaly-channel): fail now, report once there is
            // somewhere to report to. The header and blob sizes stay in step,
            // so the blast radius is this entry, but which value is meant is
            // ambiguous.
            if !seen.insert(key) {
                return Err(Error::DuplicateField { offset: at, key });
            }
            fields.push(Field { key, ty, value });
        }
        Ok(Self {
            magic,
            offset,
            size,
            fields,
        })
    }

    /// The entry magic.
    pub fn magic(&self) -> Magic {
        self.magic
    }

    /// Stream offset of the entry's magic, in the decompressed stream.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The header size field: magic, size and fields, not the blobs.
    pub fn header_size(&self) -> u16 {
        self.size
    }

    /// Every field, in header order.
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The fields whose keys this crate does not model.
    pub fn unmodelled_fields(&self) -> impl Iterator<Item = &Field> {
        self.fields.iter().filter(|f| !f.is_modelled())
    }

    /// A field's value by key.
    pub fn get(&self, key: &Key) -> Option<&FieldValue> {
        self.fields.iter().find(|f| &f.key == key).map(|f| &f.value)
    }

    fn uint(&self, key: &Key) -> Option<u64> {
        match self.get(key)? {
            FieldValue::UInt(v) => Some(*v),
            _ => None,
        }
    }

    fn string(&self, key: &Key) -> Option<&[u8]> {
        match self.get(key)? {
            FieldValue::String(v) => Some(v),
            _ => None,
        }
    }

    fn time(&self, key: &Key) -> Option<Timestamp> {
        match self.get(key)? {
            FieldValue::Timestamp(t) => Some(*t),
            _ => None,
        }
    }

    /// The entry type (`TYP`), if present and a single byte.
    pub fn kind(&self) -> Option<EntryKind> {
        let v = self.uint(b"TYP")?;
        u8::try_from(v).ok().map(EntryKind::from_byte)
    }

    /// The path (`PAT`), as stored: relative, not necessarily UTF-8. The root
    /// directory has an empty path.
    pub fn path(&self) -> Option<&[u8]> {
        self.string(b"PAT")
    }

    /// The symlink target (`LNK`).
    pub fn link_target(&self) -> Option<&[u8]> {
        self.string(b"LNK")
    }

    /// Owner user ID (`UID`).
    pub fn uid(&self) -> Option<u64> {
        self.uint(b"UID")
    }

    /// Owner group ID (`GID`).
    pub fn gid(&self) -> Option<u64> {
        self.uint(b"GID")
    }

    /// Permission bits (`MOD`), without the file type.
    pub fn mode(&self) -> Option<u64> {
        self.uint(b"MOD")
    }

    /// BSD file flags (`FLG`).
    pub fn flags(&self) -> Option<u64> {
        self.uint(b"FLG")
    }

    /// Modification time (`MTM`).
    pub fn mtime(&self) -> Option<Timestamp> {
        self.time(b"MTM")
    }

    /// Status change time (`CTM`).
    pub fn ctime(&self) -> Option<Timestamp> {
        self.time(b"CTM")
    }

    /// The `SIZ` field. In an OTA `.ecc` stream it gives the size of the data
    /// the paired payload carries for the same path.
    pub fn size(&self) -> Option<u64> {
        self.uint(b"SIZ")
    }

    /// Size of the entry's data blob (`DAT`), if it has one.
    pub fn data_size(&self) -> Option<u64> {
        match self.get(b"DAT")? {
            FieldValue::Blob(n) => Some(*n),
            _ => None,
        }
    }

    /// Blob keys and sizes, in the order their bytes follow the header.
    pub fn blobs(&self) -> impl Iterator<Item = (Key, u64)> + '_ {
        self.fields.iter().filter_map(|f| match f.value {
            FieldValue::Blob(n) => Some((f.key, n)),
            _ => None,
        })
    }
}
