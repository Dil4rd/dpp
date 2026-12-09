use thiserror::Error;

#[derive(Error, Debug)]
pub enum DppError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("DMG error: {0}")]
    Dmg(#[from] udif::DppError),

    #[error("HFS+ error: {0}")]
    Hfs(#[from] hfsplus::HfsPlusError),

    #[error("XAR error: {0}")]
    Xar(#[from] xara::XarError),

    #[error("PBZX error: {0}")]
    Pbzx(#[from] pbzx::PbzxError),

    #[error("APFS error: {0}")]
    Apfs(#[from] apfs::ApfsError),

    #[error("file not found: {0}")]
    FileNotFound(String),

    #[error("no HFS+ partition found in DMG")]
    NoHfsPartition,

    #[error("no APFS partition found in DMG")]
    NoApfsPartition,

    #[error("no filesystem partition found in DMG")]
    NoFilesystemPartition,

    #[error("invalid path: {0}")]
    InvalidPath(String),

    #[error("no entries found under: {0}")]
    NoEntriesFound(String),

    /// A size limit from [`crate::Limits`] refused the read. The input may be
    /// valid: raise the limit or use a streaming read.
    #[error("{what} is {size} bytes, over the {limit}-byte limit")]
    LimitExceeded {
        /// What was refused, e.g. `"payload"`.
        what: &'static str,
        /// What was found. A PBZX payload declares its size, so this is the
        /// declared total. A gzip payload declares none, so decoding stops one
        /// byte past the limit and this is `limit + 1`.
        size: u64,
        limit: u64,
    },
}

impl DppError {
    /// `(size, limit)` when a size limit refused the read, whichever layer
    /// enforced it: `dpp` itself or one of the format crates.
    pub fn limit_exceeded(&self) -> Option<(u64, u64)> {
        match self {
            DppError::LimitExceeded { size, limit, .. }
            | DppError::Dmg(udif::DppError::OutputTooLarge { size, limit })
            | DppError::Hfs(hfsplus::HfsPlusError::OutputTooLarge { size, limit })
            | DppError::Apfs(apfs::ApfsError::OutputTooLarge { size, limit })
            | DppError::Xar(xara::XarError::OutputTooLarge { size, limit }) => {
                Some((*size, *limit))
            }
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, DppError>;
