use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::pipeline::{open_filesystem, open_pipeline};
use crate::style::*;
use crate::{FindArgs, PayloadCommand};

type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

pub(crate) fn run(cmd: PayloadCommand, mode: dpp::ExtractMode) -> BoxResult<()> {
    match cmd {
        PayloadCommand::Info {
            dmg,
            pkg_path,
            component,
        } => {
            let (target, _) = Target::resolve(dmg, pkg_path, component, None)?;
            info(&target, mode)
        }
        PayloadCommand::Ls {
            dmg,
            pkg_path,
            component,
            path,
            verbose,
        } => {
            let (target, path) = Target::resolve(dmg, pkg_path, component, path)?;
            if verbose {
                ls_verbose(&target, path.as_deref())
            } else {
                ls(&target, path.as_deref(), mode)
            }
        }
        PayloadCommand::Tree {
            dmg,
            pkg_path,
            component,
            path,
            depth,
        } => {
            let (target, path) = Target::resolve(dmg, pkg_path, component, path)?;
            tree(&target, path.as_deref(), depth, mode)
        }
        PayloadCommand::Find {
            dmg,
            pkg_path,
            component,
            args,
        } => {
            let (target, _) = Target::resolve(dmg, pkg_path, component, None)?;
            find(&target, args, mode)
        }
        PayloadCommand::Cat {
            dmg,
            pkg_path,
            component,
            file,
        } => {
            let (target, file) = Target::resolve(dmg, pkg_path, component, file)?;
            let file = file.ok_or("missing the file to print")?;
            cat(&target, &file, mode)
        }
        PayloadCommand::Extract {
            dmg,
            pkg_path,
            component,
            path,
            output,
            force,
        } => {
            let (target, path) = Target::resolve(dmg, pkg_path, component, path)?;
            extract(&target, path.as_deref(), &output, force, mode)
        }
    }
}

/// What a payload command reads: a package component inside a DMG, or a
/// payload file on its own.
enum Target {
    Pkg {
        dmg: PathBuf,
        pkg_path: String,
        component: String,
    },
    File(PathBuf),
}

impl Target {
    /// Sort the positionals out. A file whose magic is an Apple Archive's
    /// (`AA01`, `YAA1`, `AEA1`) or a `pbz?` container's stands alone, and
    /// its first positional after the file is the payload path. Anything
    /// else is a DMG, which needs PKG_PATH and COMPONENT first.
    fn resolve(
        input: PathBuf,
        pkg_path: Option<String>,
        component: Option<String>,
        rest: Option<String>,
    ) -> BoxResult<(Self, Option<String>)> {
        if is_standalone(&input)? {
            if component.is_some() || rest.is_some() {
                return Err(format!(
                    "{} is a standalone payload: it takes no PKG_PATH or COMPONENT, \
                     only a path within it",
                    input.display()
                )
                .into());
            }
            return Ok((Target::File(input), pkg_path));
        }
        let (Some(pkg_path), Some(component)) = (pkg_path, component) else {
            return Err(format!(
                "{} is not a standalone payload, so PKG_PATH and COMPONENT are required",
                input.display()
            )
            .into());
        };
        Ok((
            Target::Pkg {
                dmg: input,
                pkg_path,
                component,
            },
            rest,
        ))
    }

    /// The name shown in headers.
    fn label(&self) -> String {
        match self {
            Target::Pkg { component, .. } => component.clone(),
            Target::File(path) => path.file_name().map_or_else(
                || path.display().to_string(),
                |n| n.to_string_lossy().into(),
            ),
        }
    }

    fn open(&self, mode: dpp::ExtractMode) -> BoxResult<Payload> {
        match self {
            Target::Pkg {
                dmg,
                pkg_path,
                component,
            } => open_archive(dmg, pkg_path, component, mode),
            Target::File(path) => open_file(path),
        }
    }

    fn open_quiet(&self, mode: dpp::ExtractMode) -> BoxResult<Payload> {
        match self {
            Target::Pkg {
                dmg,
                pkg_path,
                component,
            } => {
                let mut pipeline = crate::pipeline::open_pipeline_quiet(dmg)?;
                let mut fs = pipeline.open_filesystem_with_mode(mode)?;
                Payload::open(&mut fs, pkg_path, component, mode)
            }
            Target::File(path) => open_file_quiet(path),
        }
    }
}

