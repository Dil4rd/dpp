//! `aa list -v` rendering.

use std::fmt::Write as _;

use crate::field::{FieldValue, Header};

/// Render one entry as `aa list -v` prints it, without the newline.
///
/// Reproduces macOS 26.3's `aa list -v` byte for byte on every sample: the
/// `TYP` letter first, then each other field in header order. Blobs print as
/// `KEY[size]`, strings as `KEY=value`, times as `secs.nnnnnnnnn` (zero
/// nanoseconds for seconds-only fields), `MOD` in five octal digits, `FLG` as
/// eight hex digits, `CKS` and other type `F` fields as decimal, other digests
/// as lowercase hex, flags as the bare key, and integers in decimal.
///
/// A path that is not UTF-8 is printed lossily. How `aa` prints one is
/// unobserved, so that case is provisional.
pub fn list_line(header: &Header) -> String {
    let mut out = String::new();
    match header.get(b"TYP") {
        Some(FieldValue::UInt(v)) => match u8::try_from(*v) {
            Ok(b) if b.is_ascii_graphic() => out.push(char::from(b)),
            _ => out.push('?'),
        },
        _ => out.push('?'),
    }
    for field in header.fields() {
        let key = field.key();
        if &key == b"TYP" {
            continue;
        }
        out.push(' ');
        out.push_str(&String::from_utf8_lossy(&key));
        // Writing to a String cannot fail.
        let _ = match field.value() {
            FieldValue::Blob(n) => write!(out, "[{n}]"),
            FieldValue::String(s) => write!(out, "={}", String::from_utf8_lossy(s)),
            FieldValue::Timestamp(t) => {
                write!(out, "={}.{:09}", t.secs, t.nanos.unwrap_or(0))
            }
            FieldValue::Bytes(b) if &key == b"CKS" || field.type_char() == b'F' => {
                let mut v = [0u8; 8];
                let n = b.len().min(8);
                v[..n].copy_from_slice(&b[..n]);
                write!(out, "={}", u64::from_le_bytes(v))
            }
            FieldValue::Bytes(b) => {
                out.push('=');
                b.iter().try_for_each(|x| write!(out, "{x:02x}"))
            }
            FieldValue::UInt(v) if &key == b"MOD" => write!(out, "={v:05o}"),
            FieldValue::UInt(v) if &key == b"FLG" => write!(out, "=0x{v:08x}"),
            FieldValue::UInt(v) => write!(out, "={v}"),
            FieldValue::Flag => Ok(()),
        };
    }
    out
}
