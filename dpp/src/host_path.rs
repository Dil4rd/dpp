//! Turning filesystem paths from an image into paths on the host.
//!
//! Extraction writes entries whose names came from an untrusted image. Each
//! component is mapped on its own, before joining, so no component can carry
//! a separator, a drive prefix or an NTFS alternate data stream.
//!
//! The mapping is a pure function of the name and the host OS, so the Windows
//! rules are tested on every OS.

use std::path::PathBuf;

use crate::error::{DppError, Result};

/// Which host's naming rules apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostOs {
    /// Any name without `/` or NUL is valid, so names are kept as they are.
    Unix,
    /// NTFS forbids some characters and names; see [`host_component`].
    Windows,
}

impl HostOs {
    /// The OS this build runs on.
    pub(crate) fn current() -> Self {
        if cfg!(windows) {
            HostOs::Windows
        } else {
            HostOs::Unix
        }
    }
}

/// Windows device names, reserved in every directory, with or without an
/// extension. From Microsoft's "Naming Files, Paths, and Namespaces": *"CON,
/// PRN, AUX, NUL, COM1 ... COM9, COM¹, COM², COM³, LPT1 ... LPT9, LPT¹, LPT²,
/// and LPT³ ... NUL.txt and NUL.tar.gz are both equivalent to NUL"*. Samba's
/// `reserved_names` (`source3/smbd/mangle_hash2.c`) is the same list without
/// the superscripts.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "COM¹", "COM²", "COM³", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// One path component, as a name the host can store.
///
/// On Unix the name is kept as is. On Windows, characters NTFS forbids are
/// mapped to the Services for Macintosh private-use code points, the
/// encoding macOS's SMB client writes and Samba's `vfs_fruit` reads back. From
/// xnu's `bsd/vfs/vfs_utfconv.c` (`ucs_to_sfm`, table after "Invalid NTFS
/// filename characters are encodeded using the SFM ... private use Unicode
/// characters") and Samba's `macos_unix_to_ucs2`
/// (`source3/lib/string_replace.c`):
///
/// | Character | SFM |
/// |---|---|
/// | U+0001..U+001F | U+F001..U+F01F |
/// | `"` `*` `:` `<` `>` `?` `\` `\|` | U+F020..U+F027 |
/// | trailing space | U+F028 |
/// | trailing `.` | U+F029 |
///
/// `:` takes U+F022, the slot SFM gave `/`: xnu's comment says *"for us the
/// colon is a slash and a slash is a colon"*, and Samba maps `':'` to
/// `0xf022`. A macOS host reading the share back therefore sees the original
/// on-disk HFS+ name.
///
/// Refused on every OS: an empty component, `.` and `..`, and NUL. Refused on
/// Windows: reserved device names ([`RESERVED`]). SFM has no encoding for
/// them, and Samba only escapes them by hashing them into an 8.3 name, a
/// rename that cannot be undone; an error at least says which entry it was.
pub(crate) fn host_component(name: &str, os: HostOs) -> Result<String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err(DppError::InvalidPath(format!(
            "path traversal detected: component {name:?}"
        )));
    }
    if name.contains('\0') {
        return Err(DppError::InvalidPath(format!(
            "name {name:?} contains a NUL character"
        )));
    }
    if os == HostOs::Unix {
        return Ok(name.to_string());
    }

    let base = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(base)) {
        return Err(DppError::InvalidPath(format!(
            "{name:?} is a reserved device name on Windows"
        )));
    }

    let count = name.chars().count();
    Ok(name
        .chars()
        .enumerate()
        .map(|(i, c)| sfm_char(c, i + 1 == count))
        .collect())
}

/// SFM encoding of one character; `last` marks the name's final character.
fn sfm_char(c: char, last: bool) -> char {
    let code = match c {
        '\u{1}'..='\u{1f}' => 0xF000 + c as u32,
        '"' => 0xF020,
        '*' => 0xF021,
        ':' => 0xF022,
        '<' => 0xF023,
        '>' => 0xF024,
        '?' => 0xF025,
        '\\' => 0xF026,
        '|' => 0xF027,
        ' ' if last => 0xF028,
        '.' if last => 0xF029,
        _ => return c,
    };
    char::from_u32(code).unwrap_or(c)
}

/// A `/`-separated path relative to the extraction root, as a host path:
/// empty components (leading, trailing or doubled `/`) are skipped and each
/// other component goes through [`host_component`].
pub(crate) fn host_relative_path(path: &str, os: HostOs) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.split('/').filter(|c| !c.is_empty()) {
        out.push(host_component(component, os)?);
    }
    if out.as_os_str().is_empty() {
        return Err(DppError::InvalidPath(format!(
            "empty path after sanitization: {path}"
        )));
    }
    Ok(out)
}

