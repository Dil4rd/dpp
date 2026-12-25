use std::io;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use crate::extract;
use crate::pipeline::{open_filesystem, open_pipeline};
use crate::style::*;
use crate::{FindArgs, FsCommand};

pub(crate) fn run(
    cmd: FsCommand,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    match cmd {
        FsCommand::Info { dmg } => info(&dmg, mode),
        FsCommand::Ls { dmg, path } => ls(&dmg, &path, mode),
        FsCommand::Tree { dmg, path, depth } => tree(&dmg, path.as_deref(), depth, mode),
        FsCommand::Cat { dmg, path } => cat(&dmg, &path, mode),
        FsCommand::Stat { dmg, path } => stat(&dmg, &path, mode),
        FsCommand::Xattr { dmg, path, name } => xattr(&dmg, &path, name.as_deref(), mode),
        FsCommand::Find { dmg, args } => find(&dmg, args, mode),
        FsCommand::Extract {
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
    let fs = open_filesystem(&mut pipeline, mode)?;
    let vi = fs.volume_info();

    let (d, r) = (dim(), reset());
    let type_label = match vi.fs_type {
        dpp::FsType::HfsPlus => "HFS+ Volume",
        dpp::FsType::Apfs => "APFS Volume",
    };
    header(&format!("{type_label}: {dmg_str}"));

    section("Volume Info");
    if let Some(ref name) = vi.name {
        kv("Name", name);
    }
    if let Some(is_hfsx) = vi.is_hfsx {
        let sig = if is_hfsx {
            format!("HFSX {d}(case-sensitive){r}")
        } else {
            format!("HFS+ {d}(case-insensitive){r}")
        };
        kv("Signature", &sig);
    }
    if let Some(version) = vi.version {
        kv("Version", &version.to_string());
    }
    kv("Block size", &format!("{} bytes", vi.block_size));
    if let Some(total) = vi.total_blocks {
        kv("Total blocks", &format_commas(total as u64));
    }
    if let Some(free) = vi.free_blocks {
        kv("Free blocks", &format_commas(free as u64));
    }
    kv_highlight("Files", &format_commas(vi.file_count));
    kv_highlight("Directories", &format_commas(vi.directory_count));
    if let Some(symlinks) = vi.symlink_count {
        kv("Symlinks", &format_commas(symlinks));
    }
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
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    let mut entries = fs.list_directory(path)?;
    entries.sort_by(|a, b| {
        let a_dir = a.kind == dpp::FsEntryKind::Directory;
        let b_dir = b.kind == dpp::FsEntryKind::Directory;
        b_dir.cmp(&a_dir).then(a.name.cmp(&b.name))
    });

    let (d, r) = (dim(), reset());
    header(&format!("{dmg_str}:{path}"));
    outln!();
    outln!("  {d}{:<5} {:>12}  Name{r}", "Kind", "Size");
    outln!("  {d}{}{r}", "-".repeat(56));

    for entry in &entries {
        let color = fs_kind_color(entry.kind);
        let icon = fs_kind_icon(entry.kind);
        let size_str = if entry.kind == dpp::FsEntryKind::File {
            format_size(entry.size)
        } else {
            "-".to_string()
        };

        outln!(
            "  {d}{icon}{r}   {:>12}  {color}{}{r}",
            size_str,
            entry.name
        );
    }

    outln!();
    let file_count = entries
        .iter()
        .filter(|e| e.kind == dpp::FsEntryKind::File)
        .count();
    let dir_count = entries
        .iter()
        .filter(|e| e.kind == dpp::FsEntryKind::Directory)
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
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    header(&format!("Tree: {dmg_str}:{base_path}"));
    outln!();

    let entries = fs.list_directory(base_path)?;
    print_tree(&mut fs, base_path, entries, "", 0, max_depth)?;
    outln!();

    Ok(())
}

fn print_tree(
    fs: &mut dpp::FilesystemHandle,
    path: &str,
    mut entries: Vec<dpp::FsDirEntry>,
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
        let a_dir = a.kind == dpp::FsEntryKind::Directory;
        let b_dir = b.kind == dpp::FsEntryKind::Directory;
        b_dir.cmp(&a_dir).then(a.name.cmp(&b.name))
    });

    for (i, entry) in entries.iter().enumerate() {
        let is_last = i == entries.len() - 1;
        let connector = if is_last { ELBOW } else { TEE };
        let child_prefix = if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}{PIPE}   ")
        };

        let color = fs_kind_color(entry.kind);
        let size_str = if entry.kind == dpp::FsEntryKind::File {
            format!("  {d}{}{r}", format_size(entry.size))
        } else {
            String::new()
        };

        outln!(
            "  {prefix}{d}{connector}{r} {color}{b}{}{r}{size_str}",
            entry.name
        );

        if entry.kind == dpp::FsEntryKind::Directory && !entry.name.starts_with('.') {
            // HFS+ paths write a '/' in a name as ':'. APFS is listed by OID,
            // so its path is not used to find anything.
            let component = match fs.fs_type() {
                dpp::FsType::HfsPlus => dpp::hfsplus::catalog::name_to_path_component(&entry.name),
                dpp::FsType::Apfs => entry.name.clone(),
            };
            let child_path = if path == "/" {
                format!("/{component}")
            } else {
                format!("{path}/{component}")
            };
            let children = match fs {
                dpp::FilesystemHandle::Apfs(apfs) => apfs
                    .list_directory_by_oid(entry.id)?
                    .iter()
                    .map(dpp::FsDirEntry::from)
                    .collect(),
                dpp::FilesystemHandle::Hfs(_) => fs.list_directory(&child_path)?,
            };
            print_tree(
                fs,
                &child_path,
                children,
                &child_prefix,
                depth + 1,
                max_depth,
            )?;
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
    let mut fs = pipeline.open_filesystem_with_mode(mode)?;

    let mut stdout = io::stdout().lock();
    fs.read_file_to(path, &mut stdout)?;

    Ok(())
}

