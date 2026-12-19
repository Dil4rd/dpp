//! Apple's own archives, against `aa list -v` as the oracle.
//!
//! `tests/apple-archive/` is gitignored (see its README), so these are
//! `#[ignore]`d: `cargo test -p apple-aar -- --ignored`.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use apple_aar::{Error, FieldValue, list_line, open_path};
use sha2::Digest;

fn dir() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/apple-archive");
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("skipping: {} not present", dir.display());
        None
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Render every entry and compare with the oracle line for line. Returns the
/// sha256 of each entry's data by path, every digest having been verified.
fn check_listing(archive: &Path, oracle: &Path) -> HashMap<String, String> {
    let want = fs::read_to_string(oracle).unwrap();
    let want: Vec<&str> = want.lines().collect();
    let mut entries = open_path(archive).unwrap();
    let mut got = 0;
    let mut data = HashMap::new();
    while let Some(entry) = entries.next() {
        let mut entry = entry.unwrap();
        let line = list_line(entry.header());
        assert_eq!(
            Some(&line.as_str()),
            want.get(got),
            "{} entry {got}",
            archive.display()
        );
        got += 1;
        if entry.header().data_size().is_some() {
            let path = String::from_utf8(entry.header().path().unwrap().to_vec()).unwrap();
            let mut bytes = Vec::new();
            entry
                .verified_data()
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            data.insert(path, hex(&sha2::Sha256::digest(&bytes)));
        }
        let _ = entry.xattrs().unwrap();
    }
    assert_eq!(got, want.len(), "{}", archive.display());
    eprintln!("{}: {got}/{} lines match", archive.display(), want.len());
    data
}

#[test]
#[ignore = "needs tests/apple-archive"]
fn aa_archives_list_as_aa_lists_them() {
    let Some(dir) = dir() else { return };
    let mut expected = HashMap::new();
    for line in fs::read_to_string(dir.join("src.sha256")).unwrap().lines() {
        let (hash, path) = line.split_once("  ").unwrap();
        expected.insert(path.trim_start_matches("./").to_string(), hash.to_string());
    }
    for name in ["raw", "lzma", "lzfse", "lzbitmap", "zlib", "lz4", "default"] {
        let data = check_listing(
            &dir.join(format!("{name}.aar")),
            &dir.join(format!("list/{name}.txt")),
        );
        // Every regular file's data, against the source tree.
        assert_eq!(data, expected, "{name}");
        eprintln!(
            "{name}: {}/{} files match src.sha256",
            data.len(),
            expected.len()
        );
    }
}

#[test]
#[ignore = "needs tests/apple-archive"]
fn ota_payload_matches_its_ecc_digests() {
    let Some(dir) = dir() else { return };
    let ota = dir.join("ota");
    check_listing(&ota.join("payload.005"), &ota.join("payload.005.list.txt"));
    check_listing(
        &ota.join("payload.005.ecc"),
        &ota.join("payload.005.ecc.list.txt"),
    );

    // The .ecc stream carries SH1 and SIZ for each path whose data the
    // payload holds.
    let mut ecc = HashMap::new();
    let mut entries = open_path(ota.join("payload.005.ecc")).unwrap();
    while let Some(entry) = entries.next() {
        let entry = entry.unwrap();
        let h = entry.header();
        if let (Some(path), Some(FieldValue::Bytes(sha1))) = (h.path(), h.get(b"SH1")) {
            ecc.insert(path.to_vec(), (sha1.clone(), h.size()));
        }
    }
    let (mut sha_ok, mut siz_ok, mut n) = (0, 0, 0);
    let mut entries = open_path(ota.join("payload.005")).unwrap();
    while let Some(entry) = entries.next() {
        let mut entry = entry.unwrap();
        let Some(size) = entry.header().data_size() else {
            continue;
        };
        let path = entry.header().path().unwrap().to_vec();
        let mut bytes = Vec::new();
        entry.data().unwrap().read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len() as u64, size);
        let (sha1, siz) = &ecc[&path];
        n += 1;
        sha_ok += usize::from(sha1::Sha1::digest(&bytes).as_slice() == sha1.as_slice());
        siz_ok += usize::from(*siz == Some(size));
    }
    eprintln!("OTA DAT: SH1 {sha_ok}/{n}, SIZ {siz_ok}/{n}");
    assert!(n > 0);
    assert_eq!((sha_ok, siz_ok), (n, n));
}

#[test]
#[ignore = "needs tests/apple-archive"]
fn encrypted_archives_are_unsupported() {
    let Some(dir) = dir() else { return };
    for name in ["key.aea", "pw.aea"] {
        assert!(matches!(
            open_path(dir.join("aea").join(name)),
            Err(Error::Unsupported(_))
        ));
    }
}
