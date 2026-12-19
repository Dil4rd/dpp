//! dpp-tool — Fancy CLI for the full Apple DMG pipeline
//!
//! A cross-platform tool to explore DMG disk images end-to-end:
//! DMG → HFS+/APFS → PKG → PBZX → files

/// `println!` that returns write errors instead of panicking, so a closed
/// output pipe (`dpp-tool ... | head`) ends the command through `main`'s
/// broken-pipe check rather than a panic. Needs an enclosing function that
/// returns a `Result` whose error converts from `std::io::Error`.
macro_rules! outln {
    () => {{
        use std::io::Write as _;
        writeln!(std::io::stdout())?;
    }};
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        writeln!(std::io::stdout(), $($arg)*)?;
    }};
}

/// `println!` for the formatting helpers in `style`, which return nothing: a
/// write error is dropped rather than panicking. The next [`outln!`] in the
/// calling command reports it, so the command still stops.
macro_rules! outln_lossy {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

mod cmd_apfs;
mod cmd_bench;
mod cmd_dmg;
mod cmd_fs;
mod cmd_hfs;
mod cmd_info;
mod cmd_payload;
mod cmd_pkg;
mod extract;
mod pipeline;
mod style;

use std::io;
use std::path::PathBuf;
use std::process;

use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::{Shell, generate};

// ── Top-level CLI ────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "dpp-tool",
    about = "Apple DMG pipeline explorer — navigate DMG → HFS+/APFS → PKG → PBZX → files",
    version,
    after_help = "\
EXAMPLES:
    dpp-tool info Kernel_Debug_Kit.dmg
    dpp-tool --in-memory fs info small.dmg
    dpp-tool dmg ls Kernel_Debug_Kit.dmg
    dpp-tool fs tree Kernel_Debug_Kit.dmg /Library
    dpp-tool fs find Kernel_Debug_Kit.dmg -n \"*.kext\" -t d
    dpp-tool pkg ls Kernel_Debug_Kit.dmg /KernelDebugKit.pkg
    dpp-tool payload ls Kernel_Debug_Kit.dmg /path.pkg com.apple.pkg.KDK /
    dpp-tool payload ls -v archive.aar
    dpp-tool --in-memory --max-payload 6GiB payload ls Kernel_Debug_Kit.dmg /path.pkg com.apple.pkg.KDK

LIMITS:
    Reads are bounded so a crafted image cannot exhaust memory: 4 GiB for a
    partition or file held in memory, 2 GiB for a payload decompressed in
    memory. Without --in-memory, partitions, packages and payloads stream
    through temp files and only the in-memory file limit applies."
)]
struct Cli {
    /// Extract partitions, packages and payloads via temp files (default, low memory)
    #[arg(long, global = true, conflicts_with = "in_memory")]
    temp_file: bool,

    /// Buffer partitions, packages and payloads in memory (faster for small DMGs)
    #[arg(long, global = true)]
    in_memory: bool,

    /// Largest partition or file held in memory: bytes, or KiB/MiB/GiB/TiB, or `none` [default: 4GiB]
    #[arg(long, global = true, value_name = "SIZE", value_parser = SizeLimit::parse)]
    max_in_memory: Option<SizeLimit>,

    /// Largest payload decompressed in memory (with --in-memory), or `none` [default: 2GiB]
    #[arg(long, global = true, value_name = "SIZE", value_parser = SizeLimit::parse)]
    max_payload: Option<SizeLimit>,

    /// Do not verify sealed APFS volumes against their seal. Output is UNVERIFIED:
    /// for damaged or tampered evidence, or raw resource forks
    #[arg(long, global = true)]
    no_verify_seal: bool,

    /// Disable colored output
    #[arg(long, global = true)]
    no_color: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Full pipeline overview
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
    },

    /// Benchmark pipeline stages
    #[command(alias = "benchmark")]
    Bench {
        /// Path to the DMG file
        dmg: PathBuf,
    },

    /// DMG (UDIF) container commands
    Dmg {
        #[command(subcommand)]
        command: DmgCommand,
    },

    /// Filesystem commands (auto-detect HFS+/APFS)
    Fs {
        #[command(subcommand)]
        command: FsCommand,
    },

    /// HFS+ filesystem commands
    Hfs {
        #[command(subcommand)]
        command: HfsCommand,
    },

    /// APFS filesystem commands
    Apfs {
        #[command(subcommand)]
        command: ApfsCommand,
    },

    /// PKG (XAR) archive commands
    Pkg {
        #[command(subcommand)]
        command: PkgCommand,
    },

    /// Payload commands: package components (cpio) and standalone Apple Archives
    Payload {
        #[command(subcommand)]
        command: PayloadCommand,
    },

    /// Generate shell completions
    #[command(hide = true)]
    Completions {
        /// Shell to generate completions for
        shell: Shell,
    },
}

