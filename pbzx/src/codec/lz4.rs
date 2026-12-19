//! Apple's `bv41` framing around LZ4 blocks, as `pbz4` chunks carry it.
//!
//! Self-contained on purpose: it depends on nothing in pbzx but the error
//! type, so it can move into a crate of its own for libcompression's stream
//! formats without breaking anything.

use std::io::{ErrorKind, Write};

use crate::error::{PbzxError, Result};

/// Most bytes one byte of LZ4 block input can decode to.
///
/// The only way an LZ4 block outgrows its input is a match-length extension
/// byte, and each one adds at most 255 bytes of output; a token and its
/// two-byte offset give a minimal match of 19. So no valid block decodes to
/// more than 255 times its length, and a `bv41` raw size past that is refused
/// before anything is allocated for it.
const LZ4_MAX_RATIO: u64 = 255;

fn le32(data: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(data.get(at..end)?.try_into().ok()?))
}

/// LZ4 in Apple's `bv41` framing.
///
/// Measured on `aa archive -a lz4` output (macOS 26.3): a chunk is a run of
/// blocks, each `bv41`, a u32 LE raw size, a u32 LE compressed size and one
/// LZ4 block, closed by `bv4$`. Nothing may follow the end marker.
pub(crate) fn decode_bv41<W: Write>(
    data: &[u8],
    declared: u64,
    offset: u64,
    out: &mut W,
) -> Result<u64> {
    let truncated = |at: usize| invalid(offset, format!("bv41 frame truncated at byte {at}"));
    let mut at = 0usize;
    let mut total = 0u64;
    let mut block = Vec::new();

    loop {
        let magic = data
            .get(at..at.checked_add(4).ok_or_else(|| truncated(at))?)
            .ok_or_else(|| truncated(at))?;
        let (raw, payload, next) = match magic {
            b"bv4$" => {
                at += 4;
                break;
            }
            b"bv41" => {
                let raw = le32(data, at + 4).ok_or_else(|| truncated(at))?;
                let len = le32(data, at + 8).ok_or_else(|| truncated(at))? as usize;
                let start = at + 12;
                let end = start.checked_add(len).ok_or_else(|| truncated(at))?;
                let payload = data.get(start..end).ok_or_else(|| truncated(at))?;
                (raw, Some(payload), end)
            }
            b"bv4-" => {
                // PROVISIONAL: a stored block has not been observed in any
                // sample. The layout follows LZFSE's `bvx-`: the magic, a
                // u32 LE raw size, then that many bytes.
                let raw = le32(data, at + 4).ok_or_else(|| truncated(at))?;
                let start = at + 8;
                let end = start
                    .checked_add(raw as usize)
                    .ok_or_else(|| truncated(at))?;
                let bytes = data.get(start..end).ok_or_else(|| truncated(at))?;
                total = checked_total(total, raw, declared, offset)?;
                out.write_all(bytes)?;
                at = end;
                continue;
            }
            other => {
                return Err(invalid(
                    offset,
                    format!("unknown bv4 block magic {other:02x?} at byte {at}"),
                ));
            }
        };

        // DELIBERATE(fatal): a block past the chunk's raw size is a lying
        // frame, and the chunk size is the stream position.
        total = checked_total(total, raw, declared, offset)?;
        let payload = payload.unwrap_or_default();
        if u64::from(raw) > (payload.len() as u64).saturating_mul(LZ4_MAX_RATIO) {
            return Err(invalid(
                offset,
                format!(
                    "bv41 block at byte {at} claims {raw} bytes from {} of input",
                    payload.len()
                ),
            ));
        }
        block.clear();
        block
            .try_reserve_exact(raw as usize)
            .map_err(|e| std::io::Error::new(ErrorKind::OutOfMemory, e))?;
        block.resize(raw as usize, 0);
        let n = lz4_flex::block::decompress_into(payload, &mut block).map_err(|e| {
            PbzxError::Decompression(format!(
                "Failed to decompress lz4 block at byte {at} of chunk at offset {offset}: {e}"
            ))
        })?;
        if n != block.len() {
            return Err(invalid(
                offset,
                format!("bv41 block at byte {at} decoded {n} bytes, expected {raw}"),
            ));
        }
        out.write_all(&block)?;
        at = next;
    }

    if at != data.len() {
        return Err(invalid(
            offset,
            format!(
                "lz4 stream ends after {at} of the chunk's {} bytes",
                data.len()
            ),
        ));
    }
    if total != declared {
        return Err(invalid(
            offset,
            format!("Decompressed size mismatch: expected {declared}, got {total}"),
        ));
    }
    Ok(total)
}

/// Add a block's raw size to the chunk total, refusing to pass `declared`.
fn checked_total(total: u64, raw: u32, declared: u64, offset: u64) -> Result<u64> {
    total
        .checked_add(u64::from(raw))
        .filter(|&t| t <= declared)
        .ok_or_else(|| {
            invalid(
                offset,
                format!("bv41 blocks overrun the chunk's declared raw size {declared}"),
            )
        })
}

fn invalid(offset: u64, message: String) -> PbzxError {
    PbzxError::InvalidChunk { offset, message }
}
