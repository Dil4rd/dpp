//! Standalone payload files: Apple Archives (`.aar`, OTA `payloadv2` chunks)
//! and cpio payloads, read through `apple-aar` and `pbzx`.
//!
//! A package's component payload is always cpio, so [`crate::open_payload`]
//! stays cpio-only; no package carrying an Apple Archive has been observed,
//! and `pbzx` refuses one by name. An Apple Archive arrives as a file of its
//! own, which [`open_payload_file`] sniffs.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use apple_aar::{Codec, EntryKind, EntryReader, Header, Magic, Source};

use crate::error::{DppError, Result};
use crate::limits::Limits;

/// A payload file opened by [`open_payload_file`].
pub enum Payload {
    /// A cpio payload (bare, gzip or any `pbz?` codec), decompressed into
    /// memory under [`Limits::payload`].
    Cpio(pbzx::Archive),
    /// An Apple Archive, bare or in any `pbz?` container. Streamed: nothing
    /// is held in memory but the entry being read.
    AppleArchive(AppleArchive<BufReader<File>>),
}

/// Open a payload file that stands alone rather than inside a package: an
/// Apple Archive (`AA01`, `YAA1`, or either inside a `pbz?` container, as
/// `aa archive` and OTA `payloadv2` chunks write them) or a cpio payload.
///
/// Named for [`crate::open_payload`], which opens a package component's
/// payload: this is the same question asked of a file on disk.
///
/// A `pbz?` container is told apart by decoding its first chunk only. An
/// encrypted archive (`AEA1`) fails with [`apple_aar::Error::Unsupported`].
/// The compressed size of a cpio payload is bounded by [`Limits::file`],
/// its decompressed size by [`Limits::payload`].
pub fn open_payload_file(path: impl AsRef<Path>, limits: &Limits) -> Result<Payload> {
    let mut file = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 4];
    let got = read_up_to(&mut file, &mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    let is_aa = match &magic[..got] {
        b"AA01" | b"YAA1" | b"AEA1" => true,
        m if m.len() == 4 && Codec::from_magic(magic).is_some() => {
            let mut stream = pbzx::PbzxReader::new(&mut file)?.into_stream();
            let mut first = [0u8; 4];
            let n = read_up_to(&mut stream, &mut first).map_err(container_error)?;
            drop(stream);
            file.seek(SeekFrom::Start(0))?;
            is_entry_magic(&first[..n])
        }
        _ => false,
    };
    if is_aa {
        return Ok(Payload::AppleArchive(AppleArchive::from_reader(
            file, limits,
        )?));
    }
    let size = file.get_ref().metadata()?.len();
    if let Some(limit) = limits.file
        && size > limit
    {
        return Err(DppError::LimitExceeded {
            what: "payload file",
            size,
            limit,
        });
    }
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    Ok(Payload::Cpio(crate::payload::payload_archive(
        data,
        limits.payload,
    )?))
}

fn is_entry_magic(m: &[u8]) -> bool {
    m == b"AA01" || m == b"YAA1"
}

/// Fill `buf` as far as the input allows.
fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match reader.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

/// A container error that crossed a `Read` boundary, as a `pbzx` error.
fn container_error(e: io::Error) -> DppError {
    match e.downcast::<pbzx::PbzxError>() {
        Ok(p) => DppError::Pbzx(p),
        Err(e) => DppError::Io(e),
    }
}

/// An error from streaming an entry's data, as the `apple-aar` error it
/// wraps: a digest mismatch, a stream that ends inside the data, or a
/// container that fails to decode. Anything else, such as a failing disk,
/// stays an I/O error.
fn data_error(e: io::Error) -> apple_aar::Error {
    match e.downcast::<apple_aar::Error>() {
        Ok(a) => a,
        Err(e) => match e.downcast::<pbzx::PbzxError>() {
            Ok(p) => apple_aar::Error::Pbzx(p),
            Err(e) => apple_aar::Error::Io(e),
        },
    }
}

fn entry_error(entry: &str, source: apple_aar::Error) -> DppError {
    DppError::AppleArchive {
        entry: Some(entry.to_string()),
        source,
    }
}

/// A user path in the form archive paths take: no leading `/` or `./`, no
/// trailing `/`, and `""` for the root.
fn normalize(p: &str) -> &str {
    let p = p.strip_prefix("./").unwrap_or(p);
    let p = p.trim_start_matches('/').trim_end_matches('/');
    if p == "." { "" } else { p }
}

/// An entry's `PAT` as UTF-8. `""` for an entry without one (an `M` entry).
#[cfg(feature = "extract")]
fn entry_path(header: &Header) -> Result<String> {
    let raw = header.path().unwrap_or(b"");
    std::str::from_utf8(raw).map(str::to_string).map_err(|_| {
        DppError::InvalidPath(format!(
            "entry path {:?} is not UTF-8",
            String::from_utf8_lossy(raw)
        ))
    })
}

