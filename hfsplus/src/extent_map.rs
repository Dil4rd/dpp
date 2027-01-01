//! Shared logical-to-physical extent map for B-tree forks and `ForkReader`.

use std::io::{Read, Seek, SeekFrom};

use crate::error::{HfsPlusError, Result};
use crate::volume::{ExtentDescriptor, ForkData};

/// Upper bound on extent descriptors accumulated in a single in-memory
/// extent map. Comfortably exceeds real fragmented volumes (observed up to
/// ~2,000 descriptors) while preventing a crafted fork declaring
/// `logical_size = u64::MAX` with a huge Extents Overflow B-tree from OOMing.
pub const MAX_FORK_EXTENTS: usize = 65_536;

/// Substring shared between [`ExtentMap::read_exact_at`] misses and
/// `BTreeHeaderRecord::can_resolve_overflow` retry gating.
pub(crate) const EXCEEDS_EXTENT_CAPACITY_MSG: &str = "exceeds extent capacity";

/// Byte offset and byte length of an extent, or `None` when either, or the
/// end of the extent, overflows `u64` — possible with 2 GiB blocks.
pub(crate) fn extent_bytes(extent: &ExtentDescriptor, block_size: u64) -> Option<(u64, u64)> {
    let start = u64::from(extent.start_block).checked_mul(block_size)?;
    let len = u64::from(extent.block_count).checked_mul(block_size)?;
    start.checked_add(len)?;
    Some((start, len))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExtentSegment {
    logical_start: u64,
    physical_start: u64,
    len: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExtentMap {
    segments: Vec<ExtentSegment>,
    covered_bytes: u64,
    covered_blocks: u32,
}

impl ExtentMap {
    /// Build a segment map from a fork's eight inline extent descriptors.
    ///
    /// Stops at the first zero-length descriptor, or when an extent's byte
    /// offset/length or cumulative logical size/block count overflows.
    pub(crate) fn from_inline(fork: &ForkData, block_size: u32) -> Self {
        let block_size = u64::from(block_size);
        let mut map = Self::default();

        for extent in fork.extents.iter().take_while(|e| e.block_count != 0) {
            let Some((physical_start, len)) = extent_bytes(extent, block_size) else {
                break;
            };
            let Some(next_bytes) = map.covered_bytes.checked_add(len) else {
                break;
            };
            let Some(next_blocks) = map.covered_blocks.checked_add(extent.block_count) else {
                break;
            };
            map.segments.push(ExtentSegment {
                logical_start: map.covered_bytes,
                physical_start,
                len,
            });
            map.covered_bytes = next_bytes;
            map.covered_blocks = next_blocks;
        }

        map
    }

    pub(crate) fn covered_bytes(&self) -> u64 {
        self.covered_bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.segments.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Translate `logical_offset` to `(physical_offset, contiguous_remaining)`.
    pub(crate) fn locate(&self, logical_offset: u64) -> Option<(u64, u64)> {
        let idx = self
            .segments
            .partition_point(|s| s.logical_start <= logical_offset)
            .checked_sub(1)?;
        let seg = self.segments[idx];
        let delta = logical_offset - seg.logical_start;
        if delta >= seg.len {
            return None;
        }
        Some((seg.physical_start + delta, seg.len - delta))
    }

    /// Read `buf.len()` bytes starting at `offset_in_fork`, seamlessly
    /// crossing extent boundaries when a read straddles non-adjacent extents.
    ///
    /// Takes a single `seek` + `read_exact` fast path when the requested range
    /// fits within one contiguous segment.
    pub(crate) fn read_exact_at<R: Read + Seek>(
        &self,
        reader: &mut R,
        offset_in_fork: u64,
        buf: &mut [u8],
    ) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let cur = offset_in_fork.checked_add(done as u64).ok_or_else(|| {
                HfsPlusError::InvalidBTree(format!(
                    "fork offset {offset_in_fork} lies beyond any byte offset"
                ))
            })?;
            let (physical, avail) = self.locate(cur).ok_or_else(|| {
                HfsPlusError::InvalidBTree(format!(
                    "fork offset {cur} {EXCEEDS_EXTENT_CAPACITY_MSG}"
                ))
            })?;
            let chunk = ((buf.len() - done) as u64).min(avail) as usize;
            reader.seek(SeekFrom::Start(physical))?;
            reader.read_exact(&mut buf[done..done + chunk])?;
            done += chunk;
        }
        Ok(())
    }

    /// Append overflow extent records via `lookup` until `covered_bytes`
    /// reaches `fork.logical_size` or `lookup` returns an empty record.
    pub(crate) fn resolve_overflow<R, F>(
        &mut self,
        reader: &mut R,
        fork: &ForkData,
        block_size: u32,
        file_id: u32,
        max_extents: usize,
        mut lookup: F,
    ) -> Result<()>
    where
        F: FnMut(&mut R, u32) -> Result<Vec<ExtentDescriptor>>,
    {
        if self.covered_bytes >= fork.logical_size {
            return Ok(());
        }

        let block_size = u64::from(block_size);
        while self.covered_bytes < fork.logical_size {
            let lookup_start = self.covered_blocks;
            let overflow_extents = lookup(reader, lookup_start)?;
            if overflow_extents.is_empty() {
                break;
            }

            let mut added_blocks = 0u32;
            for extent in overflow_extents {
                if extent.block_count == 0 || self.covered_bytes >= fork.logical_size {
                    break;
                }
                if self.segments.len() >= max_extents {
                    return Err(HfsPlusError::CorruptedData(format!(
                        "file {file_id}: extent count exceeds the {max_extents}-extent limit"
                    )));
                }
                let (physical_start, len) = extent_bytes(&extent, block_size).ok_or_else(|| {
                    HfsPlusError::CorruptedData(format!(
                        "file {file_id}: extent at block {} of {} blocks lies beyond any byte offset",
                        extent.start_block, extent.block_count
                    ))
                })?;
                let next_bytes = self.covered_bytes.checked_add(len).ok_or_else(|| {
                    HfsPlusError::CorruptedData(format!(
                        "file {file_id}: extent byte lengths overflow u64"
                    ))
                })?;
                let next_blocks = self
                    .covered_blocks
                    .checked_add(extent.block_count)
                    .ok_or_else(|| {
                        HfsPlusError::CorruptedData(format!(
                            "file {file_id}: extent block counts overflow a 32-bit block number"
                        ))
                    })?;
                self.segments.push(ExtentSegment {
                    logical_start: self.covered_bytes,
                    physical_start,
                    len,
                });
                self.covered_bytes = next_bytes;
                self.covered_blocks = next_blocks;
                added_blocks = added_blocks.saturating_add(extent.block_count);
            }

            if added_blocks == 0 && self.covered_bytes < fork.logical_size {
                return Err(HfsPlusError::CorruptedData(format!(
                    "file {file_id}: overflow extent record at block {lookup_start} holds no extents"
                )));
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fork_with_extents(logical_size: u64, extents: &[(u32, u32)]) -> ForkData {
        let mut arr = [ExtentDescriptor::default(); 8];
        for (dst, &(start_block, block_count)) in arr.iter_mut().zip(extents) {
            *dst = ExtentDescriptor {
                start_block,
                block_count,
            };
        }
        ForkData {
            logical_size,
            clump_size: 0,
            total_blocks: extents.iter().map(|&(_, c)| c).sum(),
            extents: arr,
        }
    }

    #[test]
    fn locate_and_read_exact_at_single_and_straddling_segments() {
        let bs = 512u32;
        let mut disk = vec![0xEEu8; 20 * bs as usize];
        // Extent 0: block 2..4 (1024 B) -> 0x11, Extent 1: block 7..9 (1024 B) -> 0x22,
        // Extent 2: block 12..13 (512 B) -> 0x33. Gaps hold 0xEE.
        disk[2 * 512..4 * 512].fill(0x11);
        disk[7 * 512..9 * 512].fill(0x22);
        disk[12 * 512..13 * 512].fill(0x33);

        let fork = fork_with_extents(2560, &[(2, 2), (7, 2), (12, 1)]);
        let map = ExtentMap::from_inline(&fork, bs);
        assert_eq!(map.len(), 3);
        assert!(!map.is_empty());
        assert_eq!(map.covered_bytes(), 2560);

        assert_eq!(map.locate(0), Some((2 * 512, 1024)));
        assert_eq!(map.locate(1023), Some((2 * 512 + 1023, 1)));
        assert_eq!(map.locate(1024), Some((7 * 512, 1024)));
        assert_eq!(map.locate(2048), Some((12 * 512, 512)));
        assert_eq!(map.locate(2560), None);

        let mut reader = Cursor::new(&disk);

        // Single-extent fast path.
        let mut buf = [0u8; 16];
        map.read_exact_at(&mut reader, 10, &mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == 0x11));

        // Multi-extent straddle across all three non-adjacent extents.
        let mut straddle = vec![0u8; 1024 + 512];
        map.read_exact_at(&mut reader, 768, &mut straddle).unwrap();
        assert!(straddle[..256].iter().all(|&b| b == 0x11));
        assert!(straddle[256..1280].iter().all(|&b| b == 0x22));
        assert!(straddle[1280..].iter().all(|&b| b == 0x33));

        // Unmapped offset returns InvalidBTree with EXCEEDS_EXTENT_CAPACITY_MSG.
        let err = map
            .read_exact_at(&mut reader, 2500, &mut [0u8; 100])
            .unwrap_err();
        assert!(
            matches!(err, HfsPlusError::InvalidBTree(ref msg) if msg.contains(EXCEEDS_EXTENT_CAPACITY_MSG)),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn from_inline_stops_at_first_zero_descriptor() {
        let fork = fork_with_extents(1024, &[(1, 1), (0, 0), (5, 2)]);
        let map = ExtentMap::from_inline(&fork, 512);
        assert_eq!(map.len(), 1);
        assert_eq!(map.covered_bytes(), 512);
    }

    #[test]
    fn resolve_overflow_appends_until_logical_size() {
        let fork = fork_with_extents(3 * 512, &[(1, 1)]);
        let mut map = ExtentMap::from_inline(&fork, 512);
        let mut dummy = Cursor::new(Vec::<u8>::new());
        let mut calls = Vec::new();
        map.resolve_overflow(&mut dummy, &fork, 512, 4, MAX_FORK_EXTENTS, |_, start| {
            calls.push(start);
            Ok(match start {
                1 => vec![ExtentDescriptor {
                    start_block: 5,
                    block_count: 1,
                }],
                2 => vec![ExtentDescriptor {
                    start_block: 9,
                    block_count: 2,
                }],
                _ => Vec::new(),
            })
        })
        .unwrap();
        assert_eq!(calls, vec![1, 2]);
        assert_eq!(map.len(), 3);
        assert_eq!(map.covered_bytes(), 4 * 512);
    }

    #[test]
    fn resolve_overflow_rejects_cap_zero_progress_and_block_overflow() {
        let mut dummy = Cursor::new(Vec::<u8>::new());

        // MAX_FORK_EXTENTS cap.
        let fork = fork_with_extents(10 * 512, &[(1, 1)]);
        let mut map = ExtentMap::from_inline(&fork, 512);
        let err = map
            .resolve_overflow(&mut dummy, &fork, 512, 42, 2, |_, start| {
                Ok(vec![
                    ExtentDescriptor {
                        start_block: start + 10,
                        block_count: 1,
                    },
                    ExtentDescriptor {
                        start_block: start + 20,
                        block_count: 1,
                    },
                ])
            })
            .unwrap_err();
        assert!(matches!(err, HfsPlusError::CorruptedData(msg) if msg.contains("limit")));

        // Zero-progress overflow record.
        let mut map = ExtentMap::from_inline(&fork, 512);
        let err = map
            .resolve_overflow(&mut dummy, &fork, 512, 42, MAX_FORK_EXTENTS, |_, _| {
                Ok(vec![ExtentDescriptor::default()])
            })
            .unwrap_err();
        assert!(
            matches!(err, HfsPlusError::CorruptedData(msg) if msg.contains("holds no extents"))
        );

        // u32 covered_blocks overflow.
        let huge_fork = fork_with_extents(u64::MAX, &[(1, u32::MAX - 1)]);
        let mut map = ExtentMap::from_inline(&huge_fork, 512);
        let err = map
            .resolve_overflow(&mut dummy, &huge_fork, 512, 42, MAX_FORK_EXTENTS, |_, _| {
                Ok(vec![ExtentDescriptor {
                    start_block: 10,
                    block_count: 2,
                }])
            })
            .unwrap_err();
        assert!(
            matches!(err, HfsPlusError::CorruptedData(msg) if msg.contains("32-bit block number"))
        );
    }
}
