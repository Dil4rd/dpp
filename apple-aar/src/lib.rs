//! # apple-aar
//!
//! A streaming reader for Apple Archive (`.aar`), the format `aa archive`
//! writes and iOS OTA payloads carry.
//!
//! An archive is a sequence of entries, each a header of typed fields
//! (`AA01`, or `YAA1` in OTA payloads) followed by its blobs, optionally
//! inside a `pbz?` compression container. [`open`] sniffs which, and
//! [`EntryReader`] walks the entries without buffering file data.
//!
//! ```no_run
//! let mut entries = apple_aar::open_path("archive.aar")?;
//! while let Some(entry) = entries.next() {
//!     let mut entry = entry?;
//!     // `aa list -v`, byte for byte.
//!     println!("{}", apple_aar::list_line(entry.header()));
//!     // The data, checked against its SH2/CKS digests as it streams.
//!     std::io::copy(&mut entry.verified_data()?, &mut std::io::sink())?;
//!     for xattr in entry.xattrs()? {
//!         println!("  {}", String::from_utf8_lossy(xattr.name()));
//!     }
//! }
//! # Ok::<(), apple_aar::Error>(())
//! ```
//!
//! An unknown field key with a known type is kept and listed
//! ([`Field::is_modelled`]); an unknown entry type is listed and counted
//! ([`EntryReader::unmodelled_entries`]). An unknown type character is fatal,
//! since its size, and so the rest of the stream, is unknown.
//!
//! Encrypted archives (`AEA1`) are detected and refused. See
//! `docs/FORMATS.md` for the format as observed.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod digest;
mod error;
mod field;
mod list;
mod open;
mod reader;
mod xattr;

pub use digest::{DigestKind, Verifier, VerifyingReader};
pub use error::{Error, Result};
pub use field::{EntryKind, Field, FieldValue, Header, Key, Magic, Timestamp};
pub use list::list_line;
pub use open::{Source, open, open_path, open_with_limits};
pub use reader::{DataReader, Entry, EntryReader, Limits};
pub use xattr::{Xattr, parse_xattrs};

/// The container codec, re-exported from `pbzx`.
pub use pbzx::Codec;