/// List a file's extended attributes, or write one to stdout.
///
/// Values are written raw, not decoded: many are binary plists or serialised
/// structures, and guessing at a rendering would misreport them.
fn xattr(
    dmg_path: &Path,
    path: &str,
    name: Option<&str>,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    let Some(name) = name else {
        let attrs = fs.list_xattrs(path)?;
        header(&format!("xattrs: {path}"));
        if attrs.is_empty() {
            outln!();
            outln!("  {}no extended attributes{}", dim(), reset());
        } else {
            let (d, r) = (dim(), reset());
            section("Attributes");
            for attr in &attrs {
                let size = fs.get_xattr(path, &attr.name)?.map_or(0, |v| v.len());
                // Compression machinery is reported, not hidden, but marked:
                // `cat` already returns the decompressed file, so copying
                // these onto it would make it unreadable on macOS.
                let note = if attr.kind == dpp::XattrKind::Compression {
                    format!(" {d}(compression — already applied by cat){r}")
                } else {
                    String::new()
                };
                kv(&attr.name, &format!("{}{note}", format_size(size as u64)));
            }
        }
        outln!();
        return Ok(());
    };

    let value = fs
        .get_xattr(path, name)?
        .ok_or_else(|| format!("{path} has no extended attribute {name:?}"))?;
    io::stdout().write_all(&value)?;
    Ok(())
}

fn stat(
    dmg_path: &Path,
    path: &str,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    let stat = fs.stat(path)?;

    let (d, r) = (dim(), reset());
    header(&format!("stat: {path}"));

    section("Metadata");
    let id_label = match stat.fs_type {
        dpp::FsType::HfsPlus => "CNID",
        dpp::FsType::Apfs => "OID",
    };
    kv(id_label, &stat.id.to_string());
    kv("Kind", &format!("{:?}", stat.kind));
    kv(
        "Size",
        &format!("{} ({})", format_size(stat.size), format_commas(stat.size)),
    );
    kv("Permissions", &mode_string(stat.mode));
    kv("Owner", &format!("{}:{}", stat.uid, stat.gid));

    if let Some(nlink) = stat.nlink {
        kv("Links", &nlink.to_string());
    }
    if let Some(extents) = stat.data_fork_extents {
        kv("Data fork extents", &extents.to_string());
    }
    if let Some(rsrc_size) = stat.resource_fork_size {
        kv("Resource fork", &format_size(rsrc_size));
    }

    if let Some(compression_type) = stat.compression_type {
        kv(
            "Compression",
            &format!("decmpfs type {compression_type} {d}(size above is decompressed){r}"),
        );
    }

    let time_label = match stat.fs_type {
        dpp::FsType::HfsPlus => "HFS+ timestamp",
        dpp::FsType::Apfs => "APFS nanosecond timestamp",
    };
    kv(
        "Created",
        &format!("{} {d}({time_label}){r}", stat.create_time),
    );
    kv(
        "Modified",
        &format!("{} {d}({time_label}){r}", stat.modify_time),
    );
    outln!();

    Ok(())
}

fn find(
    dmg_path: &Path,
    args: FindArgs,
    mode: dpp::ExtractMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut name_pattern = args.name;
    let mut type_filter = parse_type_filter(args.file_type)?;

    // Default: find *.pkg files
    if name_pattern.is_none() && type_filter.is_none() {
        name_pattern = Some("*.pkg".to_string());
        type_filter = Some(dpp::FsEntryKind::File);
    }

    let mut pipeline = open_pipeline(dmg_path)?;
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    spinner_msg("Walking filesystem");
    let t = Instant::now();
    let entries = fs.walk()?;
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
                let basename = e.path.rsplit('/').next().unwrap_or(&e.path);
                if !glob_match(pattern, basename) {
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
            let color = fs_kind_color(entry.entry.kind);
            let size_str = if entry.entry.kind == dpp::FsEntryKind::File {
                format!("  {d}{}{r}", format_size(entry.entry.size))
            } else {
                String::new()
            };
            outln!(
                "  {d}{}{r} {color}{}{r}{size_str}",
                fs_kind_icon(entry.entry.kind),
                entry.path,
            );
        }
        outln!();
        outln!("  {d}{} match(es){r}", matches.len());
    }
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
    header(&format!("Extract: {dmg_str}:{base_path}"));

    let mut pipeline = open_pipeline(dmg_path)?;
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    let stats = extract::extract_filesystem(&mut fs, base_path, output, force)?;
    extract::print_extract_summary(&stats, output)?;

    Ok(())
}

fn parse_type_filter(
    c: Option<char>,
) -> Result<Option<dpp::FsEntryKind>, Box<dyn std::error::Error>> {
    match c {
        None => Ok(None),
        Some('f') => Ok(Some(dpp::FsEntryKind::File)),
        Some('d') => Ok(Some(dpp::FsEntryKind::Directory)),
        Some('l') => Ok(Some(dpp::FsEntryKind::Symlink)),
        Some(other) => Err(format!("unknown type '{other}' (use f, d, or l)").into()),
    }
}
