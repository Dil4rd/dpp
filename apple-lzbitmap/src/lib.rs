//! A strict decoder for Apple's LZBITMAP compression.
//!
//! LZBITMAP is the codec behind decmpfs compression types 13 and 14 on APFS
//! (macOS 12 and later) and `COMPRESSION_LZBITMAP` in Apple's Compression
//! framework. Apple has not published the format; the layout here is the one
//! reverse-engineered by [libzbitmap], and the rules beyond it are documented
//! beside each check in [`decode`].
//!
//! ```
//! // "hello" in one stored chunk, then the end chunk.
//! let stream = b"ZBM\x09\x0b\x00\x00\x05\x00\x00hello\x06\x00\x00\x00\x00\x00";
//!
//! // The decoded length is known, as in decmpfs: decode into a buffer of it.
//! let mut out = [0u8; 5];
//! apple_lzbitmap::decode_into(stream, &mut out)?;
//! assert_eq!(&out, b"hello");
//!
//! // Or let the decoder size the output, up to a limit.
//! let out = apple_lzbitmap::decode_to_vec(stream, 64 * 1024)?;
//! assert_eq!(out, b"hello");
//! # Ok::<(), apple_lzbitmap::Error>(())
//! ```
//!
//! # Strictness
//!
//! The input is untrusted. The crate has no `unsafe` code and no
//! dependencies, and no input makes it panic. Output never exceeds the
//! caller's buffer or limit, and nothing is allocated from a size the input
//! declares. A stream is refused, not repaired, when any part of it goes
//! unused or disagrees with another part: trailing bytes after the end chunk,
//! leftover literals, distances, masks or selectors, overlapping or
//! out-of-order areas, copies from before the output's start or into the step
//! being written. `docs/FORMATS.md` lists every rule and its source.
//!
//! # Framing
//!
//! One call decodes one *stream*: signature, chunks of up to 32 KiB each,
//! end chunk. Containers that split a file into several streams frame them
//! themselves, and that framing is not this crate's business:
//!
//! - **decmpfs type 14** keeps a table of little-endian `u32` offsets at the
//!   start of the resource fork, one stream per 64 KiB of file;
//! - **decmpfs type 13** keeps the stream inline after the 16-byte attribute
//!   header;
//! - in both, a block whose first byte has a low nibble of `0xF` is stored
//!   rather than compressed, and never reaches this decoder.
//!
//! Apple's `compression_stream` API has no documented framing for LZBITMAP,
//! so none is offered here.
//!
//! # Encoding
//!
//! Decode only. An encoder is planned as an `encode` module behind an
//! off-by-default `encode` feature, mirroring [`decode`]; adding it will not
//! change anything here.
//!
//! # `no_std`
//!
//! The crate is `no_std` and needs only `alloc`, for [`decode_to_vec`].
//!
//! [libzbitmap]: https://github.com/eafer/libzbitmap

#![no_std]
#![forbid(unsafe_code)]
#![warn(missing_docs)]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod decode;
mod error;

pub use decode::{decode_into, decode_to_vec};
pub use error::Error;
