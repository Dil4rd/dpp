use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use crate::style::*;

static LIMITS: OnceLock<dpp::Limits> = OnceLock::new();
static VERIFY_SEAL: OnceLock<bool> = OnceLock::new();

/// Set `--no-verify-seal` from the command line. Called once, before any
/// command.
pub(crate) fn set_verify_seal(verify: bool) {
    let _ = VERIFY_SEAL.set(verify);
}

/// Set the limits from the command line. Called once, before any command.
pub(crate) fn set_limits(limits: dpp::Limits) {
    let _ = LIMITS.set(limits);
}

/// The limits every command opens images under.
pub(crate) fn limits() -> dpp::Limits {
    LIMITS.get().copied().unwrap_or_default()
}

/// `udif` reader options carrying the limits, for commands that open a DMG
/// without the pipeline.
pub(crate) fn dmg_options() -> udif::DmgReaderOptions {
    let limits = limits();
    udif::DmgReaderOptions {
        max_in_memory: limits.partition,
        max_output: limits.output,
        ..Default::default()
    }
}

pub(crate) fn open_pipeline(
    dmg_path: &Path,
) -> Result<dpp::DmgPipeline, Box<dyn std::error::Error>> {
    spinner_msg(&format!("Opening {}", dmg_path.display()));
    let t = Instant::now();
    let pipeline = open_pipeline_quiet(dmg_path)?;
    spinner_done(&format!(" ({})", format_duration(t.elapsed())));
    Ok(pipeline)
}

/// [`open_pipeline`] without progress output, for commands that write data
/// to stdout.
pub(crate) fn open_pipeline_quiet(dmg_path: &Path) -> dpp::Result<dpp::DmgPipeline> {
    let mut pipeline = dpp::DmgPipeline::open_with_limits(dmg_path, limits())?;
    pipeline.set_verify_seal(VERIFY_SEAL.get().copied().unwrap_or(true));
    Ok(pipeline)
}

/// Parse a size for `--max-in-memory` / `--max-payload`: plain bytes, or a
/// number with a binary unit (`KiB`, `MiB`, `GiB`, `TiB`, or `K`, `M`, `G`,
/// `T`), or `none` / `unlimited` for no limit. Zero is rejected: it would
/// refuse every read, which is never what was meant.
pub(crate) fn parse_size_limit(s: &str) -> Result<Option<u64>, String> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("unlimited") {
        return Ok(None);
    }
    let split = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let (digits, unit) = t.split_at(split);
    if digits.is_empty() {
        return Err(format!(
            "`{s}` is not a size (e.g. 4GiB, 512MiB, 1073741824, none)"
        ));
    }
    let value: u64 = digits.parse().map_err(|_| format!("`{s}` is too large"))?;
    let shift = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kib" => 10,
        "m" | "mib" => 20,
        "g" | "gib" => 30,
        "t" | "tib" => 40,
        other => return Err(format!("unknown unit `{other}` (use KiB, MiB, GiB or TiB)")),
    };
    let bytes = value
        .checked_mul(1u64 << shift)
        .ok_or_else(|| format!("`{s}` is too large"))?;
    if bytes == 0 {
        return Err("a limit of 0 would refuse every read; use `none` for no limit".into());
    }
    Ok(Some(bytes))
}

