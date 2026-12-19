//! The streaming entry reader.

use std::io::{self, ErrorKind, Read};

use crate::digest::VerifyingReader;
use crate::error::{Error, Result, from_io};
use crate::field::{EntryKind, Header, Key, Magic, PREFIX_LEN};
use crate::xattr::{Xattr, parse_xattrs};

/// Bounds on what one entry may make the reader hold in memory.
///
/// Only blobs other than `DAT` are buffered; `DAT` is streamed, so its size
/// is bounded by nothing but the input. Headers are bounded by their u16 size.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Largest single buffered blob, such as `XAT`. Default 16 MiB.
    pub max_blob: u64,
    /// Largest total of buffered blobs in one entry. Default 64 MiB.
    pub max_entry_blobs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_blob: 16 << 20,
            max_entry_blobs: 64 << 20,
        }
    }
}

/// How much a buffered blob reserves before its bytes arrive.
const BLOB_RESERVE: u64 = 64 * 1024;

struct Slot {
    key: Key,
    size: u64,
    data: Option<Vec<u8>>,
}

/// The entry being read: its header and how far through its blobs the
/// stream is.
struct Current {
    header: Header,
    slots: Vec<Slot>,
    /// Index of the blob the stream is in or at the start of.
    idx: usize,
    /// Bytes of `slots[idx]` already consumed. Only `DAT` is read partially.
    used: u64,
    buffered: u64,
}

/// Reads an Apple Archive entry stream, one entry at a time.
///
/// A lending iterator: [`next`](Self::next) returns an [`Entry`] that borrows
/// the reader, and the next call skips whatever of that entry was not read.
/// Nothing is buffered but the header and the blobs a caller asks for, so an
/// archive of any size streams in bounded memory.
///
/// ```no_run
/// let mut entries = apple_aar::open_path("archive.aar")?;
/// while let Some(entry) = entries.next() {
///     let mut entry = entry?;
///     println!("{}", apple_aar::list_line(entry.header()));
///     std::io::copy(&mut entry.data()?, &mut std::io::sink())?;
/// }
/// # Ok::<(), apple_aar::Error>(())
/// ```
pub struct EntryReader<R> {
    inner: R,
    limits: Limits,
    offset: u64,
    current: Option<Current>,
    failed: bool,
    entries: u64,
    unmodelled_entries: u64,
}

impl<R: Read> EntryReader<R> {
    /// Read the decompressed entry stream `inner` with default [`Limits`].
    ///
    /// For a file that may be compressed, use [`open`](crate::open), which
    /// sniffs the container.
    pub fn new(inner: R) -> Self {
        Self::with_limits(inner, Limits::default())
    }

    /// As [`new`](Self::new), with explicit limits.
    pub fn with_limits(inner: R, limits: Limits) -> Self {
        Self {
            inner,
            limits,
            offset: 0,
            current: None,
            failed: false,
            entries: 0,
            unmodelled_entries: 0,
        }
    }

