use std::io;
use std::path::Path;
use std::time::Instant;

use crate::extract;
use crate::pipeline::{open_apfs, open_pipeline};
use crate::style::*;
use crate::{ApfsCommand, FindArgs};

pub(crate) fn run(
    cmd: ApfsCommand,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        ApfsCommand::Info { dmg } => info(&dmg, mode),
        ApfsCommand::Ls { dmg, path } => ls(&dmg, &path, mode),
        ApfsCommand::Tree { dmg, path, depth } => tree(&dmg, path.as_deref(), depth, mode),
        ApfsCommand::Cat { dmg, path } => cat(&dmg, &path, mode),
        ApfsCommand::Stat { dmg, path } => stat(&dmg, &path, mode),
        ApfsCommand::Find { dmg, args } => find(&dmg, args, mode),
        ApfsCommand::Extract {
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
    let apfs = open_apfs(&mut pipeline, mode)?;
    let vi = apfs.volume_info();

    header(&format!("APFS Volume: {dmg_str}"));

    section("Volume Info");
    kv("Name", &vi.name);
    kv("Block size", &format!("{} bytes", vi.block_size));
    kv_highlight("Files", &format_commas(vi.num_files));
    kv_highlight("Directories", &format_commas(vi.num_directories));
    kv("Symlinks", &format_commas(vi.num_symlinks));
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
    let mut apfs = open_apfs(&mut pipeline, mode)?;

    let mut entries = apfs.list_directory(path)?;
    entries.sort_by(|a, b| {
        let a_dir = a.kind == apfs::EntryKind::Directory;
        let b_dir = b.kind == apfs::EntryKind::Directory;
        let a_name = dpp::FsName::Bytes(a.name.clone()).to_escaped_display();
        let b_name = dpp::FsName::Bytes(b.name.clone()).to_escaped_display();
        b_dir.cmp(&a_dir).then_with(|| a_name.cmp(&b_name))
    });

    let (d, r) = (dim(), reset());
    header(&format!("{dmg_str}:{path}"));
    outln!();
    outln!("  {d}{:<5} {:>12}  Name{r}", "Kind", "Size");
    outln!("  {d}{}{r}", "-".repeat(56));

    for entry in &entries {
        let color = apfs_kind_color(entry.kind);
        let icon = apfs_kind_icon(entry.kind);
        let size_str = if entry.kind == apfs::EntryKind::File {
            format_size(entry.size)
        } else {
            "-".to_string()
        };
        let display = dpp::FsName::Bytes(entry.name.clone()).to_escaped_display();

        outln!("  {d}{icon}{r}   {:>12}  {color}{display}{r}", size_str);
    }

    outln!();
    let file_count = entries
        .iter()
        .filter(|e| e.kind == apfs::EntryKind::File)
        .count();
    let dir_count = entries
        .iter()
        .filter(|e| e.kind == apfs::EntryKind::Directory)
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
    let mut apfs = open_apfs(&mut pipeline, mode)?;

    header(&format!("Tree: {dmg_str}:{base_path}"));
    outln!();

    let entries = apfs.list_directory(base_path)?;
    print_tree(&mut apfs, entries, "", 0, max_depth)?;
    outln!();

    Ok(())
}

/// Print `entries`, then each subdirectory's, which are listed by OID: a name
/// is for display, and need not resolve back to its entry as a path.
fn print_tree(
    apfs: &mut dpp::ApfsHandle,
    mut entries: Vec<apfs::DirEntry>,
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
        let a_dir = a.kind == apfs::EntryKind::Directory;
        let b_dir = b.kind == apfs::EntryKind::Directory;
        let a_name = dpp::FsName::Bytes(a.name.clone()).to_escaped_display();
        let b_name = dpp::FsName::Bytes(b.name.clone()).to_escaped_display();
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

        let color = apfs_kind_color(entry.kind);
        let size_str = if entry.kind == apfs::EntryKind::File {
            format!("  {d}{}{r}", format_size(entry.size))
        } else {
            String::new()
        };
        let display = dpp::FsName::Bytes(entry.name.clone()).to_escaped_display();

        outln!("  {prefix}{d}{connector}{r} {color}{b}{display}{r}{size_str}");

        if entry.kind == apfs::EntryKind::Directory && !entry.name.starts_with(b".") {
            let children = apfs.list_directory_by_oid(entry.oid)?;
            print_tree(apfs, children, &child_prefix, depth + 1, max_depth)?;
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
    let mut apfs = pipeline.open_apfs_with_mode(mode)?;

    let mut stdout = io::stdout().lock();
    apfs.read_file_to(path, &mut stdout)?;

    Ok(())
}

fn stat(
    dmg_path: &Path,
    path: &str,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut apfs = open_apfs(&mut pipeline, mode)?;

    let stat = apfs.stat(path)?;

    let (d, r) = (dim(), reset());
    header(&format!("stat: {path}"));

    section("Metadata");
    kv("OID", &stat.oid.to_string());
    kv("Kind", &format!("{:?}", stat.kind));
    kv(
        "Size",
        &format!("{} ({})", format_size(stat.size), format_commas(stat.size)),
    );
    kv("Permissions", &mode_string(stat.mode));
    kv("Owner", &format!("{}:{}", stat.uid, stat.gid));
    kv("Links", &stat.nlink.to_string());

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
        &format!("{} {d}(APFS nanosecond timestamp){r}", stat.create_time),
    );
    kv(
        "Modified",
        &format!("{} {d}(APFS nanosecond timestamp){r}", stat.modify_time),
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
    header(&format!("Extract APFS: {dmg_str}:{base_path}"));

    let mut pipeline = open_pipeline(dmg_path)?;
    let apfs = open_apfs(&mut pipeline, mode)?;
    let mut fs = dpp::FilesystemHandle::Apfs(Box::new(apfs));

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
    let mut type_filter: Option<apfs::EntryKind> = match args.file_type {
        None => None,
        Some('f') => Some(apfs::EntryKind::File),
        Some('d') => Some(apfs::EntryKind::Directory),
        Some('l') => Some(apfs::EntryKind::Symlink),
        Some(other) => return Err(format!("unknown type '{other}' (use f, d, or l)").into()),
    };

    // Default: find *.pkg files
    if name_pattern.is_none() && type_filter.is_none() {
        name_pattern = Some("*.pkg".to_string());
        type_filter = Some(apfs::EntryKind::File);
    }

    let mut pipeline = open_pipeline(dmg_path)?;
    let mut apfs = open_apfs(&mut pipeline, mode)?;

    spinner_msg("Walking filesystem");
    let t = Instant::now();
    let entries = apfs.walk()?;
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
                let basename = dpp::FsName::Bytes(e.entry.name.clone()).to_escaped_display();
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
            let color = apfs_kind_color(entry.entry.kind);
            let size_str = if entry.entry.kind == apfs::EntryKind::File {
                format!("  {d}{}{r}", format_size(entry.entry.size))
            } else {
                String::new()
            };
            let display_path = dpp::FsWalkEntry::from(*entry).display_path();
            outln!(
                "  {d}{}{r} {color}{display_path}{r}{size_str}",
                apfs_kind_icon(entry.entry.kind),
            );
        }
        outln!();
        outln!("  {d}{} match(es){r}", matches.len());
    }
    outln!();

    Ok(())
}