/// `(size, limit, is_payload)` when a size limit refused the read.
pub(crate) fn limit_of(e: &(dyn std::error::Error + 'static)) -> Option<(u64, u64, bool)> {
    if let Some(e) = e.downcast_ref::<dpp::DppError>() {
        let payload = matches!(
            e,
            dpp::DppError::LimitExceeded {
                what: "payload",
                ..
            }
        );
        return e.limit_exceeded().map(|(s, l)| (s, l, payload));
    }
    let (size, limit) = if let Some(
        udif::DppError::OutputTooLarge { size, limit }
        | udif::DppError::PlistTooLarge { size, limit },
    ) = e.downcast_ref()
    {
        (*size, *limit)
    } else if let Some(hfsplus::HfsPlusError::OutputTooLarge { size, limit }) = e.downcast_ref() {
        (*size, *limit)
    } else if let Some(apfs::ApfsError::OutputTooLarge { size, limit }) = e.downcast_ref() {
        (*size, *limit)
    } else if let Some(xara::XarError::OutputTooLarge { size, limit }) = e.downcast_ref() {
        (*size, *limit)
    } else {
        return None;
    };
    Some((size, limit, false))
}

pub(crate) fn open_hfs(
    pipeline: &mut dpp::DmgPipeline,
    mode: dpp::ExtractMode,
) -> Result<dpp::HfsHandle, Box<dyn std::error::Error>> {
    spinner_msg("Extracting HFS+ partition");
    let t = Instant::now();
    let hfs = match pipeline.open_hfs_with_mode(mode) {
        Ok(hfs) => hfs,
        Err(dpp::DppError::NoHfsPartition) => {
            eprintln!(" {}failed{}", red(), reset());
            return Err(
                "This DMG does not contain an HFS+ partition. Try the `apfs` subcommand instead."
                    .into(),
            );
        }
        Err(e) => return Err(e.into()),
    };
    spinner_done(&format!(" ({})", format_duration(t.elapsed())));
    Ok(hfs)
}

pub(crate) fn open_filesystem(
    pipeline: &mut dpp::DmgPipeline,
    mode: dpp::ExtractMode,
) -> Result<dpp::FilesystemHandle, Box<dyn std::error::Error>> {
    spinner_msg("Detecting and extracting filesystem");
    let t = Instant::now();
    let fs = match pipeline.open_filesystem_with_mode(mode) {
        Ok(fs) => fs,
        Err(dpp::DppError::NoFilesystemPartition) => {
            eprintln!(" {}failed{}", red(), reset());
            return Err("This DMG does not contain an HFS+ or APFS partition.".into());
        }
        Err(e) => return Err(e.into()),
    };
    let type_label = match fs.fs_type() {
        dpp::FsType::HfsPlus => "HFS+",
        dpp::FsType::Apfs => "APFS",
    };
    spinner_done(&format!(
        " ({}, {})",
        type_label,
        format_duration(t.elapsed())
    ));
    Ok(fs)
}

pub(crate) fn open_apfs(
    pipeline: &mut dpp::DmgPipeline,
    mode: dpp::ExtractMode,
) -> Result<dpp::ApfsHandle, Box<dyn std::error::Error>> {
    spinner_msg("Extracting APFS partition");
    let t = Instant::now();
    let apfs = match pipeline.open_apfs_with_mode(mode) {
        Ok(apfs) => apfs,
        Err(dpp::DppError::NoApfsPartition) => {
            eprintln!(" {}failed{}", red(), reset());
            return Err(
                "This DMG does not contain an APFS partition. Try the `hfs` subcommand instead."
                    .into(),
            );
        }
        Err(e) => return Err(e.into()),
    };
    spinner_done(&format!(" ({})", format_duration(t.elapsed())));
    Ok(apfs)
}

#[cfg(test)]
mod tests {
    use super::parse_size_limit;

    #[test]
    fn sizes_parse() {
        assert_eq!(parse_size_limit("1024"), Ok(Some(1024)));
        assert_eq!(parse_size_limit("4GiB"), Ok(Some(4 << 30)));
        assert_eq!(parse_size_limit("512mib"), Ok(Some(512 << 20)));
        assert_eq!(parse_size_limit("2G"), Ok(Some(2 << 30)));
        assert_eq!(parse_size_limit("1 TiB"), Ok(Some(1 << 40)));
        assert_eq!(parse_size_limit("none"), Ok(None));
        assert_eq!(parse_size_limit("Unlimited"), Ok(None));
    }

    #[test]
    fn bad_sizes_are_rejected() {
        for s in [
            "",
            "0",
            "0GiB",
            "GiB",
            "4GB",
            "-1",
            "1.5GiB",
            "99999999999TiB",
        ] {
            assert!(parse_size_limit(s).is_err(), "{s}");
        }
    }
}