/// Raw filesystem path components as a host path, mapping each component
/// injectively with [`crate::FsName::to_escaped_path_component`] before
/// applying [`host_component`].
pub(crate) fn host_relative_components(
    components: &[crate::FsName],
    os: HostOs,
) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in components {
        let escaped = component.to_escaped_path_component();
        out.push(host_component(&escaped, os)?);
    }
    if out.as_os_str().is_empty() {
        return Err(DppError::InvalidPath(
            "empty path after sanitization".into(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_keeps_names() {
        for name in ["a:b", "ab:c", "x*?<>|\"\\", "trail. ", "CON", "\u{1}"] {
            assert_eq!(host_component(name, HostOs::Unix).unwrap(), name);
        }
    }

    #[test]
    fn windows_maps_to_sfm() {
        let w = |n| host_component(n, HostOs::Windows).unwrap();
        // An HFS+ "a/b" is presented "a:b"; no drive prefix survives.
        assert_eq!(w("a:b"), "a\u{F022}b");
        // No alternate data stream either.
        assert_eq!(w("ab:c"), "ab\u{F022}c");
        assert_eq!(
            w("\"*<>?\\|"),
            "\u{F020}\u{F021}\u{F023}\u{F024}\u{F025}\u{F026}\u{F027}"
        );
        assert_eq!(w("a\u{1}b\u{1f}"), "a\u{F001}b\u{F01F}");
        // Only a trailing space or dot is mapped.
        assert_eq!(w("a b."), "a b\u{F029}");
        assert_eq!(w("a.b "), "a.b\u{F028}");
        assert_eq!(w("plain.txt"), "plain.txt");
    }

    #[test]
    fn windows_refuses_device_names() {
        for name in [
            "CON",
            "con",
            "NUL.txt",
            "nul.tar.gz",
            "COM1",
            "lpt9.log",
            "COM¹",
            "AUX ",
        ] {
            assert!(
                host_component(name, HostOs::Windows).is_err(),
                "{name:?} should be refused"
            );
        }
        for name in ["CONSOLE", "COM10", "xCON", "COM0x"] {
            assert!(host_component(name, HostOs::Windows).is_ok(), "{name:?}");
        }
    }

    #[test]
    fn traversal_and_nul_are_refused_everywhere() {
        for os in [HostOs::Unix, HostOs::Windows] {
            for name in ["", ".", "..", "a\0b"] {
                assert!(host_component(name, os).is_err(), "{name:?} on {os:?}");
            }
        }
    }

    #[test]
    fn relative_paths() {
        let p = host_relative_path("usr/lib/foo.dylib", HostOs::Unix).unwrap();
        assert_eq!(p, PathBuf::from("usr/lib/foo.dylib"));
        let p = host_relative_path("/usr//lib/", HostOs::Unix).unwrap();
        assert_eq!(p, PathBuf::from("usr/lib"));
        assert!(host_relative_path("../etc/passwd", HostOs::Unix).is_err());
        assert!(host_relative_path("usr/../../etc/passwd", HostOs::Unix).is_err());
        assert!(host_relative_path("", HostOs::Unix).is_err());
        assert!(host_relative_path("/", HostOs::Unix).is_err());
        let p = host_relative_path("dir/a:b", HostOs::Windows).unwrap();
        assert_eq!(p, PathBuf::from("dir").join("a\u{F022}b"));
    }

    #[test]
    fn raw_components_map_distinctly_on_every_host() {
        use crate::FsName;
        for os in [HostOs::Unix, HostOs::Windows] {
            let ff = host_relative_components(&[FsName::Bytes(b"x\xff".to_vec())], os).unwrap();
            let fe = host_relative_components(&[FsName::Bytes(b"x\xfe".to_vec())], os).unwrap();
            let lit = host_relative_components(&[FsName::Bytes(br"x\xff".to_vec())], os).unwrap();
            // Compare raw OsStr: on Windows, PathBuf::eq treats `\` as a
            // separator and collapses `\\` when asserting on HostOs::Unix output.
            assert_ne!(ff.as_os_str(), fe.as_os_str());
            assert_ne!(ff.as_os_str(), lit.as_os_str());
            assert_ne!(fe.as_os_str(), lit.as_os_str());

            let slash = host_relative_components(&[FsName::Bytes(b"a/b".to_vec())], os).unwrap();
            let lit_2f =
                host_relative_components(&[FsName::Bytes(br"a\x2fb".to_vec())], os).unwrap();
            assert_ne!(slash.as_os_str(), lit_2f.as_os_str());

            let s1 = host_relative_components(&[FsName::Utf16(vec![0x0061, 0xD800])], os).unwrap();
            let s_lit = host_relative_components(
                &[FsName::Utf16(r"a\u{d800}".encode_utf16().collect())],
                os,
            )
            .unwrap();
            assert_ne!(s1.as_os_str(), s_lit.as_os_str());
        }
        assert!(host_relative_components(&[], HostOs::Unix).is_err());
    }
}
