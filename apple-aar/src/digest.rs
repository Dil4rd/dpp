//! Digest verification of entry data.

use std::io::{self, Read};

use sha2::Digest as _;

use crate::error::{Error, Result};
use crate::field::{FieldValue, Header, Key};

/// A digest an entry header can carry for its data.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DigestKind {
    /// `CKS`: POSIX `cksum` CRC, stored as 4 bytes little-endian.
    Cksum,
    /// `SH1`: SHA-1.
    Sha1,
    /// `SH2`: SHA-256.
    Sha256,
    /// `SH3`: SHA-384. Provisional: not in any sample.
    Sha384,
    /// `SH5`: SHA-512. Provisional: not in any sample.
    Sha512,
}

impl DigestKind {
    /// Every kind, in the order they are checked.
    const ALL: [Self; 5] = [
        Self::Cksum,
        Self::Sha1,
        Self::Sha256,
        Self::Sha384,
        Self::Sha512,
    ];

    /// The header key that carries this digest.
    pub fn key(self) -> Key {
        match self {
            Self::Cksum => *b"CKS",
            Self::Sha1 => *b"SH1",
            Self::Sha256 => *b"SH2",
            Self::Sha384 => *b"SH3",
            Self::Sha512 => *b"SH5",
        }
    }
}

enum State {
    Cksum(Cksum),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
}

impl State {
    fn new(kind: DigestKind) -> Self {
        match kind {
            DigestKind::Cksum => Self::Cksum(Cksum::default()),
            DigestKind::Sha1 => Self::Sha1(sha1::Sha1::new()),
            DigestKind::Sha256 => Self::Sha256(sha2::Sha256::new()),
            DigestKind::Sha384 => Self::Sha384(sha2::Sha384::new()),
            DigestKind::Sha512 => Self::Sha512(sha2::Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Cksum(s) => s.update(data),
            Self::Sha1(s) => s.update(data),
            Self::Sha256(s) => s.update(data),
            Self::Sha384(s) => s.update(data),
            Self::Sha512(s) => s.update(data),
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Self::Cksum(s) => s.finish().to_le_bytes().to_vec(),
            Self::Sha1(s) => s.finalize().to_vec(),
            Self::Sha256(s) => s.finalize().to_vec(),
            Self::Sha384(s) => s.finalize().to_vec(),
            Self::Sha512(s) => s.finalize().to_vec(),
        }
    }
}

/// Checks data against every digest a header carries.
///
/// Feed it the entry's data with [`update`](Self::update), then call
/// [`finish`](Self::finish). A digest field of the wrong type or length can
/// match nothing, so it fails verification rather than being skipped.
pub struct Verifier {
    checks: Vec<(DigestKind, Vec<u8>, State)>,
}

impl Verifier {
    /// A verifier for the digests in `header`.
    pub fn new(header: &Header) -> Self {
        let checks = DigestKind::ALL
            .into_iter()
            .filter_map(|kind| {
                let expected = match header.get(&kind.key())? {
                    FieldValue::Bytes(b) => b.clone(),
                    _ => Vec::new(),
                };
                Some((kind, expected, State::new(kind)))
            })
            .collect();
        Self { checks }
    }

    /// Whether the header carries no digest, so there is nothing to check.
    pub fn is_empty(&self) -> bool {
        self.checks.is_empty()
    }

    /// Feed the next bytes of data.
    pub fn update(&mut self, data: &[u8]) {
        for (_, _, state) in &mut self.checks {
            state.update(data);
        }
    }

    /// Compare every digest, returning the kinds that were checked.
    pub fn finish(self) -> Result<Vec<DigestKind>> {
        let mut verified = Vec::with_capacity(self.checks.len());
        for (kind, expected, state) in self.checks {
            if state.finish() != expected {
                return Err(Error::DigestMismatch { key: kind.key() });
            }
            verified.push(kind);
        }
        Ok(verified)
    }
}

/// A reader that verifies the digests as the data streams through.
///
/// At end of data it fails with [`io::ErrorKind::InvalidData`], wrapping
/// [`Error::DigestMismatch`], if any digest disagrees. Data read before then
/// is unverified, so a caller writing it out must discard it on that error.
pub struct VerifyingReader<R> {
    inner: R,
    verifier: Option<Verifier>,
    verified: Vec<DigestKind>,
}

impl<R: Read> VerifyingReader<R> {
    /// Wrap `inner`, the data of the entry `header` describes.
    pub fn new(inner: R, header: &Header) -> Self {
        Self {
            inner,
            verifier: Some(Verifier::new(header)),
            verified: Vec::new(),
        }
    }

    /// The digests checked, once the data has been read to its end.
    pub fn verified(&self) -> &[DigestKind] {
        &self.verified
    }
}

impl<R: Read> Read for VerifyingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            if let Some(v) = &mut self.verifier {
                v.update(&buf[..n]);
            }
        } else if !buf.is_empty()
            && let Some(v) = self.verifier.take()
        {
            self.verified = v
                .finish()
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
        Ok(n)
    }
}

/// POSIX `cksum`: CRC-32 with polynomial `0x04C11DB7`, unreflected, over the
/// data and then its length (least significant byte first, without trailing
/// zero bytes), complemented. `CKS` matched it for all 12 files in the
/// samples.
#[derive(Default)]
struct Cksum {
    crc: u32,
    len: u64,
}

const fn cksum_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CKSUM_TABLE: [u32; 256] = cksum_table();

impl Cksum {
    fn byte(crc: u32, b: u8) -> u32 {
        (crc << 8) ^ CKSUM_TABLE[((crc >> 24) as u8 ^ b) as usize]
    }

    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.crc = Self::byte(self.crc, b);
        }
        self.len = self.len.wrapping_add(data.len() as u64);
    }

    fn finish(self) -> u32 {
        let mut crc = self.crc;
        let mut n = self.len;
        while n != 0 {
            crc = Self::byte(crc, n as u8);
            n >>= 8;
        }
        !crc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cksum_matches_posix() {
        // `printf 'hello\n' | cksum` prints 3015617425, the CKS of
        // dir/hello.txt in the samples; an empty input gives 4294967295.
        let mut c = Cksum::default();
        c.update(b"hello\n");
        assert_eq!(c.finish(), 3015617425);
        assert_eq!(Cksum::default().finish(), 4294967295);
    }
}