// ── DMG subcommands ──────────────────────────────────────────────────────

#[derive(Subcommand)]
enum DmgCommand {
    /// Format & compression stats
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
    },
    /// List partitions
    Ls {
        /// Path to the DMG file
        dmg: PathBuf,
    },
    /// Raw partition data to stdout
    Cat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Partition ID (default: main partition)
        partition_id: Option<i32>,
    },
}

// ── Filesystem subcommands (fs, hfs, apfs share a shape) ────────────────

#[derive(Args)]
struct FindArgs {
    /// Glob pattern to match file names
    #[arg(short, long)]
    name: Option<String>,

    /// Filter by type: f (file), d (directory), l (symlink)
    #[arg(short = 't', long = "type")]
    file_type: Option<char>,
}

#[derive(Subcommand)]
enum FsCommand {
    /// Volume info (auto-detect HFS+/APFS)
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
    },
    /// List directory contents
    Ls {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to list
        path: String,
    },
    /// Browse filesystem tree
    Tree {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Root path for tree (default: /)
        path: Option<String>,
        /// Maximum tree depth
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
    },
    /// Extract file to stdout
    Cat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract
        path: String,
    },
    /// File metadata
    Stat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to stat
        path: String,
    },
    /// Extended attributes: list them, or dump one to stdout
    Xattr {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path
        path: String,
        /// Attribute name; omit to list every attribute on the file
        name: Option<String>,
    },
    /// Find files (default: *.pkg)
    Find {
        /// Path to the DMG file
        dmg: PathBuf,
        #[command(flatten)]
        args: FindArgs,
    },
    /// Extract files to a local directory
    Extract {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract (default: /)
        path: Option<String>,
        /// Output directory
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Replace files already in the output directory. Entries of the
        /// image that map to the same host name still fail
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum HfsCommand {
    /// HFS+ volume header
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
    },
    /// List directory contents
    Ls {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to list
        path: String,
    },
    /// Browse filesystem tree
    Tree {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Root path for tree (default: /)
        path: Option<String>,
        /// Maximum tree depth
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
    },
    /// Extract file to stdout
    Cat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract
        path: String,
    },
    /// File metadata (CNID, perms, dates, forks)
    Stat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to stat
        path: String,
    },
    /// Find files (default: *.pkg)
    Find {
        /// Path to the DMG file
        dmg: PathBuf,
        #[command(flatten)]
        args: FindArgs,
    },
    /// Extract files to a local directory
    Extract {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract (default: /)
        path: Option<String>,
        /// Output directory
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Replace files already in the output directory. Entries of the
        /// image that map to the same host name still fail
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum ApfsCommand {
    /// APFS volume info
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
    },
    /// List directory contents
    Ls {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to list
        path: String,
    },
    /// Browse filesystem tree
    Tree {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Root path for tree (default: /)
        path: Option<String>,
        /// Maximum tree depth
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
    },
    /// Extract file to stdout
    Cat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract
        path: String,
    },
    /// File metadata (OID, perms, dates)
    Stat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to stat
        path: String,
    },
    /// Find files (default: *.pkg)
    Find {
        /// Path to the DMG file
        dmg: PathBuf,
        #[command(flatten)]
        args: FindArgs,
    },
    /// Extract files to a local directory
    Extract {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to extract (default: /)
        path: Option<String>,
        /// Output directory
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Replace files already in the output directory. Entries of the
        /// image that map to the same host name still fail
        #[arg(long)]
        force: bool,
    },
}

// ── PKG subcommands ──────────────────────────────────────────────────────

#[derive(Subcommand)]
enum PkgCommand {
    /// Package stats
    Info {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to the .pkg file
        pkg_path: String,
    },
    /// List XAR contents
    Ls {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to the .pkg file
        pkg_path: String,
    },
    /// Find entries (default: *.pkg components)
    Find {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to the .pkg file
        pkg_path: String,
        #[command(flatten)]
        args: FindArgs,
    },
    /// XAR entry to stdout
    Cat {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to the .pkg file
        pkg_path: String,
        /// File within the XAR to extract
        file: String,
    },
    /// Extract XAR archive contents to a local directory
    Extract {
        /// Path to the DMG file
        dmg: PathBuf,
        /// Filesystem path to the .pkg file
        pkg_path: String,
        /// Path within the archive to extract (default: all)
        path: Option<String>,
        /// Output directory
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
    },
}

// ── Payload subcommands ──────────────────────────────────────────────────

