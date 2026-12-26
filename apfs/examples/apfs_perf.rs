//! Reproducible APFS read benchmark and golden-output generator.
//!
//! ```text
//! cargo run --release -p apfs --example apfs_perf -- golden IMAGE > golden.txt
//! cargo run --release -p apfs --example apfs_perf -- select IMAGE > sel.txt
//! cargo run --release -p apfs --example apfs_perf -- run IMAGE sel.txt WORKLOAD RUNS
//! ```
//!
//! `IMAGE` is a raw APFS container. `golden` prints the full walk with sizes
//! and the SHA-256 of every file (or its read error), for diffing before and
//! after a change. `select` picks the inputs of the `list` and `stat`
//! workloads once, so every build measures the same paths: 20 directories
//! spread across the catalog by OID, the last five being the newest (they sort
//! at the end of the catalog), and 200 files sampled evenly from the walk; it
//! also lists every file, for `read`.
//!
//! `WORKLOAD` is `walk`, `list`, `stat` or `read`. Each run opens the volume
//! afresh, so nothing cached by one run helps the next; the open itself is not
//! timed. Prints the median, minimum and maximum wall time. Built with
//! `RUSTFLAGS="--cfg apfs_stats"` it also prints the B-tree node blocks read
//! and hashed per run (a separate target dir keeps the timing build clean).
//! `APFS_PERF_CACHE=<bytes>` overrides the node cache bound; 0 turns it off.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::time::{Duration, Instant};

use apfs::{ApfsVolume, EntryKind};
use sha2::{Digest, Sha256};

type Volume = ApfsVolume<BufReader<File>>;

fn open(image: &str) -> Volume {
    let file = File::open(image).unwrap_or_else(|e| panic!("open {image}: {e}"));
    let mut vol =
        ApfsVolume::open(BufReader::new(file)).unwrap_or_else(|e| panic!("mount {image}: {e}"));
    if let Ok(bytes) = std::env::var("APFS_PERF_CACHE") {
        vol.set_node_cache_limit(bytes.parse().expect("APFS_PERF_CACHE is a byte count"));
    }
    vol
}

fn kind(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::File => "f",
        EntryKind::Directory => "d",
        EntryKind::Symlink => "l",
    }
}