/// Whether `path` starts with an Apple Archive or `pbz?` magic.
fn is_standalone(path: &Path) -> BoxResult<bool> {
    let mut magic = [0u8; 4];
    let mut file = File::open(path)?;
    let mut got = 0;
    while got < 4 {
        match file.read(&mut magic[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got == 4
        && (matches!(&magic, b"AA01" | b"YAA1" | b"AEA1")
            || dpp::apple_aar::Codec::from_magic(magic).is_some()))
}

/// Normalize a CPIO path: strip leading "./" or "/" and represent root as "".
fn normalize_cpio(p: &str) -> String {
    let p = p.strip_prefix("./").unwrap_or(p);
    let p = p.strip_prefix('/').unwrap_or(p);
    if p == "." || p.is_empty() {
        String::new()
    } else {
        p.to_string()
    }
}

/// Turn a user-supplied path (like "/Library" or "Library") into the same form as normalize_cpio.
fn normalize_user_path(p: &str) -> String {
    let p = p.strip_prefix('/').unwrap_or(p);
    if p == "." || p.is_empty() {
        String::new()
    } else {
        p.trim_end_matches('/').to_string()
    }
}

/// Get the parent portion of a normalized path ("" for root-level entries).
fn parent_of(p: &str) -> &str {
    match p.rfind('/') {
        Some(i) => &p[..i],
        None => "",
    }
}

/// Get the file name portion of a normalized path.
fn basename_of(p: &str) -> &str {
    p.rsplit_once('/').map(|(_, name)| name).unwrap_or(p)
}

/// A payload decompressed into memory (`--in-memory`, under `--max-payload`,
/// or any standalone cpio file), into a temp file (the default), or an
/// Apple Archive, which streams.
enum Payload {
    Memory(pbzx::Archive),
    Stream(dpp::StreamedPayload),
    Aar(dpp::AppleArchive<BufReader<File>>),
}

impl Payload {
    fn open(
        fs: &mut dpp::FilesystemHandle,
        pkg_path: &str,
        component: &str,
        mode: dpp::ExtractMode,
    ) -> BoxResult<Self> {
        let mut pkg = fs.open_pkg_with_mode(pkg_path, mode)?;
        Ok(match mode {
            dpp::ExtractMode::InMemory => Payload::Memory(fs.open_payload(&mut pkg, component)?),
            dpp::ExtractMode::TempFile => {
                Payload::Stream(fs.open_payload_streaming(&mut pkg, component)?)
            }
        })
    }

    /// The decompressed size, where it is known without reading everything.
    fn decompressed_size(&self) -> Option<u64> {
        match self {
            Payload::Memory(a) => Some(a.decompressed_size() as u64),
            Payload::Stream(s) => Some(s.decompressed_size()),
            Payload::Aar(_) => None,
        }
    }

    fn list(&mut self) -> BoxResult<Vec<pbzx::FileEntry>> {
        Ok(match self {
            Payload::Memory(a) => a.list()?,
            Payload::Stream(s) => s.list()?,
            Payload::Aar(a) => a
                .list()?
                .iter()
                .map(dpp::apple_archive::file_entry)
                .collect(),
        })
    }

    fn extract_file(&mut self, path: &str) -> BoxResult<Vec<u8>> {
        Ok(match self {
            Payload::Memory(a) => a.extract_file(path)?,
            Payload::Stream(s) => s.extract_file(path)?,
            Payload::Aar(a) => a.extract_file(path)?,
        })
    }

    fn extract_path(&mut self, base: &str, dest: &Path, force: bool) -> BoxResult<Stats> {
        let cpio = |s: pbzx::ExtractStats| Stats {
            files: s.files,
            dirs: s.dirs,
            symlinks_skipped: s.symlinks_skipped,
            bytes: s.bytes,
            ..Stats::default()
        };
        if force && !matches!(self, Payload::Aar(_)) {
            return Err("--force applies to Apple Archives only".into());
        }
        Ok(match self {
            Payload::Memory(a) => cpio(a.extract_path(base, dest)?),
            Payload::Stream(s) => cpio(s.extract_path(base, dest)?),
            Payload::Aar(a) => {
                let options = dpp::ExtractOptions::default().overwrite(force);
                let s = a.extract_path_with(base, dest, options)?;
                Stats {
                    files: s.files,
                    dirs: s.dirs,
                    symlinks_skipped: s.symlinks_skipped,
                    bytes: s.bytes,
                    metadata_skipped: s.metadata_skipped,
                    special_skipped: s.special_skipped,
                }
            }
        })
    }
}

/// What an extraction did, from either payload kind.
#[derive(Default)]
struct Stats {
    files: u64,
    dirs: u64,
    symlinks_skipped: u64,
    bytes: u64,
    metadata_skipped: u64,
    special_skipped: u64,
}

fn open_archive(
    dmg_path: &Path,
    pkg_path: &str,
    component: &str,
    mode: dpp::ExtractMode,
) -> BoxResult<Payload> {
    let mut pipeline = open_pipeline(dmg_path)?;
    let mut fs = open_filesystem(&mut pipeline, mode)?;

    spinner_msg(&format!("Opening {pkg_path} and decompressing payload"));
    let t = Instant::now();
    let archive = Payload::open(&mut fs, pkg_path, component, mode)?;
    spinner_done(&format!(
        " ({} decompressed, {})",
        format_size(archive.decompressed_size().unwrap_or(0)),
        format_duration(t.elapsed()),
    ));

    Ok(archive)
}

fn open_file(path: &Path) -> BoxResult<Payload> {
    spinner_msg(&format!("Opening {}", path.display()));
    let t = Instant::now();
    let payload = open_file_quiet(path)?;
    let size = payload
        .decompressed_size()
        .map(|s| format!("{} decompressed, ", format_size(s)))
        .unwrap_or_default();
    spinner_done(&format!(" ({size}{})", format_duration(t.elapsed())));
    Ok(payload)
}

fn open_file_quiet(path: &Path) -> BoxResult<Payload> {
    Ok(
        match dpp::open_payload_file(path, &crate::pipeline::limits())? {
            dpp::Payload::Cpio(a) => Payload::Memory(a),
            dpp::Payload::AppleArchive(a) => Payload::Aar(a),
        },
    )
}

// ── info ────────────────────────────────────────────────────────────────

fn info(target: &Target, mode: dpp::ExtractMode) -> BoxResult<()> {
    let mut archive = target.open(mode)?;
    let entries = archive.list()?;

    header(&format!("Payload: {}", target.label()));

    if let Payload::Aar(a) = &archive {
        section("Apple Archive");
        let codec = a.codec();
        kv(
            "Container codec",
            codec.map_or("none (bare entry stream)", |c| c.name()),
        );
        if let Some(c) = codec {
            kv("Container magic", &String::from_utf8_lossy(&c.magic()));
        }
        if let Some(m) = a.magic() {
            kv("Entry magic", &String::from_utf8_lossy(&m.bytes()));
        }
    } else {
        section("CPIO Archive");
        kv(
            "Decompressed size",
            &format_size(archive.decompressed_size().unwrap_or(0)),
        );
    }

    let file_count = entries
        .iter()
        .filter(|e| !e.is_dir && !e.is_symlink)
        .count();
    let dir_count = entries.iter().filter(|e| e.is_dir).count();
    let symlink_count = entries.iter().filter(|e| e.is_symlink).count();
    let total_size: u64 = entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum();

    section("Contents");
    kv("Entries", &entries.len().to_string());
    kv_highlight("Files", &format_commas(file_count as u64));
    kv_highlight("Directories", &format_commas(dir_count as u64));
    if symlink_count > 0 {
        kv("Symlinks", &format_commas(symlink_count as u64));
    }
    kv("Total file size", &format_size(total_size));
    outln!();

    Ok(())
}

// ── ls ──────────────────────────────────────────────────────────────────

/// `ls -v`: each entry under `path` exactly as `aa list -v` prints it, and
/// nothing else on stdout, so the output diffs against `aa`'s.
fn ls_verbose(target: &Target, path: Option<&str>) -> BoxResult<()> {
    let Target::File(file) = target else {
        return Err("-v applies to Apple Archives only".into());
    };
    let dpp::Payload::AppleArchive(mut archive) =
        dpp::open_payload_file(file, &crate::pipeline::limits())?
    else {
        return Err("-v applies to Apple Archives only".into());
    };
    let base = normalize_user_path(path.unwrap_or("/"));
    let mut entries = archive.entries()?;
    while let Some(entry) = entries.next() {
        let entry = entry.map_err(dpp::DppError::from)?;
        let header = entry.header();
        if !base.is_empty() {
            let p = String::from_utf8_lossy(header.path().unwrap_or(b""));
            let p = normalize_user_path(&p);
            if p != base && !p.starts_with(&format!("{base}/")) {
                continue;
            }
        }
        outln!("{}", dpp::apple_aar::list_line(header));
    }
    Ok(())
}

fn ls(target: &Target, path: Option<&str>, mode: dpp::ExtractMode) -> BoxResult<()> {
    let dir_arg = path.unwrap_or("/");
    let dir = normalize_user_path(dir_arg);
    let component = target.label();

    let mut archive = target.open(mode)?;
    let entries = archive.list()?;

    // Collect direct children of `dir`
    let mut children: Vec<_> = entries
        .iter()
        .filter(|e| {
            let np = normalize_cpio(&e.path);
            if np.is_empty() {
                return false;
            }
            parent_of(&np) == dir
        })
        .collect();

    // Sort: dirs first, then by name
    children.sort_by(|a, b| {
        let a_dir = a.is_dir;
        let b_dir = b.is_dir;
        b_dir.cmp(&a_dir).then_with(|| {
            basename_of(&normalize_cpio(&a.path)).cmp(basename_of(&normalize_cpio(&b.path)))
        })
    });

    let (d, r) = (dim(), reset());
    let display_dir = if dir.is_empty() { "/" } else { dir_arg };
    header(&format!("Payload: {component} — {display_dir}"));
    outln!();
    outln!("  {d}{:<5} {:>12}  Name{r}", "Kind", "Size");
    outln!("  {d}{}{r}", "-".repeat(56));

    for entry in &children {
        let np = normalize_cpio(&entry.path);
        let name = basename_of(&np);
        let (color, icon) = entry_style(entry);
        let size_str = if entry.is_dir {
            "-".to_string()
        } else {
            format_size(entry.size)
        };
        let suffix = symlink_suffix(entry);
        outln!(
            "  {d}{icon}{r}   {:>12}  {color}{name}{r}{suffix}",
            size_str,
        );
    }

    outln!();
    let fc = children
        .iter()
        .filter(|e| !e.is_dir && !e.is_symlink)
        .count();
    let dc = children.iter().filter(|e| e.is_dir).count();
    outln!("  {d}{fc} file(s), {dc} directory(ies){r}");
    outln!();

    Ok(())
}

// ── tree ────────────────────────────────────────────────────────────────

fn tree(
    target: &Target,
    path: Option<&str>,
    max_depth: usize,
    mode: dpp::ExtractMode,
) -> BoxResult<()> {
    let base_arg = path.unwrap_or("/");
    let base = normalize_user_path(base_arg);
    let component = target.label();

    let mut archive = target.open(mode)?;
    let entries = archive.list()?;

    // Build parent → children map
    let mut children_map: BTreeMap<String, Vec<&pbzx::FileEntry>> = BTreeMap::new();
    for entry in &entries {
        let np = normalize_cpio(&entry.path);
        if np.is_empty() {
            continue;
        }
        let parent = parent_of(&np).to_string();
        children_map.entry(parent).or_default().push(entry);
    }

    // Sort children in each bucket: dirs first, then by name
    for bucket in children_map.values_mut() {
        bucket.sort_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                basename_of(&normalize_cpio(&a.path)).cmp(basename_of(&normalize_cpio(&b.path)))
            })
        });
    }

    let display_base = if base.is_empty() { "/" } else { base_arg };
    header(&format!("Tree: {component} — {display_base}"));
    outln!();

    print_tree(&children_map, &base, "", 0, max_depth)?;
    outln!();

    Ok(())
}

