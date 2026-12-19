//! Per-chunk decoding for every `pbz?` codec.
//!
//! Every decoder here is bounded by the chunk header's untrusted raw size: it
//! emits at most that many bytes plus one, and fails if the chunk decodes to
//! anything other than exactly that size. A chunk whose compressed size equals
//! its raw size is stored, whatever the codec, and never reaches this module.

use std::io::{ErrorKind, Read, Write};

use lzma_rust2::XzReader;

use crate::error::{PbzxError, Result};
use crate::format::Codec;

mod lz4;

/// Size of the buffer a decoded chunk is streamed through.
const DECODE_BUF_LEN: usize = 64 * 1024;

/// Decode one compressed chunk into `out`, returning the bytes written.
///
/// `declared` is the chunk header's raw size and `offset` the chunk's
/// position, for errors.
pub(crate) fn decode_chunk<W: Write>(
    codec: Codec,
    data: &[u8],
    declared: u64,
    offset: u64,
    out: &mut W,
) -> Result<u64> {
    match codec {
        Codec::Lzma => {
            // Each chunk holds exactly one xz stream, so concatenated streams
            // are not expected and are treated as trailing garbage rather than
            // silently decoded.
            let mut decoder = XzReader::new(data, false);
            copy_bounded(&mut decoder, declared, offset, codec, out)
        }
        Codec::Zlib => {
            let mut decoder = flate2::bufread::ZlibDecoder::new(data);
            let n = copy_bounded(&mut decoder, declared, offset, codec, out)?;
            if decoder.total_in() != data.len() as u64 {
                return Err(trailing(offset, codec, decoder.total_in(), data.len()));
            }
            Ok(n)
        }
        Codec::Lzfse => decode_lzfse(data, declared, offset, out),
        Codec::Lzbitmap => decode_lzbitmap(data, declared, offset, out),
        Codec::Lz4 => lz4::decode_bv41(data, declared, offset, out),
    }
}

fn invalid(offset: u64, message: String) -> PbzxError {
    PbzxError::InvalidChunk { offset, message }
}

fn trailing(offset: u64, codec: Codec, used: u64, len: usize) -> PbzxError {
    invalid(
        offset,
        format!(
            "{} stream ends after {used} of the chunk's {len} bytes",
            codec.name()
        ),
    )
}

/// Copy a decoder's output to `out`, reading at most one byte past `declared`.
///
/// Stopping one byte past it rejects a bomb that declares a small size after a
/// single extra byte, instead of inflating the whole stream before comparing.
/// A valid chunk still decodes to its end, so the codec's own integrity check
/// runs.
fn copy_bounded<R: Read, W: Write>(
    decoder: &mut R,
    declared: u64,
    offset: u64,
    codec: Codec,
    out: &mut W,
) -> Result<u64> {
    let limit = declared.checked_add(1).ok_or_else(|| {
        invalid(
            offset,
            format!("declared raw size {declared} is out of range"),
        )
    })?;
    let mut decoder = decoder.take(limit);
    let mut buf = vec![0u8; DECODE_BUF_LEN];
    let mut total = 0u64;

    loop {
        let n = match decoder.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(PbzxError::Decompression(format!(
                    "Failed to decompress {} chunk at offset {offset}: {e}",
                    codec.name()
                )));
            }
        };
        // Cannot overflow: `take` caps the total at `limit`.
        total += n as u64;
        if total > declared {
            return Err(invalid(
                offset,
                format!("Decompressed size mismatch: expected {declared}, got more"),
            ));
        }
        out.write_all(&buf[..n])?;
    }

    if total != declared {
        return Err(invalid(
            offset,
            format!("Decompressed size mismatch: expected {declared}, got {total}"),
        ));
    }
    Ok(total)
}

/// LZFSE through the ring decoder, which streams with fixed-size buffers.
///
/// `lzfse_rust::decode_bytes` grows its output to whatever the stream
/// produces, so a small chunk could inflate without limit before the length
/// check ran.
fn decode_lzfse<W: Write>(data: &[u8], declared: u64, offset: u64, out: &mut W) -> Result<u64> {
    thread_local! {
        // The ring decoder allocates sizeable ring buffers; reusing one per
        // thread keeps that cost out of every chunk.
        static DECODER: std::cell::RefCell<lzfse_rust::LzfseRingDecoder> =
            std::cell::RefCell::default();
    }
    DECODER.with_borrow_mut(|decoder| {
        let mut reader = decoder.reader_bytes(data);
        copy_bounded(&mut reader, declared, offset, Codec::Lzfse, out)
    })
}

/// LZBITMAP: the chunk is exactly one stream, with no slack after its end
/// chunk, so `decode_to_vec` refuses trailing bytes itself. It grows its
/// output a chunk at a time and never past `declared`, so the declared size
/// drives no allocation the input does not back.
fn decode_lzbitmap<W: Write>(data: &[u8], declared: u64, offset: u64, out: &mut W) -> Result<u64> {
    let limit = usize::try_from(declared).map_err(|_| {
        invalid(
            offset,
            format!("declared raw size {declared} is out of range"),
        )
    })?;
    let decoded = apple_lzbitmap::decode_to_vec(data, limit).map_err(|e| {
        PbzxError::Decompression(format!(
            "Failed to decompress lzbitmap chunk at offset {offset}: {e}"
        ))
    })?;
    if decoded.len() != limit {
        return Err(invalid(
            offset,
            format!(
                "Decompressed size mismatch: expected {declared}, got {}",
                decoded.len()
            ),
        ));
    }
    out.write_all(&decoded)?;
    Ok(declared)
}

#[cfg(test)]
mod tests;