/// Every payload subcommand takes either a DMG with a package and component,
/// or a standalone payload file (an Apple Archive, an OTA `payloadv2` chunk,
/// or a `pbz?` file), recognised by its magic. A standalone file takes no
/// PKG_PATH or COMPONENT, so the next positional is the payload path.
#[derive(Subcommand)]
enum PayloadCommand {
    /// Payload stats (codec, magic and entry count for an Apple Archive)
    Info {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
    },
    /// List payload files
    Ls {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
        /// Path within the payload (default: /)
        path: Option<String>,
        /// Apple Archive only: every entry under the path, printed exactly
        /// as `aa list -v` prints it
        #[arg(short, long)]
        verbose: bool,
    },
    /// Browse payload tree
    Tree {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
        /// Root path for tree (default: /)
        path: Option<String>,
        /// Maximum tree depth
        #[arg(short, long, default_value_t = 3)]
        depth: usize,
    },
    /// Find payload files
    Find {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
        #[command(flatten)]
        args: FindArgs,
    },
    /// Extract payload file to stdout
    Cat {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
        /// File within the payload to extract
        file: Option<String>,
    },
    /// Extract payload contents to a local directory
    Extract {
        /// DMG, or a standalone payload file (.aar, OTA chunk, pbz?)
        #[arg(value_name = "DMG|FILE")]
        dmg: PathBuf,
        /// Filesystem path to the .pkg file (DMG only)
        pkg_path: Option<String>,
        /// Component identifier (DMG only)
        component: Option<String>,
        /// Path within the payload to extract (default: all)
        path: Option<String>,
        /// Output directory
        #[arg(short, long, default_value = ".")]
        output: PathBuf,
        /// Apple Archive only: replace files already in the output
        /// directory. Entries that map to the same host name still fail
        #[arg(long)]
        force: bool,
    },
}

// ── main ─────────────────────────────────────────────────────────────────

/// A parsed `--max-in-memory` / `--max-payload` value; `None` is no limit.
#[derive(Clone, Copy)]
struct SizeLimit(Option<u64>);

impl SizeLimit {
    fn parse(s: &str) -> Result<Self, String> {
        pipeline::parse_size_limit(s).map(SizeLimit)
    }
}

/// Whether `e`, or anything in its source chain, is a broken pipe: the reader
/// of our output went away (`dpp-tool ... | head`), which is not a failure.
fn is_broken_pipe(e: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if err
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
        {
            return true;
        }
        cur = err.source();
    }
    false
}

fn main() {
    let cli = Cli::parse();

    // Initialize color support
    style::init_color(cli.no_color);

    let mut limits = dpp::Limits::default();
    if let Some(SizeLimit(max)) = cli.max_in_memory {
        limits = limits.with_in_memory(max);
    }
    if let Some(SizeLimit(max)) = cli.max_payload {
        limits = limits.with_payload(max);
    }
    pipeline::set_limits(limits);
    pipeline::set_verify_seal(!cli.no_verify_seal);

    let mode = if cli.in_memory {
        dpp::ExtractMode::InMemory
    } else {
        dpp::ExtractMode::default()
    };

    let result = match cli.command {
        Command::Info { dmg } => cmd_info::run(&dmg, mode),
        Command::Bench { dmg } => cmd_bench::run(&dmg, mode),
        Command::Dmg { command } => cmd_dmg::run(command, mode),
        Command::Fs { command } => cmd_fs::run(command, mode),
        Command::Hfs { command } => cmd_hfs::run(command, mode),
        Command::Apfs { command } => cmd_apfs::run(command, mode),
        Command::Pkg { command } => cmd_pkg::run(command, mode),
        Command::Payload { command } => cmd_payload::run(command, mode),
        Command::Completions { shell } => {
            let mut cmd = Cli::command();
            generate(shell, &mut cmd, "dpp-tool", &mut io::stdout());
            Ok(())
        }
    };

    if let Err(e) = result {
        if is_broken_pipe(e.as_ref()) {
            return;
        }
        eprintln!("{}error:{} {e}", style::red(), style::reset());
        if let Some((size, _, is_payload)) = pipeline::limit_of(e.as_ref()) {
            // Round up to whole GiB for the suggestion.
            let suggest = size.div_ceil(1 << 30).max(1);
            let (flag, stream) = if is_payload {
                ("--max-payload", "drop --in-memory to stream the payload")
            } else {
                (
                    "--max-in-memory",
                    "drop --in-memory to stream through temp files",
                )
            };
            eprintln!(
                "{}hint:{} {stream}, or pass {flag} {suggest}GiB (or {flag} none for trusted input)",
                style::yellow(),
                style::reset()
            );
        }
        process::exit(1);
    }
}
