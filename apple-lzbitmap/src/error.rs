//! The decoder's error type.
//!
//! Hand-written rather than derived with `thiserror`, which every other crate
//! in this workspace uses: the derive would be this crate's only dependency,
//! for six `Display` arms.

use core::fmt;

/// Why a stream was refused.
///
/// Every variant means the output is unusable; none is a partial success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The input does not open with an LZBITMAP signature: `ZBM` and a fourth
    /// byte of 8, 9, 12 or 13.
    BadSignature,

    /// The input ends before the stream's end chunk.
    Truncated,

    /// Bytes follow the end chunk. `offset` is where they start.
    TrailingData {
        /// Offset of the first byte after the end chunk.
        offset: usize,
    },

    /// A chunk breaks a rule of the format.
    Corrupt {
        /// Offset of the chunk's first byte in the input.
        chunk_offset: usize,
        /// The rule it breaks. Human-readable; not a stable identifier.
        reason: &'static str,
    },

    /// The stream decodes to more than the output buffer or limit allows.
    /// Decoding stops at the chunk that would cross it.
    OutputTooLong {
        /// The buffer length or limit that would have been exceeded.
        limit: usize,
    },

    /// The stream decodes to fewer bytes than the output buffer holds.
    OutputTooShort {
        /// The buffer length the caller expected to be filled.
        expected: usize,
        /// The bytes the stream actually produced.
        actual: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadSignature => f.write_str("not an LZBITMAP stream: bad signature"),
            Error::Truncated => f.write_str("LZBITMAP stream ends before its end chunk"),
            Error::TrailingData { offset } => {
                write!(f, "data after the LZBITMAP end chunk at offset {offset}")
            }
            Error::Corrupt {
                chunk_offset,
                reason,
            } => write!(
                f,
                "corrupt LZBITMAP chunk at offset {chunk_offset}: {reason}"
            ),
            Error::OutputTooLong { limit } => {
                write!(f, "LZBITMAP stream decodes to more than {limit} bytes")
            }
            Error::OutputTooShort { expected, actual } => write!(
                f,
                "LZBITMAP stream decodes to {actual} bytes, expected {expected}"
            ),
        }
    }
}

impl core::error::Error for Error {}