/// An entry as a [`pbzx::FileEntry`], the listing type cpio payloads use,
/// so one listing serves both. An entry with no `DAT` lists the size its
/// `SIZ` field declares, if any.
pub fn file_entry(header: &Header) -> pbzx::FileEntry {
    let kind = header.kind();
    pbzx::FileEntry {
        path: String::from_utf8_lossy(header.path().unwrap_or(b"")).into_owned(),
        size: header.data_size().or(header.size()).unwrap_or(0),
        mode: header
            .mode()
            .and_then(|m| u32::try_from(m).ok())
            .unwrap_or(0),
        mtime: header
            .mtime()
            .and_then(|t| u64::try_from(t.secs).ok())
            .unwrap_or(0),
        uid: header
            .uid()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0),
        gid: header
            .gid()
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0),
        is_dir: kind == Some(EntryKind::Directory),
        is_symlink: kind == Some(EntryKind::Symlink),
        link_target: header
            .link_target()
            .map(|t| String::from_utf8_lossy(t).into_owned()),
    }
}

/// An Apple Archive read from a seekable source.
///
/// Every pass ([`entries`](Self::entries), [`list`](Self::list),
/// [`extract_file`](Self::extract_file), extraction) rewinds to where the
/// archive starts and streams it again, so nothing but the current entry is
/// held in memory.
pub struct AppleArchive<R> {
    reader: R,
    start: u64,
    limits: Limits,
    codec: Option<Codec>,
    magic: Option<Magic>,
}

impl AppleArchive<BufReader<File>> {
    /// Open an Apple Archive file. See [`AppleArchive::from_reader`].
    pub fn open(path: impl AsRef<Path>, limits: &Limits) -> Result<Self> {
        Self::from_reader(BufReader::new(File::open(path)?), limits)
    }
}

impl<R: Read + Seek> AppleArchive<R> {
    /// Read an Apple Archive starting at the reader's current position.
    ///
    /// Reads the first entry's header to check that the stream is an archive.
    /// An encrypted archive (`AEA1`) fails with
    /// [`apple_aar::Error::Unsupported`].
    pub fn from_reader(mut reader: R, limits: &Limits) -> Result<Self> {
        let start = reader.stream_position()?;
        let mut first = [0u8; 4];
        let got = read_up_to(&mut reader, &mut first)?;
        let codec = (got == 4).then(|| Codec::from_magic(first)).flatten();
        let mut archive = Self {
            reader,
            start,
            limits: *limits,
            codec,
            magic: None,
        };
        let magic = {
            let mut entries = archive.entries()?;
            match entries.next() {
                Some(Ok(entry)) => Some(entry.header().magic()),
                Some(Err(e)) => return Err(e.into()),
                None => None,
            }
        };
        archive.magic = magic;
        Ok(archive)
    }

    /// The `pbz?` container's codec, or `None` for a bare entry stream.
    pub fn codec(&self) -> Option<Codec> {
        self.codec
    }

    /// The first entry's magic (`AA01`, or `YAA1` in OTA payloads), or
    /// `None` for an archive without entries.
    pub fn magic(&self) -> Option<Magic> {
        self.magic
    }

    /// The limits in force.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Stream the entries from the start.
    pub fn entries(&mut self) -> Result<EntryReader<Source<&mut R>>> {
        self.reader.seek(SeekFrom::Start(self.start))?;
        Ok(apple_aar::open(&mut self.reader)?)
    }

    /// Every entry's header, in archive order. Digests are not checked: the
    /// data is skipped, not read.
    pub fn list(&mut self) -> Result<Vec<Header>> {
        let mut out = Vec::new();
        let mut entries = self.entries()?;
        while let Some(entry) = entries.next() {
            out.push(entry?.header().clone());
        }
        Ok(out)
    }

    /// Read the regular file at `path` into memory, checked against every
    /// digest its header carries.
    ///
    /// Its size is bounded by [`Limits::file`]. A path that names no regular
    /// file fails with [`DppError::FileNotFound`].
    pub fn extract_file(&mut self, path: &str) -> Result<Vec<u8>> {
        let want = normalize(path).to_string();
        let file_limit = self.limits.file;
        let mut entries = self.entries()?;
        while let Some(entry) = entries.next() {
            let mut entry = entry?;
            let header = entry.header();
            if header.kind() != Some(EntryKind::File)
                || normalize(&String::from_utf8_lossy(header.path().unwrap_or(b""))) != want
            {
                continue;
            }
            let size = header.data_size().unwrap_or(0);
            if let Some(limit) = file_limit
                && size > limit
            {
                return Err(DppError::LimitExceeded {
                    what: "file",
                    size,
                    limit,
                });
            }
            let mut data = Vec::new();
            data.try_reserve_exact(usize::try_from(size).unwrap_or(0).min(1 << 26))
                .map_err(|e| io::Error::new(io::ErrorKind::OutOfMemory, e))?;
            entry
                .verified_data()
                .map_err(|e| entry_error(&want, e))?
                .read_to_end(&mut data)
                .map_err(|e| entry_error(&want, data_error(e)))?;
            return Ok(data);
        }
        Err(DppError::FileNotFound(path.to_string()))
    }
}

