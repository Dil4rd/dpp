//! `fs cat` and `fs extract` on LZBITMAP files, through the built binary.
//!
//! Wraps the iOS 16.5 app cryptex, a raw APFS container, in a UDIF DMG as the
//! tool opens only UDIF. `#[ignore]`d: the image is gitignored. Run with
//! `cargo test -p dpp-tool -- --ignored`.

use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Command;

const IOS_CRYPTEX: &str = "../tests/cryptex-ios16.5-appos.dmg";
/// A type-14 (LZBITMAP, resource fork) file on that image.
const LZBITMAP_FILE: &str = "/usr/libexec/com.apple.Safari.History";
const SUBTREE: &str = "/usr/libexec";

/// A directory in the temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("dpp-tool-cli-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wrap_in_dmg(raw: &str, dest: &Path) {
    let raw = std::fs::read(raw).unwrap();
    let mut writer = udif::DmgWriter::new(File::create(dest).unwrap())
        .compression(udif::CompressionMethod::Raw)
        .skip_checksums(true);
    writer.add_partition("Apple_APFS", &raw).unwrap();
    writer.finish().unwrap();
}

fn dpp_tool(args: &[&str]) -> Vec<u8> {
    let out = Command::new(env!("CARGO_BIN_EXE_dpp-tool"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "dpp-tool {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
#[ignore]
fn fs_cat_and_extract_lzbitmap_files() {
    let mut vol = {
        let mut reader = BufReader::new(File::open(IOS_CRYPTEX).unwrap());
        let index = apfs::ApfsVolume::volumes(&mut reader).unwrap()[0].index;
        apfs::ApfsVolume::open_volume(reader, index).unwrap()
    };
    let compression = vol.stat(LZBITMAP_FILE).unwrap().compression.unwrap();
    assert_eq!(compression.compression_type, 14);

    let tmp = TempDir::new();
    let dmg = tmp.0.join("cryptex.dmg");
    wrap_in_dmg(IOS_CRYPTEX, &dmg);
    let dmg = dmg.to_str().unwrap();

    let expected = vol.read_file(LZBITMAP_FILE).unwrap();
    assert!(dpp_tool(&["fs", "cat", dmg, LZBITMAP_FILE]) == expected);

    let out = tmp.0.join("out");
    let out_str = out.to_str().unwrap();
    dpp_tool(&["fs", "extract", dmg, SUBTREE, "-o", out_str]);
    let (mut files, mut lzbitmap) = (0, 0);
    for entry in vol.walk().unwrap() {
        let Some(rest) = entry
            .path
            .strip_prefix(SUBTREE)
            .and_then(|r| r.strip_prefix('/'))
        else {
            continue;
        };
        if entry.entry.kind != apfs::EntryKind::File {
            continue;
        }
        let extracted = std::fs::read(out.join(rest)).unwrap_or_else(|e| panic!("{rest}: {e}"));
        assert!(
            extracted == vol.read_file(&entry.path).unwrap(),
            "{}",
            entry.path
        );
        files += 1;
        if vol
            .stat(&entry.path)
            .unwrap()
            .compression
            .is_some_and(|h| matches!(h.compression_type, 13 | 14))
        {
            lzbitmap += 1;
        }
    }
    eprintln!("{SUBTREE}: {files} files extracted, {lzbitmap} LZBITMAP");
    assert_eq!((files, lzbitmap), (7, 7));
}

// ── Standalone Apple Archives ───────────────────────────────────────────

const AA: &str = "../tests/apple-archive";
const AARS: [&str; 7] = ["default", "raw", "lzma", "lzfse", "lzbitmap", "zlib", "lz4"];

fn named_tempdir(tag: &str) -> TempDir {
    let path = std::env::temp_dir().join(format!("dpp-tool-cli-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    TempDir(path)
}

fn dpp_tool_fails(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_dpp-tool"))
        .args(args)
        .output()
        .unwrap();
    assert!(!out.status.success(), "dpp-tool {args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
#[ignore]
fn payload_ls_v_is_aa_list_v() {
    let mut cases: Vec<(String, String)> = AARS
        .iter()
        .map(|n| (format!("{AA}/{n}.aar"), format!("{AA}/list/{n}.txt")))
        .collect();
    for chunk in ["payload.005", "payload.005.ecc"] {
        cases.push((
            format!("{AA}/ota/{chunk}"),
            format!("{AA}/ota/{chunk}.list.txt"),
        ));
    }
    for (archive, oracle) in &cases {
        let got = dpp_tool(&["payload", "ls", "-v", archive]);
        let want = std::fs::read(oracle).unwrap();
        assert!(got == want, "{archive}: differs from {oracle}");
    }
}

#[test]
#[ignore]
fn payload_extract_reproduces_src() {
    let sums = std::fs::read_to_string(format!("{AA}/src.sha256")).unwrap();
    let files: Vec<&str> = sums
        .lines()
        .map(|l| l.split_once("  ").unwrap().1.trim_start_matches("./"))
        .collect();
    for name in AARS {
        let tmp = named_tempdir(name);
        let out = tmp.0.join("out");
        let out = out.to_str().unwrap();
        let archive = format!("{AA}/{name}.aar");
        let summary = String::from_utf8(dpp_tool(&[
            "--no-color",
            "payload",
            "extract",
            &archive,
            "-o",
            out,
        ]))
        .unwrap();
        assert!(summary.contains("Symlinks skipped         2"), "{summary}");
        for f in &files {
            let got = std::fs::read(Path::new(out).join(f)).unwrap();
            let want = std::fs::read(format!("{AA}/src/{f}")).unwrap();
            assert!(got == want, "{name}: {f}");
        }
        for link in ["link-to-hello", "dangling-link"] {
            assert!(std::fs::symlink_metadata(Path::new(out).join(link)).is_err());
        }
        // A second extraction refuses to overwrite; --force replaces.
        let err = dpp_tool_fails(&["payload", "extract", &archive, "-o", out]);
        assert!(err.contains("already exists"), "{err}");
        dpp_tool(&["payload", "extract", &archive, "-o", out, "--force"]);
    }
}

#[test]
#[ignore]
fn payload_info_and_cat_on_an_ota_chunk() {
    let chunk = format!("{AA}/ota/payload.005");
    let info = String::from_utf8(dpp_tool(&["--no-color", "payload", "info", &chunk])).unwrap();
    assert!(info.contains("Container codec          lzma"), "{info}");
    assert!(info.contains("Container magic          pbzx"), "{info}");
    assert!(info.contains("Entry magic              YAA1"), "{info}");
    assert!(info.contains("Entries                  3844"), "{info}");
    let plist = dpp_tool(&[
        "payload",
        "cat",
        &chunk,
        "System/Library/UserEventPlugins/ADEventListenerPlugin.plugin/Info.plist",
    ]);
    assert_eq!(plist.len(), 958);
}

#[test]
#[ignore]
fn payload_aea_is_unsupported() {
    for name in ["key", "pw"] {
        let err = dpp_tool_fails(&["payload", "ls", "-v", &format!("{AA}/aea/{name}.aea")]);
        assert!(err.contains("unsupported"), "{err}");
    }
}