    /// The next entry, `None` at a clean end of stream, or the error that
    /// stopped the stream. After an error, it returns `None`.
    #[expect(
        clippy::should_implement_trait,
        reason = "a lending iterator: the entry borrows the reader, which Iterator cannot express"
    )]
    pub fn next(&mut self) -> Option<Result<Entry<'_, R>>> {
        if self.failed {
            return None;
        }
        match self.advance() {
            Ok(true) => Some(Ok(Entry { reader: self })),
            Ok(false) => {
                self.failed = true;
                None
            }
            Err(e) => {
                self.failed = true;
                self.current = None;
                Some(Err(e))
            }
        }
    }

    /// Offset in the decompressed stream of the next unread byte.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Entries returned so far.
    pub fn entries_read(&self) -> u64 {
        self.entries
    }

    /// Entries so far whose `TYP` is [`EntryKind::Unmodelled`].
    pub fn unmodelled_entries(&self) -> u64 {
        self.unmodelled_entries
    }

    /// The limits in force.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Skip the rest of the current entry and read the next header.
    fn advance(&mut self) -> Result<bool> {
        if let Some(cur) = &self.current {
            let last = cur.slots.len();
            self.seek_blob(last, false)?;
        }
        self.current = None;

        let start = self.offset;
        let mut prefix = [0u8; PREFIX_LEN];
        let got = self.read_some(&mut prefix)?;
        if got == 0 {
            return Ok(false);
        }
        if got < PREFIX_LEN {
            return Err(Error::Truncated {
                offset: self.offset,
            });
        }
        let magic_bytes = [prefix[0], prefix[1], prefix[2], prefix[3]];
        // DELIBERATE(fatal): with no magic there is no header size, and so
        // no way to find the next entry.
        let magic = Magic::from_bytes(magic_bytes).ok_or(Error::BadMagic {
            offset: start,
            magic: magic_bytes,
        })?;
        let size = u16::from_le_bytes([prefix[4], prefix[5]]);
        if usize::from(size) < PREFIX_LEN {
            // DELIBERATE(fatal): the header size is the stream position.
            return Err(Error::HeaderTooSmall {
                offset: start,
                size,
            });
        }
        let mut body = vec![0u8; usize::from(size) - PREFIX_LEN];
        if self.read_some(&mut body)? < body.len() {
            return Err(Error::Truncated {
                offset: self.offset,
            });
        }
        let header = Header::parse(magic, start, size, &body)?;

        // The blobs' total must be addressable, or the stream cannot be
        // followed past this entry.
        let slots: Vec<Slot> = header
            .blobs()
            .map(|(key, size)| Slot {
                key,
                size,
                data: None,
            })
            .collect();
        slots
            .iter()
            .try_fold(self.offset, |acc, s| acc.checked_add(s.size))
            .ok_or(Error::Truncated { offset: start })?;

        self.entries += 1;
        if matches!(header.kind(), Some(EntryKind::Unmodelled(_))) {
            self.unmodelled_entries += 1;
        }
        self.current = Some(Current {
            header,
            slots,
            idx: 0,
            used: 0,
            buffered: 0,
        });
        Ok(true)
    }

    /// Read until `buf` is full or the input ends, returning the count.
    fn read_some(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.inner.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(from_io(e)),
            }
        }
        self.offset += n as u64;
        Ok(n)
    }

    /// Advance until blob `target` is next, skipping or, with `keep`,
    /// buffering the blobs in between. `DAT` is never buffered.
    fn seek_blob(&mut self, target: usize, keep: bool) -> Result<()> {
        loop {
            let Some(cur) = &self.current else {
                return Ok(());
            };
            if cur.idx >= target {
                return Ok(());
            }
            let slot = &cur.slots[cur.idx];
            let remaining = slot.size - cur.used;
            let at = self.offset;
            let key = slot.key;
            let data = if keep && &key != b"DAT" {
                let limit = self.limits.max_blob;
                let total = cur.buffered.saturating_add(slot.size);
                if slot.size > limit || total > self.limits.max_entry_blobs {
                    return Err(Error::BlobTooLarge {
                        offset: at,
                        key,
                        size: slot.size,
                        limit: if slot.size > limit {
                            limit
                        } else {
                            self.limits.max_entry_blobs
                        },
                    });
                }
                let mut buf = Vec::new();
                // Bounded by `max_blob`, and grown as bytes arrive.
                buf.try_reserve_exact(remaining.min(BLOB_RESERVE) as usize)
                    .map_err(|e| io::Error::new(ErrorKind::OutOfMemory, e))?;
                let got = (&mut self.inner)
                    .take(remaining)
                    .read_to_end(&mut buf)
                    .map_err(from_io)?;
                self.offset += got as u64;
                if got as u64 != remaining {
                    return Err(Error::Truncated {
                        offset: self.offset,
                    });
                }
                Some(buf)
            } else {
                let got = io::copy(&mut (&mut self.inner).take(remaining), &mut io::sink())
                    .map_err(from_io)?;
                self.offset += got;
                if got != remaining {
                    // DELIBERATE(fatal): a blob past the end of the stream.
                    return Err(Error::Truncated {
                        offset: self.offset,
                    });
                }
                None
            };
            let Some(cur) = &mut self.current else {
                return Ok(());
            };
            if let Some(buf) = data {
                cur.buffered += buf.len() as u64;
                cur.slots[cur.idx].data = Some(buf);
            }
            cur.idx += 1;
            cur.used = 0;
        }
    }

    fn current(&self) -> &Current {
        // `Entry` exists only while `current` is set.
        match &self.current {
            Some(c) => c,
            None => unreachable!("an Entry outlived its header"),
        }
    }
}

