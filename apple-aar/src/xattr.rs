//! Extended attributes: the `XAT` blob.

use crate::error::{Error, Result};

/// One extended attribute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xattr {
    name: Vec<u8>,
    value: Vec<u8>,
}

impl Xattr {
    /// The attribute name, without its NUL terminator.
    pub fn name(&self) -> &[u8] {
        &self.name
    }

    /// The attribute value.
    pub fn value(&self) -> &[u8] {
        &self.value
    }
}

/// Parse an `XAT` blob into its records.
///
/// Each record is a u32 LE length counting the whole record, its four length
/// bytes included, then the NUL-terminated name, then the value filling the
/// rest. `aa archive` writes `20 00 00 00`, `com.example.test\0`,
/// `xattr value` for a 32-byte record.
pub fn parse_xattrs(blob: &[u8]) -> Result<Vec<Xattr>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < blob.len() {
        let bad = |reason| Error::BadXattr { at, reason };
        let len_bytes = blob
            .get(at..at + 4)
            .ok_or_else(|| bad("truncated length"))?;
        let len = u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]);
        let len = usize::try_from(len).map_err(|_| bad("length out of range"))?;
        if len < 5 {
            return Err(bad("record shorter than its length and a NUL"));
        }
        let end = at
            .checked_add(len)
            .ok_or_else(|| bad("length out of range"))?;
        let record = blob
            .get(at + 4..end)
            .ok_or_else(|| bad("record runs past the blob"))?;
        let nul = record
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| bad("name has no NUL terminator"))?;
        out.push(Xattr {
            name: record[..nul].to_vec(),
            value: record[nul + 1..].to_vec(),
        });
        at = end;
    }
    Ok(out)
}