fn print_tree(
    children_map: &BTreeMap<String, Vec<&pbzx::FileEntry>>,
    dir: &str,
    prefix: &str,
    depth: usize,
    max_depth: usize,
) -> std::io::Result<()> {
    let (d, r, b) = (dim(), reset(), bold());

    if depth > max_depth {
        outln!("  {prefix}{d}{TEE} ...{r}");
        return Ok(());
    }

    let entries = match children_map.get(dir) {
        Some(v) => v,
        None => return Ok(()),
    };

    for (i, entry) in entries.iter().enumerate() {
        let np = normalize_cpio(&entry.path);
        let name = basename_of(&np);
        let is_last = i == entries.len() - 1;
        let connector = if is_last { ELBOW } else { TEE };
        let child_prefix = if is_last {
            format!("{prefix}    ")
        } else {
            format!("{prefix}{PIPE}   ")
        };

        let (color, _) = entry_style(entry);
        let size_str = if !entry.is_dir {
            format!("  {d}{}{r}", format_size(entry.size))
        } else {
            String::new()
        };
        let suffix = symlink_suffix(entry);

        outln!("  {prefix}{d}{connector}{r} {color}{b}{name}{r}{suffix}{size_str}",);

        if entry.is_dir {
            print_tree(children_map, &np, &child_prefix, depth + 1, max_depth)?;
        }
    }
    Ok(())
}