#[cfg(feature = "extract")]
impl<R: Read + Seek> AppleArchive<R> {
    /// Extract every entry under `dest`. See
    /// [`extract_path_with`](Self::extract_path_with).
    pub fn extract_all(
        &mut self,
        dest: impl AsRef<Path>,
        options: crate::ExtractOptions,
    ) -> Result<crate::ExtractStats> {
        self.extract_path_with("/", dest, options)
    }

    /// Extract the entries under `base_path` into `dest`, stripping the
    /// prefix; `"/"` extracts everything.
    ///
    /// The rules are [`crate::FilesystemHandle::extract_path_with`]'s:
    /// nothing is overwritten unless [`crate::ExtractOptions::overwrite`] says
    /// so, and never anything this extraction wrote; names are mapped to
    /// Services for Macintosh code points on Windows; a `..` component, an
    /// absolute path or a non-UTF-8 path fails. Symlinks are counted, not
    /// created. A hard link is an `F` entry with its own copy of the data, so
    /// it is written as a copy. Metadata (`M`) entries, FIFOs, devices,
    /// sockets and unmodelled entry types are counted and skipped.
    ///
    /// Every file is checked against the digests its header carries. A
    /// mismatch, or data that ends early, removes the file and fails with
    /// [`DppError::AppleArchive`] naming the entry. [`Limits::output`] bounds
    /// the total written, checked against each entry's declared size before
    /// anything of it is written.
    pub fn extract_path_with(
        &mut self,
        base_path: &str,
        dest: impl AsRef<Path>,
        options: crate::ExtractOptions,
    ) -> Result<crate::ExtractStats> {
        use crate::host_path::{HostOs, host_relative_path};
        use crate::pipeline::{CreatedSet, create_extracted_dir, create_extracted_file};
        use std::io::{BufWriter, Write};

        let dest = dest.as_ref();
        let base = normalize(base_path).to_string();
        let output_limit = self.limits.output;
        std::fs::create_dir_all(dest)?;

        let mut stats = crate::ExtractStats::default();
        let host = HostOs::current();
        let mut created = CreatedSet::default();
        let mut matched = false;
        let mut entries = self.entries()?;
        while let Some(entry) = entries.next() {
            let mut entry = entry?;
            let header = entry.header();
            let kind = header.kind();
            if kind == Some(EntryKind::Metadata) {
                stats.metadata_skipped += 1;
                continue;
            }
            let path = entry_path(header)?;
            if path.starts_with('/') {
                return Err(DppError::InvalidPath(format!(
                    "entry path {path:?} is absolute"
                )));
            }
            let rel = if base.is_empty() {
                path.as_str()
            } else if path.trim_end_matches('/') == base {
                ""
            } else if let Some(rest) = path
                .strip_prefix(base.as_str())
                .and_then(|r| r.strip_prefix('/'))
            {
                rest
            } else {
                continue;
            };
            matched = true;
            match kind {
                Some(EntryKind::Directory) => {
                    if !rel.trim_matches('/').is_empty() {
                        let dest_path = dest.join(host_relative_path(rel, host)?);
                        create_extracted_dir(&dest_path, &path, options, &mut created)?;
                    }
                    stats.dirs += 1;
                }
                Some(EntryKind::File) => {
                    let size = header.data_size().unwrap_or(0);
                    if let Some(declared) = header.size()
                        && declared != size
                    {
                        // PROVISIONAL(anomaly-channel): fail now, skip and
                        // report once there is somewhere to report to. Blast
                        // radius is this entry: its blobs still delimit it.
                        return Err(entry_error(
                            &path,
                            apple_aar::Error::Unsupported(format!(
                                "SIZ declares {declared} bytes but DAT holds {size}"
                            )),
                        ));
                    }
                    let total = stats.bytes.saturating_add(size);
                    if let Some(limit) = output_limit
                        && total > limit
                    {
                        return Err(DppError::LimitExceeded {
                            what: "Apple Archive output",
                            size: total,
                            limit,
                        });
                    }
                    let dest_path = dest.join(host_relative_path(rel, host)?);
                    let file = create_extracted_file(&dest_path, &path, options, &mut created)?;
                    let mut writer = BufWriter::new(file);
                    let written = match entry.verified_data() {
                        Ok(mut data) => io::copy(&mut data, &mut writer)
                            .and_then(|n| writer.flush().map(|()| n))
                            .map_err(data_error),
                        Err(e) => Err(e),
                    };
                    match written {
                        Ok(n) => {
                            stats.bytes += n;
                            stats.files += 1;
                        }
                        Err(e) => {
                            // Unverified or incomplete: it must not stay
                            // behind looking extracted.
                            drop(writer);
                            let _ = std::fs::remove_file(&dest_path);
                            return Err(entry_error(&path, e));
                        }
                    }
                }
                Some(EntryKind::Symlink) => stats.symlinks_skipped += 1,
                _ => stats.special_skipped += 1,
            }
        }
        if !matched && !base.is_empty() {
            return Err(DppError::NoEntriesFound(base_path.to_string()));
        }
        Ok(stats)
    }
}
