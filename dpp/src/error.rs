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

    /// An Apple Archive failed to read, or one of its entries failed to
    /// extract. `entry` names the entry when the failure belongs to one, as a
    /// digest mismatch or a short `DAT` does.
    #[error(
        "Apple Archive{}: {source}",
        .entry.as_ref().map(|e| format!(" entry {e}")).unwrap_or_default()
    )]
    AppleArchive {
        /// The entry's path, when the failure belongs to one entry.
        entry: Option<String>,
        /// The underlying error.
        #[source]
        source: apple_aar::Error,
    },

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

impl From<apple_aar::Error> for DppError {
    fn from(source: apple_aar::Error) -> Self {
        DppError::AppleArchive {
            entry: None,
            source,
        }
    }
}

impl DppError {
    /// `(size, limit)` when a size limit refused the read, whichever layer
    /// enforced it: `dpp` itself or one of the format crates.
    pub fn limit_exceeded(&self) -> Option<(u64, u64)> {
        match self {
            DppError::LimitExceeded { size, limit, .. }
            | DppError::Dmg(udif::DppError::OutputTooLarge { size, limit })
            | DppError::Dmg(udif::DppError::PlistTooLarge { size, limit })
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
