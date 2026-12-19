//! Error type.

use std::io;

use thiserror::Error;

use crate::field::Key;

/// Errors from reading an Apple Archive.
///
/// Deliberately not `#[non_exhaustive]`, like `apfs::ApfsError`: a binding
/// that matches it exhaustively then fails to build when a variant is added,
/// instead of letting it fall silently into a catch-all.
#[derive(Debug, Error)]
pub enum Error {
    /// An I/O error from the underlying reader.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// The `pbz?` container around the entry stream failed to decode.
    #[error("container: {0}")]
    Pbzx(#[from] pbzx::PbzxError),

    /// An entry does not start with `AA01` or `YAA1`, or the input is not an
    /// archive at all.
    #[error("bad magic {magic:02x?} at offset {offset}")]
    BadMagic {
        /// Stream offset of the entry.
        offset: u64,
        /// The bytes found.
        magic: [u8; 4],
    },

    /// A header size smaller than its own magic and size field.
    #[error("header size {size} at offset {offset} is less than 6")]
    HeaderTooSmall {
        /// Stream offset of the entry.
        offset: u64,
        /// The declared header size.
        size: u16,
    },

    /// A field type character this reader does not know. Its size is
    /// therefore unknown, and the rest of the header cannot be read.
    #[error("unknown type {ty:#04x} for field {} at offset {offset}", String::from_utf8_lossy(.key))]
    UnknownFieldType {
        /// Stream offset of the field.
        offset: u64,
        /// The field key.
        key: Key,
        /// The type character.
        ty: u8,
    },

    /// A field runs past the end of its header.
    #[error("field {} at offset {offset} overruns its header", String::from_utf8_lossy(.key))]
    FieldOverrun {
        /// Stream offset of the field.
        offset: u64,
        /// The field key, as far as it was read.
        key: Key,
    },

    /// The same key appears twice in one header.
    #[error("field {} repeated at offset {offset}", String::from_utf8_lossy(.key))]
    DuplicateField {
        /// Stream offset of the second occurrence.
        offset: u64,
        /// The field key.
        key: Key,
    },

    /// The stream ends inside a header or a blob.
    #[error("stream truncated at offset {offset}")]
    Truncated {
        /// Stream offset at which bytes ran out.
        offset: u64,
    },

    /// A blob to be held in memory is larger than [`Limits`](crate::Limits)
    /// allow.
    #[error("blob {} of {size} bytes at offset {offset} exceeds the limit of {limit}", String::from_utf8_lossy(.key))]
    BlobTooLarge {
        /// Stream offset of the blob.
        offset: u64,
        /// The blob's key.
        key: Key,
        /// Its declared size.
        size: u64,
        /// The limit it exceeds.
        limit: u64,
    },

    /// The entry's data was already read past, to reach a later blob.
    #[error("the entry's data was already consumed")]
    DataConsumed,

    /// The entry's data does not match a digest its header carries.
    #[error("data does not match its {} digest", String::from_utf8_lossy(.key))]
    DigestMismatch {
        /// The digest field: `CKS`, `SH1`, `SH2`, `SH3` or `SH5`.
        key: Key,
    },

    /// A malformed extended-attribute (`XAT`) record.
    #[error("bad xattr record at byte {at} of the XAT blob: {reason}")]
    BadXattr {
        /// Byte offset of the record within the blob.
        at: usize,
        /// What is wrong with it.
        reason: &'static str,
    },

    /// A well-formed input this reader does not handle, such as an encrypted
    /// archive (`AEA1`).
    #[error("unsupported: {0}")]
    Unsupported(String),
}

/// Result alias.
pub type Result<T> = std::result::Result<T, Error>;

/// Unwrap a container error that crossed a [`std::io::Read`] boundary.
pub(crate) fn from_io(e: io::Error) -> Error {
    match e.downcast::<pbzx::PbzxError>() {
        Ok(p) => Error::Pbzx(p),
        Err(e) => Error::Io(e),
    }
}