// ── find ────────────────────────────────────────────────────────────────

fn find(target: &Target, args: FindArgs, mode: dpp::ExtractMode) -> BoxResult<()> {
    let name_pattern = args.name;
    let type_filter: Option<&str> = match args.file_type {
        None => None,
        Some('f') => Some("f"),
        Some('d') => Some("d"),
        Some('l') => Some("l"),
        Some(other) => return Err(format!("unknown type '{other}' (use f, d, or l)").into()),
    };

    let mut archive = target.open(mode)?;
    let entries = archive.list()?;

    let matches: Vec<_> = entries
        .iter()
        .filter(|e| {
            let np = normalize_cpio(&e.path);
            if np.is_empty() {
                return false;
            }

            if let Some(tf) = type_filter {
                match tf {
                    "f" if e.is_dir || e.is_symlink => return false,
                    "d" if !e.is_dir => return false,
                    "l" if !e.is_symlink => return false,
                    _ => {}
                }
            }

            if let Some(ref pattern) = name_pattern
                && !glob_match(pattern, basename_of(&np))
            {
                return false;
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
            let np = normalize_cpio(&entry.path);
            let (color, icon) = entry_style(entry);
            let size_str = if !entry.is_dir {
                format!("  {d}{}{r}", format_size(entry.size))
            } else {
                String::new()
            };
            outln!("  {d}{icon}{r} {color}/{np}{r}{size_str}",);
        }
        outln!();
        outln!("  {d}{} match(es){r}", matches.len());
    }
    outln!();

    Ok(())
}

// ── cat ─────────────────────────────────────────────────────────────────

fn cat(target: &Target, file_path: &str, mode: dpp::ExtractMode) -> BoxResult<()> {
    let mut archive = target.open_quiet(mode)?;

    let data = if let Payload::Aar(a) = &mut archive {
        // One lookup: a digest mismatch must not be retried into "not found".
        // The whole file is verified before any of it is printed.
        a.extract_file(file_path)?
    } else {
        // Normalize the requested path to match CPIO conventions
        let normalized = normalize_user_path(file_path);
        // Try both with and without "./" prefix
        archive
            .extract_file(&normalized)
            .or_else(|_| archive.extract_file(&format!("./{normalized}")))
            .or_else(|_| archive.extract_file(file_path))?
    };

    let mut stdout = io::stdout().lock();
    stdout.write_all(&data)?;

    Ok(())
}

// ── extract ─────────────────────────────────────────────────────────────

fn extract(
    target: &Target,
    filter_path: Option<&str>,
    output: &Path,
    force: bool,
    mode: dpp::ExtractMode,
) -> BoxResult<()> {
    let mut archive = target.open(mode)?;
    let component = target.label();

    let display_path = filter_path.unwrap_or("/");
    header(&format!("Extract Payload: {component}:{display_path}"));

    let base = filter_path.unwrap_or("/");

    spinner_msg("Extracting files");
    let t = Instant::now();
    let stats = archive.extract_path(base, output, force)?;
    spinner_done(&format!(" ({})", format_duration(t.elapsed())));

    let skipped = stats.metadata_skipped + stats.special_skipped;
    if skipped > 0 {
        warn_msg(&format!(
            "{skipped} metadata or special entr(ies) skipped during extraction"
        ));
    }

    if stats.symlinks_skipped > 0 {
        warn_msg(&format!(
            "{} symlink(s) skipped during extraction",
            stats.symlinks_skipped
        ));
    }

    let (d, r) = (dim(), reset());
    outln!();
    section("Extraction Summary");
    kv("Output", &output.display().to_string());
    kv("Directories", &format_commas(stats.dirs));
    kv_highlight("Files", &format_commas(stats.files));
    if stats.symlinks_skipped > 0 {
        kv("Symlinks skipped", &format_commas(stats.symlinks_skipped));
    }
    if stats.metadata_skipped > 0 {
        kv("Metadata skipped", &format_commas(stats.metadata_skipped));
    }
    if stats.special_skipped > 0 {
        kv("Special skipped", &format_commas(stats.special_skipped));
    }
    kv(
        "Total size",
        &format!(
            "{} {d}({} bytes){r}",
            format_size(stats.bytes),
            format_commas(stats.bytes)
        ),
    );
    outln!();

    Ok(())
}

// ── helpers ─────────────────────────────────────────────────────────────

fn entry_style(entry: &pbzx::FileEntry) -> (&str, &str) {
    if entry.is_dir {
        (blue(), "dir")
    } else if entry.is_symlink {
        (cyan(), "lnk")
    } else {
        (white(), "   ")
    }
}

fn symlink_suffix(entry: &pbzx::FileEntry) -> String {
    if let Some(ref target) = entry.link_target {
        let d = dim();
        let r = reset();
        format!(" {d}-> {target}{r}")
    } else {
        String::new()
    }
}
