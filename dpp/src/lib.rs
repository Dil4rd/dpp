pub mod apple_archive;
pub mod error;
#[cfg(feature = "extract")]
mod host_path;
pub mod limits;
pub mod name;
pub mod payload;
pub mod pipeline;

pub use apple_archive::{AppleArchive, Payload, open_payload_file};
pub use error::{DppError, Result};
pub use limits::{DEFAULT_MAX_IN_MEMORY, DEFAULT_MAX_OUTPUT, DEFAULT_MAX_PAYLOAD, Limits};
pub use name::FsName;
pub use payload::{StreamedPayload, open_payload, open_payload_streaming, pbzx_archive};
pub use pipeline::{
    ApfsHandle, DmgPipeline, ExtractMode, FilesystemHandle, FsDirEntry, FsEntryKind, FsFileStat,
    FsType, FsVolumeInfo, FsWalkEntry, FsXattr, HfsHandle, PkgSource,
};
#[cfg(feature = "extract")]
pub use pipeline::{ExtractOptions, ExtractStats};

/// Whether an extended attribute is user data or compression machinery.
///
/// Re-exported through `apfs`, which shares the type with `hfsplus`, so `dpp`
/// needs no direct dependency on `cmpfs`.
pub use apfs::XattrKind;

// Re-export underlying crates
pub use apfs;
pub use apple_aar;
pub use hfsplus;
pub use pbzx;
pub use udif;
pub use xara;

#[cfg(test)]
mod tests;
