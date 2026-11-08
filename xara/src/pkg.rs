use std::io::{Read, Seek, Write};

use crate::XarArchive;
use crate::error::{Result, XarError};
use crate::toc::{XarFile, XarFileType};

/// Largest `Distribution` or `PackageInfo` document read into memory. These are
/// small XML files, so they get a tight bound of their own, never looser than
/// the archive's [`XarArchive::set_max_file_size`] limit.
pub const MAX_METADATA_SIZE: u64 = 16 << 20; // 16 MiB

/// High-level reader for macOS .pkg (flat package) files.
/// Wraps a XarArchive with PKG-specific knowledge.
pub struct PkgReader<R: Read + Seek> {
    xar: XarArchive<R>,
}

impl<R: Read + Seek> PkgReader<R> {
    /// Open a .pkg file
    pub fn open(reader: R) -> Result<Self> {
        let xar = XarArchive::open(reader)?;
        Ok(PkgReader { xar })
    }

    /// Is this a product package (has Distribution XML)?
    pub fn is_product_package(&self) -> bool {
        self.xar.find("Distribution").is_some()
    }

    /// Get the Distribution XML (product packages only).
    ///
    /// Fails with [`XarError::OutputTooLarge`] above [`MAX_METADATA_SIZE`].
    pub fn distribution(&mut self) -> Result<Option<String>> {
        match self.xar.find("Distribution") {
            Some(file) => {
                let file = file.clone();
                self.read_metadata(&file).map(Some)
            }
            None => Ok(None),
        }
    }

    /// Read a small metadata document, bounded by [`MAX_METADATA_SIZE`] or the
    /// archive's own limit, whichever is tighter.
    fn read_metadata(&mut self, file: &XarFile) -> Result<String> {
        let limit = match self.xar.max_file_size() {
            Some(own) => own.min(MAX_METADATA_SIZE),
            None => MAX_METADATA_SIZE,
        };
        let data = self.xar.read_file_within(file, Some(limit))?;
        Ok(String::from_utf8_lossy(&data).to_string())
    }

    /// List component package names.
    /// For product packages, these are subdirectories like "foo.pkg".
    /// For component packages, returns a single empty string.
    pub fn components(&self) -> Vec<String> {
        let mut components = Vec::new();

        // Product packages have directories ending in .pkg at the root level
        for file in self.xar.files() {
            if file.parent.is_none()
                && file.file_type == XarFileType::Directory
                && file.name.ends_with(".pkg")
            {
                components.push(file.name.clone());
            }
        }

        // If no .pkg directories found, this is a component package
        if components.is_empty()
            && (self.xar.find("Payload").is_some() || self.xar.find("PackageInfo").is_some())
        {
            components.push(String::new());
        }

        components
    }

    /// Get PackageInfo XML for a component.
    ///
    /// Fails with [`XarError::OutputTooLarge`] above [`MAX_METADATA_SIZE`].
    pub fn package_info(&mut self, component: &str) -> Result<Option<String>> {
        let path = if component.is_empty() {
            "PackageInfo".to_string()
        } else {
            format!("{}/PackageInfo", component)
        };

        match self.xar.find(&path) {
            Some(file) => {
                let file = file.clone();
                self.read_metadata(&file).map(Some)
            }
            None => Ok(None),
        }
    }

    /// Extract Payload (PBZX data) for a component into memory
    pub fn payload(&mut self, component: &str) -> Result<Vec<u8>> {
        let path = if component.is_empty() {
            "Payload".to_string()
        } else {
            format!("{}/Payload", component)
        };

        match self.xar.find(&path) {
            Some(file) => {
                let file = file.clone();
                self.xar.read_file(&file)
            }
            None => Err(XarError::FileNotFound(path)),
        }
    }

    /// Stream Payload to a writer
    pub fn payload_to<W: Write>(&mut self, component: &str, writer: W) -> Result<u64> {
        let path = if component.is_empty() {
            "Payload".to_string()
        } else {
            format!("{}/Payload", component)
        };

        match self.xar.find(&path) {
            Some(file) => {
                let file = file.clone();
                self.xar.read_file_to(&file, writer)
            }
            None => Err(XarError::FileNotFound(path)),
        }
    }

    /// Access the underlying XAR archive
    pub fn xar(&self) -> &XarArchive<R> {
        &self.xar
    }

    /// Access the underlying XAR archive mutably
    pub fn xar_mut(&mut self) -> &mut XarArchive<R> {
        &mut self.xar
    }

    /// List all files in the archive
    pub fn list_files(&self) -> Vec<String> {
        self.xar.files().iter().map(|f| f.path.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::xar_declaring;
    use std::io::Cursor;

    fn pkg(entries: &[(&str, u64)]) -> PkgReader<Cursor<Vec<u8>>> {
        PkgReader::open(Cursor::new(xar_declaring(entries))).unwrap()
    }

    fn assert_too_large(err: XarError, limit: u64) {
        assert!(
            matches!(err, XarError::OutputTooLarge { limit: l, .. } if l == limit),
            "{err:?}"
        );
    }

    #[test]
    fn distribution_over_the_metadata_limit_is_rejected() {
        let mut pkg = pkg(&[("Distribution", MAX_METADATA_SIZE + 1)]);
        assert_too_large(pkg.distribution().unwrap_err(), MAX_METADATA_SIZE);
    }

    #[test]
    fn package_info_over_the_metadata_limit_is_rejected() {
        let mut pkg = pkg(&[("PackageInfo", MAX_METADATA_SIZE + 1)]);
        assert_too_large(pkg.package_info("").unwrap_err(), MAX_METADATA_SIZE);
    }

    /// Disabling the archive's limit does not lift the metadata one.
    #[test]
    fn metadata_limit_holds_when_the_archive_limit_is_disabled() {
        let mut pkg = pkg(&[("Distribution", MAX_METADATA_SIZE + 1)]);
        pkg.xar_mut().set_max_file_size(None);
        assert_too_large(pkg.distribution().unwrap_err(), MAX_METADATA_SIZE);
    }

    /// A tighter archive limit wins over the metadata one.
    #[test]
    fn tighter_archive_limit_applies_to_metadata() {
        let mut pkg = pkg(&[("PackageInfo", 2048)]);
        pkg.xar_mut().set_max_file_size(Some(1024));
        assert_too_large(pkg.package_info("").unwrap_err(), 1024);
    }
}
