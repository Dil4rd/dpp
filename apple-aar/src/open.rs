//! Opening an archive: sniffing the container.

use std::fs::File;
use std::io::{self, BufReader, Chain, Cursor, ErrorKind, Read};
use std::path::Path;

use pbzx::{ChunkStream, Codec, PbzxReader};

use crate::error::{Error, Result, from_io};
use crate::reader::{EntryReader, Limits};

type Sniffed<R> = Chain<Cursor<[u8; 4]>, R>;

enum Inner<R> {
    Raw(Sniffed<R>),
    Compressed(ChunkStream<Sniffed<R>>),
}

/// The decompressed entry stream of an opened archive.
pub struct Source<R>(Inner<R>);

impl<R> Source<R> {
    /// The container codec, or `None` for a bare entry stream.
    pub fn codec(&self) -> Option<Codec> {
        match &self.0 {
            Inner::Raw(_) => None,
            Inner::Compressed(s) => Some(s.codec()),
        }
    }
}

impl<R: Read> Read for Source<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match &mut self.0 {
            Inner::Raw(r) => r.read(buf),
            Inner::Compressed(r) => r.read(buf),
        }
    }
}

/// Open an archive from a reader, with default [`Limits`].
///
/// Sniffs the first four bytes: `AA01` or `YAA1` is a bare entry stream, a
/// `pbz?` magic is a compressed one (any codec [`pbzx`] decodes), and `AEA1`,
/// an Apple Encrypted Archive, is [`Error::Unsupported`]. Anything else is
/// [`Error::BadMagic`].
pub fn open<R: Read>(reader: R) -> Result<EntryReader<Source<R>>> {
    open_with_limits(reader, Limits::default())
}

/// As [`open`], with explicit limits.
pub fn open_with_limits<R: Read>(mut reader: R, limits: Limits) -> Result<EntryReader<Source<R>>> {
    let mut magic = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match reader.read(&mut magic[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(from_io(e)),
        }
    }
    if got < 4 {
        return Err(Error::Truncated { offset: got as u64 });
    }
    let chained = Cursor::new(magic).chain(reader);
    let inner = match &magic {
        b"AA01" | b"YAA1" => Inner::Raw(chained),
        b"AEA1" => {
            return Err(Error::Unsupported(
                "Apple Encrypted Archive (AEA1); decryption is not implemented".into(),
            ));
        }
        _ if Codec::from_magic(magic).is_some() => {
            Inner::Compressed(PbzxReader::new(chained)?.into_stream())
        }
        _ => return Err(Error::BadMagic { offset: 0, magic }),
    };
    Ok(EntryReader::with_limits(Source(inner), limits))
}

/// Open an archive file. See [`open`].
pub fn open_path<P: AsRef<Path>>(path: P) -> Result<EntryReader<Source<BufReader<File>>>> {
    open(BufReader::new(File::open(path)?))
}
