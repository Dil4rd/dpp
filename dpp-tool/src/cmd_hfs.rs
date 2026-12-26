use std::io;
use std::path::Path;
use std::time::Instant;

use crate::extract;
use crate::pipeline::{open_hfs, open_pipeline};
use crate::style::*;
use crate::{FindArgs, HfsCommand};

pub(crate) fn run(
    cmd: HfsCommand,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        HfsCommand::Info { dmg } => info(&dmg, mode),
        HfsCommand::Ls { dmg, path } => ls(&dmg, &path, mode),
        HfsCommand::Tree { dmg, path, depth } => tree(&dmg, path.as_deref(), depth, mode),
        HfsCommand::Cat { dmg, path } => cat(&dmg, &path, mode),
        HfsCommand::Stat { dmg, path } => stat(&dmg, &path, mode),
        HfsCommand::Find { dmg, args } => find(&dmg, args, mode),
        HfsCommand::Extract {
            dmg,
            path,
            output,
            force,
        } => extract_cmd(&dmg, path.as_deref(), &output, force, mode),
    }
}

fn info(dmg_path: &Path, mode: dpp::ExtractMode) -> Result<(), Box<dyn std::error::Error>> {
    let dmg_str = dmg_path.display();
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut hfs = open_hfs(&mut pipeline, mode)?;
    // A damaged root thread should not hide the rest of the header.
    let name = hfs
        .volume_name()
        .unwrap_or_else(|e| format!("(unreadable: {e})"));
    let vh = hfs.volume_header();

    let (d, r) = (dim(), reset());
    header(&format!("HFS+ Volume: {dmg_str}"));

    section("Volume Header");
    kv("Name", &name);
    let sig = if vh.is_hfsx {
        format!("HFSX {d}(case-sensitive){r}")
    } else {
        format!("HFS+ {d}(case-insensitive){r}")
    };
    kv("Signature", &sig);
    kv("Version", &vh.version.to_string());
    kv("Block size", &format!("{} bytes", vh.block_size));
    kv("Total blocks", &format_commas(vh.total_blocks as u64));
    kv("Free blocks", &format_commas(vh.free_blocks as u64));
    kv_highlight("Files", &format_commas(vh.file_count as u64));
    kv_highlight("Folders", &format_commas(vh.folder_count as u64));
    outln!();

    Ok(())
}

fn ls(
    dmg_path: &Path,
    path: &str,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let dmg_str = dmg_path.display();
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut hfs = open_hfs(&mut pipeline, mode)?;

    let mut entries = hfs.list_directory(path)?;
    entries.sort_by(|a, b| {
        let a_dir = a.kind == hfsplus::EntryKind::Directory;
        let b_dir = b.kind == hfsplus::EntryKind::Directory;
        let a_name = dpp::FsName::Utf16(a.name.clone()).to_escaped_display();
        let b_name = dpp::FsName::Utf16(b.name.clone()).to_escaped_display();
        b_dir.cmp(&a_dir).then_with(|| a_name.cmp(&b_name))
    });

    let (d, r) = (dim(), reset());
    header(&format!("{dmg_str}:{path}"));
    outln!();
    outln!("  {d}{:<5} {:>12}  Name{r}", "Kind", "Size");
    outln!("  {d}{}{r}", "-".repeat(56));

    for entry in &entries {
        let color = kind_color(entry.kind);
        let icon = kind_icon(entry.kind);
        let size_str = if entry.kind == hfsplus::EntryKind::File {
            format_size(entry.size)
        } else {
            "-".to_string()
        };
        let display = dpp::FsName::Utf16(entry.name.clone()).to_escaped_display();

        outln!("  {d}{icon}{r}   {:>12}  {color}{display}{r}", size_str);
    }

    outln!();
    let file_count = entries
        .iter()
        .filter(|e| e.kind == hfsplus::EntryKind::File)
        .count();
    let dir_count = entries
        .iter()
        .filter(|e| e.kind == hfsplus::EntryKind::Directory)
        .count();
    outln!(
        "  {d}{} file(s), {} directory(ies){r}",
        file_count,
        dir_count
    );
    outln!();

    Ok(())
}

fn tree(
    dmg_path: &Path,
    path: Option<&str>,
    max_depth: usize,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let dmg_str = dmg_path.display();
    let base_path = path.unwrap_or("/");

    let mut pipeline = open_pipeline(dmg_path)?;
    let mut hfs = open_hfs(&mut pipeline, mode)?;

    header(&format!("Tree: {dmg_str}:{base_path}"));
    outln!();

    let entries = hfs.list_directory(base_path)?;
    print_tree(&mut hfs, entries, "", 0, max_depth)?;
    outln!();

    Ok(())
}