fn golden(image: &str) {
    let mut vol = open(image);
    let mut entries: Vec<(String, apfs::WalkEntry)> = vol
        .walk()
        .expect("walk")
        .into_iter()
        .map(|e| (e.path_str().expect("UTF-8 path"), e))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let out = std::io::stdout();
    let mut out = out.lock();
    for (path, e) in &entries {
        let hash = if e.entry.kind == EntryKind::File {
            let mut hasher = HashWriter(Sha256::new());
            match vol.read_file_to(path, &mut hasher) {
                Ok(n) => format!("{n} {}", hex(&hasher.0.finalize())),
                Err(err) => format!("ERR {err}"),
            }
        } else {
            String::new()
        };
        writeln!(
            out,
            "{} {path} oid={} size={} {}",
            kind(e.entry.kind),
            e.entry.oid,
            e.entry.size,
            hash
        )
        .unwrap();
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every `len / n`-th item, `n` at most.
fn spread<T: Clone>(items: &[T], n: usize) -> Vec<T> {
    if items.len() <= n {
        return items.to_vec();
    }
    (0..n).map(|i| items[i * items.len() / n].clone()).collect()
}

fn select(image: &str) {
    let mut vol = open(image);
    let entries = vol.walk().expect("walk");
    let mut dirs: Vec<(u64, String)> = entries
        .iter()
        .filter(|e| e.entry.kind == EntryKind::Directory)
        .map(|e| (e.entry.oid, e.path_str().expect("UTF-8 path")))
        .collect();
    dirs.sort();
    let mut files: Vec<String> = entries
        .iter()
        .filter(|e| e.entry.kind == EntryKind::File)
        .map(|e| e.path_str().expect("UTF-8 path"))
        .collect();
    files.sort();

    // 15 spread across the OID range, plus the 5 newest: the latest-created
    // directories, whose records sort at the end of the catalog.
    let late = dirs.len().saturating_sub(5);
    let mut picked = spread(&dirs[..late], 15);
    picked.extend_from_slice(&dirs[late..]);
    let out = std::io::stdout();
    let mut out = out.lock();
    for (_, path) in &picked {
        writeln!(out, "D {path}").unwrap();
    }
    for path in spread(&files, 200) {
        writeln!(out, "S {path}").unwrap();
    }
    for path in &files {
        writeln!(out, "F {path}").unwrap();
    }
}

struct Selection {
    dirs: Vec<String>,
    stats: Vec<String>,
    files: Vec<String>,
}

fn load(path: &str) -> Selection {
    let mut sel = Selection {
        dirs: Vec::new(),
        stats: Vec::new(),
        files: Vec::new(),
    };
    let file = File::open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    for line in BufReader::new(file).lines() {
        let line = line.unwrap();
        let (tag, rest) = line.split_at(2);
        match tag {
            "D " => sel.dirs.push(rest.to_string()),
            "S " => sel.stats.push(rest.to_string()),
            "F " => sel.files.push(rest.to_string()),
            _ => panic!("bad selection line {line:?}"),
        }
    }
    sel
}

/// One run of `workload` on a freshly opened volume; returns a checksum of
/// what it saw so the work cannot be optimised away, and the error count.
fn run_once(vol: &mut Volume, sel: &Selection, workload: &str) -> (u64, u64) {
    let mut seen = 0u64;
    let mut errors = 0u64;
    match workload {
        "walk" => seen = vol.walk().expect("walk").len() as u64,
        "list" => {
            for dir in &sel.dirs {
                seen += vol.list_directory(dir).expect("list").len() as u64;
            }
        }
        "stat" => {
            for path in &sel.stats {
                seen += vol.stat(path).expect("stat").size;
            }
        }
        "read" => {
            for path in &sel.files {
                match vol.read_file_to(path, &mut std::io::sink()) {
                    Ok(n) => seen += n,
                    Err(_) => errors += 1,
                }
            }
        }
        other => panic!("unknown workload {other}"),
    }
    (seen, errors)
}

#[cfg(apfs_stats)]
fn counters() -> Option<(u64, u64)> {
    Some((apfs::stats::node_reads(), apfs::stats::node_hashes()))
}

#[cfg(not(apfs_stats))]
fn counters() -> Option<(u64, u64)> {
    None
}

#[cfg(apfs_stats)]
fn reset_counters() {
    apfs::stats::reset();
}

#[cfg(not(apfs_stats))]
fn reset_counters() {}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn run(image: &str, selection: &str, workload: &str, runs: usize) {
    let sel = load(selection);
    let mut times = Vec::with_capacity(runs);
    let mut last = None;
    for _ in 0..runs {
        let mut vol = open(image);
        reset_counters();
        let start = Instant::now();
        let result = run_once(&mut vol, &sel, workload);
        times.push(start.elapsed());
        let now = (result, counters());
        if let Some(prev) = last {
            assert_eq!(prev, now, "runs disagree");
        }
        last = Some(now);
    }
    times.sort();
    let ((seen, errors), counts) = last.expect("at least one run");
    let counts = counts.map_or_else(String::new, |(reads, hashes)| {
        format!(" node_reads={reads} node_hashes={hashes}")
    });
    println!(
        "{workload} runs={runs} median_ms={:.1} min_ms={:.1} max_ms={:.1} seen={seen} errors={errors}{counts}",
        ms(times[times.len() / 2]),
        ms(times[0]),
        ms(times[times.len() - 1]),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["golden", image] => golden(image),
        ["select", image] => select(image),
        ["run", image, selection, workload, runs] => {
            run(image, selection, workload, runs.parse().expect("RUNS"))
        }
        _ => {
            eprintln!(
                "usage: apfs_perf golden IMAGE | select IMAGE | run IMAGE SELECTION WORKLOAD RUNS"
            );
            std::process::exit(2);
        }
    }
}
