//! Size limits applied to everything read from an untrusted image.
//!
//! Every size in a DMG, filesystem, package or payload is declared by the
//! file itself, so without a limit a small crafted image can make the
//! pipeline allocate, or write to disk, as much as it claims. [`Limits`]
//! bounds each stage. The defaults are generous for real images and
//! [`Limits::none`] removes every bound.

/// Default bound on a partition held in memory and on a file read into
/// memory: 4 GiB.
pub const DEFAULT_MAX_IN_MEMORY: u64 = 4 << 30;

/// Default bound on a payload decompressed into memory: 2 GiB.
///
/// Lower than [`DEFAULT_MAX_IN_MEMORY`] because a payload expands from data
/// that is itself already in memory. Larger payloads, such as a Kernel Debug
/// Kit's, need [`crate::open_payload_streaming`] or a raised limit.
pub const DEFAULT_MAX_PAYLOAD: u64 = 2 << 30;

/// Default bound on what a streaming read writes to disk: 64 GiB.
pub const DEFAULT_MAX_OUTPUT: u64 = udif::DEFAULT_MAX_OUTPUT;

/// Size limits for a [`crate::DmgPipeline`] and everything opened from it.
///
/// `None` removes a bound. Construct with [`Limits::default`] or
/// [`Limits::none`] and adjust with the `with_*` methods or by assigning the
/// fields:
///
/// ```
/// let limits = dpp::Limits::default().with_payload(Some(6 << 30));
/// assert_eq!(limits.payload, Some(6 << 30));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Limits {
    /// Largest partition decompressed into memory
    /// ([`crate::ExtractMode::InMemory`]). Default
    /// [`DEFAULT_MAX_IN_MEMORY`].
    pub partition: Option<u64>,
    /// Largest file, extended attribute or package entry read into memory.
    /// Default [`DEFAULT_MAX_IN_MEMORY`].
    pub file: Option<u64>,
    /// Largest payload decompressed into memory. Default
    /// [`DEFAULT_MAX_PAYLOAD`].
    pub payload: Option<u64>,
    /// Largest partition or payload a streaming read writes to disk.
    /// Default [`DEFAULT_MAX_OUTPUT`].
    pub output: Option<u64>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            partition: Some(DEFAULT_MAX_IN_MEMORY),
            file: Some(DEFAULT_MAX_IN_MEMORY),
            payload: Some(DEFAULT_MAX_PAYLOAD),
            output: Some(DEFAULT_MAX_OUTPUT),
        }
    }
}

impl Limits {
    /// No limits at all. Only for trusted input.
    pub const fn none() -> Self {
        Self {
            partition: None,
            file: None,
            payload: None,
            output: None,
        }
    }

    /// Set the in-memory partition and file limits together.
    pub const fn with_in_memory(mut self, max: Option<u64>) -> Self {
        self.partition = max;
        self.file = max;
        self
    }

    /// Set the in-memory partition limit.
    pub const fn with_partition(mut self, max: Option<u64>) -> Self {
        self.partition = max;
        self
    }

    /// Set the in-memory file limit.
    pub const fn with_file(mut self, max: Option<u64>) -> Self {
        self.file = max;
        self
    }

    /// Set the in-memory payload limit.
    pub const fn with_payload(mut self, max: Option<u64>) -> Self {
        self.payload = max;
        self
    }

    /// Set the streaming output limit.
    pub const fn with_output(mut self, max: Option<u64>) -> Self {
        self.output = max;
        self
    }

    /// Reader options for `udif` carrying these limits.
    pub(crate) fn dmg_options(&self) -> udif::DmgReaderOptions {
        udif::DmgReaderOptions {
            max_in_memory: self.partition,
            max_output: self.output,
            ..Default::default()
        }
    }
}
