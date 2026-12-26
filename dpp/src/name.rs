//! Unified raw filesystem name handling across APFS (UTF-8 bytes) and HFS+
//! (UTF-16 code units).

use std::borrow::Cow;
use std::fmt::Write as _;

use crate::error::{DppError, Result};

/// A filesystem entry name as stored on disk, without lossy decoding or
/// escaping.
///
/// APFS stores arbitrary non-NUL byte slices; HFS+ stores arbitrary UTF-16
/// code units (which may contain unpaired surrogates). Use [`Self::to_str`]
/// for strict Unicode decoding (failing loudly on invalid sequences) or
/// [`Self::to_escaped_display`] / [`Self::to_escaped_path_component`] when
/// rendering for a terminal or host filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FsName {
    /// Raw APFS directory-record name bytes (no trailing NUL).
    Bytes(Vec<u8>),
    /// Raw HFS+ catalog name UTF-16 code units.
    Utf16(Vec<u16>),
}

impl FsName {
    /// Decode strictly as UTF-8 (APFS) or UTF-16 (HFS+), failing loudly with
    /// [`DppError::InvalidPath`] on invalid bytes or unpaired surrogates.
    pub fn to_str(&self) -> Result<Cow<'_, str>> {
        match self {
            FsName::Bytes(bytes) => std::str::from_utf8(bytes).map(Cow::Borrowed).map_err(|_| {
                DppError::InvalidPath(format!("name is not valid UTF-8: {bytes:02x?}"))
            }),
            FsName::Utf16(units) => String::from_utf16(units).map(Cow::Owned).map_err(|_| {
                DppError::InvalidPath(format!("name is not valid UTF-16: {units:04X?}"))
            }),
        }
    }

    /// The underlying byte slice for APFS names.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            FsName::Bytes(bytes) => Some(bytes),
            FsName::Utf16(_) => None,
        }
    }

    /// The underlying UTF-16 code units for HFS+ names.
    pub fn as_utf16(&self) -> Option<&[u16]> {
        match self {
            FsName::Bytes(_) => None,
            FsName::Utf16(units) => Some(units),
        }
    }

    /// Raw on-disk byte representation: borrowed bytes for APFS, big-endian
    /// UTF-16 bytes for HFS+.
    pub fn raw_bytes(&self) -> Cow<'_, [u8]> {
        match self {
            FsName::Bytes(bytes) => Cow::Borrowed(bytes),
            FsName::Utf16(units) => {
                let mut out = Vec::with_capacity(units.len() * 2);
                for unit in units {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
                Cow::Owned(out)
            }
        }
    }

    /// Whether the stored name begins with `.`.
    pub fn is_dotfile(&self) -> bool {
        match self {
            FsName::Bytes(bytes) => bytes.first() == Some(&b'.'),
            FsName::Utf16(units) => units.first() == Some(&u16::from(b'.')),
        }
    }

    /// Injective string for terminals and logs.
    ///
    /// - APFS (`Bytes`): valid UTF-8 is kept except `\` → `\\` and `/` → `\x2f`;
    ///   each invalid byte becomes `\xNN`.
    /// - HFS+ (`Utf16`): valid scalar values are kept except `\` → `\\`; each
    ///   unpaired surrogate becomes `\u{xxxx}`. `/` is kept as `/`.
    pub fn to_escaped_display(&self) -> String {
        match self {
            FsName::Bytes(bytes) => escape_bytes(bytes),
            FsName::Utf16(units) => escape_utf16(units, false),
        }
    }

    /// Injective path/host component.
    ///
    /// - APFS (`Bytes`): same as [`Self::to_escaped_display`] (`\` → `\\`,
    ///   `/` → `\x2f`, invalid byte → `\xNN`).
    /// - HFS+ (`Utf16`): swaps `/` → `:` (macOS convention), `\` → `\\`, and
    ///   unpaired surrogate → `\u{xxxx}`.
    pub fn to_escaped_path_component(&self) -> String {
        match self {
            FsName::Bytes(bytes) => escape_bytes(bytes),
            FsName::Utf16(units) => escape_utf16(units, true),
        }
    }
}

fn escape_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '/' => out.push_str("\\x2f"),
                c => out.push(c),
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
    out
}

fn escape_utf16(units: &[u16], swap_slash: bool) -> String {
    let mut out = String::with_capacity(units.len());
    for decoded in char::decode_utf16(units.iter().copied()) {
        match decoded {
            Ok('\\') => out.push_str("\\\\"),
            Ok('/') if swap_slash => out.push(':'),
            Ok(c) => out.push(c),
            Err(unpaired) => {
                let _ = write!(out, "\\u{{{:04x}}}", unpaired.unpaired_surrogate());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_escaping_is_injective_and_to_str_is_strict() {
        let ff = FsName::Bytes(b"x\xff".to_vec());
        let fe = FsName::Bytes(b"x\xfe".to_vec());
        let lit_ff = FsName::Bytes(br"x\xff".to_vec());
        let slash = FsName::Bytes(b"a/b".to_vec());
        let lit_2f = FsName::Bytes(br"a\x2fb".to_vec());

        assert_eq!(ff.to_escaped_display(), r"x\xff");
        assert_eq!(fe.to_escaped_display(), r"x\xfe");
        assert_eq!(lit_ff.to_escaped_display(), r"x\\xff");
        assert_eq!(slash.to_escaped_display(), r"a\x2fb");
        assert_eq!(lit_2f.to_escaped_display(), r"a\\x2fb");

        assert!(ff.to_str().is_err());
        assert!(fe.to_str().is_err());
        assert_eq!(lit_ff.to_str().unwrap(), r"x\xff");
        assert_eq!(slash.to_str().unwrap(), "a/b");
    }

    #[test]
    fn utf16_escaping_is_injective_and_to_str_is_strict() {
        let s1 = FsName::Utf16(vec![0x0061, 0xD800]);
        let s2 = FsName::Utf16(vec![0x0061, 0xD801]);
        let lit = FsName::Utf16(r"a\u{d800}".encode_utf16().collect());
        let slash = FsName::Utf16("a/b".encode_utf16().collect());

        assert_eq!(s1.to_escaped_display(), r"a\u{d800}");
        assert_eq!(s2.to_escaped_display(), r"a\u{d801}");
        assert_eq!(lit.to_escaped_display(), r"a\\u{d800}");
        assert_eq!(slash.to_escaped_display(), "a/b");
        assert_eq!(slash.to_escaped_path_component(), "a:b");

        assert!(s1.to_str().is_err());
        assert!(s2.to_str().is_err());
        assert_eq!(lit.to_str().unwrap(), r"a\u{d800}");
        assert_eq!(s1.raw_bytes().as_ref(), &[0x00, 0x61, 0xD8, 0x00]);
    }
}