fn print_tree(
    hfs: &mut dpp::HfsHandle,
    mut entries: Vec<hfsplus::DirEntry>,
    prefix: &str,
    depth: usize,
    max_depth: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let (d, r, b) = (dim(), reset(), bold());

    if depth > max_depth {
        outln!("  {prefix}{d}{TEE} ...{r}");
        return Ok(());
    }

    entries.sort_by(|a, b| {
        let a_dir = a.kind == hfsplus::EntryKind::Directory;
        let b_dir = b.kind == hfsplus::EntryKind::Directory;
        let a_name = dpp::FsName::Utf16(a.name.clone()).to_escaped_display();
        let b_name = dpp::FsName::Utf16(b.name.clone()).to_escaped_display();
        b_dir.cmp(&a_dir).then_with(|| a_name.cmp(&b_name))
    });

    for (i, entry) in entries.iter().enumerate() {
        let is_last = i == entries.len() - 1;
        let connector = if is_last { ELBOW } else { TEE };
        let child_prefix = if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}{PIPE}   ")
        };

        let color = kind_color(entry.kind);
        let size_str = if entry.kind == hfsplus::EntryKind::File {
            format!("  {d}{}{r}", format_size(entry.size))
        } else {
            String::new()
        };
        let display = dpp::FsName::Utf16(entry.name.clone()).to_escaped_display();

        outln!("  {prefix}{d}{connector}{r} {color}{b}{display}{r}{size_str}");

        if entry.kind == hfsplus::EntryKind::Directory
            && entry.name.first() != Some(&u16::from(b'.'))
        {
            let children = hfs.list_directory_by_id(entry.cnid)?;
            print_tree(hfs, children, &child_prefix, depth + 1, max_depth)?;
        }
    }

    Ok(())
}

fn cat(
    dmg_path: &Path,
    path: &str,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipeline = crate::pipeline::open_pipeline_quiet(dmg_path)?;
    let mut hfs = pipeline.open_hfs_with_mode(mode)?;

    let mut stdout = io::stdout().lock();
    hfs.read_file_to(path, &mut stdout)?;

    Ok(())
}

fn stat(
    dmg_path: &Path,
    path: &str,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut hfs = open_hfs(&mut pipeline, mode)?;

    let stat = hfs.stat(path)?;

    let (d, r) = (dim(), reset());
    header(&format!("stat: {path}"));

    section("Metadata");
    kv("CNID", &stat.cnid.to_string());
    kv("Kind", &format!("{:?}", stat.kind));
    kv(
        "Size",
        &format!("{} ({})", format_size(stat.size), format_commas(stat.size)),
    );
    kv("Permissions", &mode_string(stat.permissions.mode));
    kv(
        "Owner",
        &format!(
            "{}:{}",
            stat.permissions.owner_id, stat.permissions.group_id
        ),
    );
    kv("Data fork extents", &stat.data_fork_extents.to_string());

    if stat.resource_fork_size > 0 {
        kv("Resource fork", &format_size(stat.resource_fork_size));
    }

    if let Some(compression) = stat.compression {
        kv(
            "Compression",
            &format!(
                "decmpfs type {} {d}(size above is decompressed){r}",
                compression.compression_type
            ),
        );
    }

    kv(
        "Created",
        &format!("{} {d}(HFS+ timestamp){r}", stat.create_date),
    );
    kv(
        "Modified",
        &format!("{} {d}(HFS+ timestamp){r}", stat.modify_date),
    );
    outln!();

    Ok(())
}

fn extract_cmd(
    dmg_path: &Path,
    path: Option<&str>,
    output: &Path,
    force: bool,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let base_path = path.unwrap_or("/");
    let dmg_str = dmg_path.display();
    header(&format!("Extract HFS+: {dmg_str}:{base_path}"));

    let mut pipeline = open_pipeline(dmg_path)?;
    let hfs = open_hfs(&mut pipeline, mode)?;
    let mut fs = dpp::FilesystemHandle::Hfs(Box::new(hfs));

    let stats = extract::extract_filesystem(&mut fs, base_path, output, force)?;
    extract::print_extract_summary(&stats, output)?;

    Ok(())
}

fn find(
    dmg_path: &Path,
    args: FindArgs,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut name_pattern = args.name;
    let mut type_filter: Option<hfsplus::EntryKind> = match args.file_type {
        None => None,
        Some('f') => Some(hfsplus::EntryKind::File),
        Some('d') => Some(hfsplus::EntryKind::Directory),
        Some('l') => Some(hfsplus::EntryKind::Symlink),
        Some(other) => return Err(format!("unknown type '{other}' (use f, d, or l)").into()),
    };

    // Default: find *.pkg files
    if name_pattern.is_none() && type_filter.is_none() {
        name_pattern = Some("*.pkg".to_string());
        type_filter = Some(hfsplus::EntryKind::File);
    }

    let mut pipeline = open_pipeline(dmg_path)?;
    let mut hfs = open_hfs(&mut pipeline, mode)?;

    spinner_msg("Walking filesystem");
    let t = Instant::now();
    let entries = hfs.walk()?;
    spinner_done(&format!(" ({})", format_duration(t.elapsed())));

    let matches: Vec<_> = entries
        .iter()
        .filter(|e| {
            if let Some(ref kind) = type_filter
                && e.entry.kind != *kind
            {
                return false;
            }
            if let Some(ref pattern) = name_pattern {
                let basename = dpp::FsName::Utf16(e.entry.name.clone()).to_escaped_display();
                if !glob_match(pattern, &basename) {
                    return false;
                }
            }
            true
        })
        .collect();

    let (d, r) = (dim(), reset());
    outln!();
    if matches.is_empty() {
        outln!("  {d}No matches found{r}");
    } else {
        for entry in &matches {
            let color = kind_color(entry.entry.kind);
            let size_str = if entry.entry.kind == hfsplus::EntryKind::File {
                format!("  {d}{}{r}", format_size(entry.entry.size))
            } else {
                String::new()
            };
            let display_path = dpp::FsWalkEntry::from(*entry).display_path();
            outln!(
                "  {d}{}{r} {color}{display_path}{r}{size_str}",
                kind_icon(entry.entry.kind),
            );
        }
        outln!();
        outln!("  {d}{} match(es){r}", matches.len());
    }
    outln!();

    Ok(())
}