/// One entry, borrowed from its [`EntryReader`].
///
/// Blobs are read in the order they follow the header. Asking for a blob
/// that comes after `DAT` (as `XAT` does in Apple's archives) skips whatever
/// of the data was not read; read the data first to keep it.
pub struct Entry<'a, R> {
    reader: &'a mut EntryReader<R>,
}

impl<'a, R: Read> Entry<'a, R> {
    /// The entry's header.
    pub fn header(&self) -> &Header {
        &self.reader.current().header
    }

    /// The entry's data (`DAT`), streamed with no buffering. Empty for an
    /// entry without data. Resumes where an earlier, partial read stopped.
    ///
    /// Fails with [`Error::DataConsumed`] once a later blob has been read.
    pub fn data(&mut self) -> Result<DataReader<'_, R>> {
        let cur = self.reader.current();
        let Some(dat) = cur.slots.iter().position(|s| &s.key == b"DAT") else {
            return Ok(DataReader {
                reader: self.reader,
                slot: None,
            });
        };
        if cur.idx > dat {
            return Err(Error::DataConsumed);
        }
        self.reader.seek_blob(dat, true)?;
        Ok(DataReader {
            reader: self.reader,
            slot: Some(dat),
        })
    }

    /// The entry's data, checked against every digest its header carries
    /// (`CKS`, `SH1`, `SH2`, `SH3`, `SH5`) as it streams.
    pub fn verified_data(&mut self) -> Result<VerifyingReader<DataReader<'_, R>>> {
        let header = self.reader.current().header.clone();
        let data = self.data()?;
        Ok(VerifyingReader::new(data, &header))
    }

    /// A blob other than `DAT`, read into memory within [`Limits`]. `None`
    /// if the entry has no such blob, or for `DAT`, which is streamed by
    /// [`data`](Self::data).
    pub fn blob(&mut self, key: &Key) -> Result<Option<&[u8]>> {
        if key == b"DAT" {
            return Ok(None);
        }
        let Some(k) = self
            .reader
            .current()
            .slots
            .iter()
            .position(|s| &s.key == key)
        else {
            return Ok(None);
        };
        self.reader.seek_blob(k + 1, true)?;
        Ok(self.reader.current().slots[k].data.as_deref())
    }

    /// The extended attributes, parsed from the `XAT` blob. Empty if there
    /// is none.
    pub fn xattrs(&mut self) -> Result<Vec<Xattr>> {
        match self.blob(b"XAT")? {
            Some(b) => parse_xattrs(b),
            None => Ok(Vec::new()),
        }
    }
}

/// The data of one entry, from [`Entry::data`].
///
/// A stream that ends inside the data fails with
/// [`ErrorKind::UnexpectedEof`].
pub struct DataReader<'a, R> {
    reader: &'a mut EntryReader<R>,
    slot: Option<usize>,
}

impl<R: Read> DataReader<'_, R> {
    /// Bytes of data not yet read.
    pub fn remaining(&self) -> u64 {
        match self.slot {
            Some(i) => {
                let cur = self.reader.current();
                if cur.idx == i {
                    cur.slots[i].size - cur.used
                } else {
                    0
                }
            }
            None => 0,
        }
    }
}

impl<R: Read> Read for DataReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.remaining();
        let Some(i) = self.slot else { return Ok(0) };
        if remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = buf
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let n = loop {
            match self.reader.inner.read(&mut buf[..want]) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                other => break other?,
            }
        };
        if n == 0 {
            // DELIBERATE(fatal): data past the end of the stream.
            let e = Error::Truncated {
                offset: self.reader.offset,
            };
            return Err(io::Error::new(ErrorKind::UnexpectedEof, e));
        }
        self.reader.offset += n as u64;
        if let Some(cur) = &mut self.reader.current {
            cur.used += n as u64;
            if cur.used == cur.slots[i].size {
                cur.idx += 1;
                cur.used = 0;
            }
        }
        Ok(n)
    }
}
