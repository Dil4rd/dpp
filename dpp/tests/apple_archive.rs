//! Apple Archive payloads: synthetic entries for the extraction rules, and
//! `#[ignore]`d oracle tests against `tests/apple-archive` (gitignored; run
//! with `cargo test -p dpp -- --ignored`).

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use dpp::apple_aar::{self, Error as AarError};
use dpp::{AppleArchive, DppError, ExtractOptions, Limits, Payload, open_payload_file};
use sha1::Digest as _;

// ── Synthetic entries ───────────────────────────────────────────────────

/// An entry: magic, u16 LE header size (6 + fields), fields, then blobs.
/// Bytes are written from the format as observed (apple-aar's
/// `docs/FORMATS.md`), not built from either crate's constants.
fn entry(fields: &[u8], blobs: &[u8]) -> Vec<u8> {
    let mut out = b"AA01".to_vec();
    out.extend_from_slice(&(6 + fields.len() as u16).to_le_bytes());
    out.extend_from_slice(fields);
    out.extend_from_slice(blobs);
    out
}

fn pat(path: &[u8]) -> Vec<u8> {
    let mut f = b"PATP".to_vec();
    f.extend_from_slice(&(path.len() as u16).to_le_bytes());
    f.extend_from_slice(path);
    f
}

fn dir(path: &[u8]) -> Vec<u8> {
    let mut f = b"TYP1D".to_vec();
    f.extend(pat(path));
    entry(&f, b"")
}

/// sha256("abc").
const SHA256_ABC: [u8; 32] = [
    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
    0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
];

/// A file entry whose header carries `sha` as its SH2 and declares `size`
/// bytes of DAT, followed by `data`.
fn file_with(path: &[u8], sha: Option<&[u8; 32]>, size: u16, data: &[u8]) -> Vec<u8> {
    let mut f = b"TYP1F".to_vec();
    f.extend(pat(path));
    if let Some(sha) = sha {
        f.extend_from_slice(b"SH2H");
        f.extend_from_slice(sha);
    }
    f.extend_from_slice(b"DATA");
    f.extend_from_slice(&size.to_le_bytes());
    entry(&f, data)
}

/// A file holding "abc" with its correct SH2.
fn abc(path: &[u8]) -> Vec<u8> {
    file_with(path, Some(&SHA256_ABC), 3, b"abc")
}

fn typed(ty: u8, path: &[u8]) -> Vec<u8> {
    let mut f = vec![b'T', b'Y', b'P', b'1', ty];
    f.extend(pat(path));
    entry(&f, b"")
}

fn archive(entries: &[Vec<u8>]) -> AppleArchive<Cursor<Vec<u8>>> {
    AppleArchive::from_reader(Cursor::new(entries.concat()), &Limits::default()).unwrap()
}

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn extract(a: &mut AppleArchive<Cursor<Vec<u8>>>, dest: &Path) -> dpp::Result<dpp::ExtractStats> {
    a.extract_all(dest, ExtractOptions::default())
}

#[test]
fn extracts_files_and_counts_the_rest() {
    let mut a = archive(&[
        dir(b""),
        dir(b"d"),
        abc(b"d/a"),
        typed(b'L', b"link"),
        typed(b'M', b""),
        typed(b'P', b"fifo"),
        typed(b'Q', b"unknown"),
    ]);
    assert_eq!(a.codec(), None);
    assert_eq!(a.magic(), Some(apple_aar::Magic::Aa01));
    let out = tempdir();
    let stats = extract(&mut a, out.path()).unwrap();
    assert_eq!((stats.files, stats.dirs, stats.bytes), (1, 2, 3));
    assert_eq!(stats.symlinks_skipped, 1);
    assert_eq!(stats.metadata_skipped, 1);
    assert_eq!(stats.special_skipped, 2);
    assert_eq!(std::fs::read(out.path().join("d/a")).unwrap(), b"abc");
    assert!(!out.path().join("link").exists());
    assert!(!out.path().join("fifo").exists());
    assert_eq!(a.extract_file("/d/a").unwrap(), b"abc");
    assert!(matches!(
        a.extract_file("d"),
        Err(DppError::FileNotFound(_))
    ));
    assert_eq!(a.list().unwrap().len(), 7);
}

#[test]
fn digest_mismatch_removes_the_file_and_names_the_entry() {
    let mut a = archive(&[
        abc(b"good"),
        file_with(b"bad", Some(&SHA256_ABC), 3, b"abd"),
    ]);
    let out = tempdir();
    let err = extract(&mut a, out.path()).unwrap_err();
    match &err {
        DppError::AppleArchive {
            entry: Some(e),
            source: AarError::DigestMismatch { key },
        } => {
            assert_eq!(e, "bad");
            assert_eq!(key, b"SH2");
        }
        other => panic!("{other:?}"),
    }
    assert!(err.to_string().contains("bad"), "{err}");
    assert!(out.path().join("good").exists());
    assert!(!out.path().join("bad").exists());
    // Reading it into memory is verified too.
    assert!(matches!(
        a.extract_file("bad"),
        Err(DppError::AppleArchive {
            source: AarError::DigestMismatch { .. },
            ..
        })
    ));
}

#[test]
fn short_dat_removes_the_file() {
    let mut a = archive(&[file_with(b"short", None, 10, b"abc")]);
    let out = tempdir();
    let err = extract(&mut a, out.path()).unwrap_err();
    assert!(
        matches!(
            &err,
            DppError::AppleArchive {
                entry: Some(e),
                source: AarError::Truncated { .. },
            } if e == "short"
        ),
        "{err:?}"
    );
    assert!(!out.path().join("short").exists());
}

#[test]
fn nothing_is_overwritten_without_the_option() {
    let mut a = archive(&[dir(b"d"), abc(b"d/a")]);
    let out = tempdir();
    extract(&mut a, out.path()).unwrap();
    assert!(matches!(
        extract(&mut a, out.path()),
        Err(DppError::InvalidPath(_))
    ));
    std::fs::write(out.path().join("d/a"), b"old").unwrap();
    let stats = a
        .extract_all(out.path(), ExtractOptions::default().overwrite(true))
        .unwrap();
    assert_eq!(stats.files, 1);
    assert_eq!(std::fs::read(out.path().join("d/a")).unwrap(), b"abc");
}

#[test]
fn two_entries_for_one_path_fail_even_with_overwrite() {
    let mut a = archive(&[abc(b"a"), abc(b"a")]);
    let out = tempdir();
    let options = ExtractOptions::default().overwrite(true);
    assert!(matches!(
        a.extract_all(out.path(), options),
        Err(DppError::InvalidPath(_))
    ));
}

#[test]
fn traversal_absolute_and_non_utf8_paths_are_refused() {
    for path in [&b"../evil"[..], b"d/../../evil", b"/etc/evil", b"bad\xff"] {
        let mut a = archive(&[abc(path)]);
        let root = tempdir();
        let out = root.path().join("out");
        let err = extract(&mut a, &out).unwrap_err();
        assert!(matches!(err, DppError::InvalidPath(_)), "{path:?}: {err:?}");
        assert!(!root.path().join("evil").exists());
    }
}

#[test]
fn output_limit_is_checked_before_writing() {
    let entries = [abc(b"a"), abc(b"b")];
    let limits = Limits::default().with_output(Some(4));
    let mut a = AppleArchive::from_reader(Cursor::new(entries.concat()), &limits).unwrap();
    let out = tempdir();
    let err = a
        .extract_all(out.path(), ExtractOptions::default())
        .unwrap_err();
    assert_eq!(err.limit_exceeded(), Some((6, 4)));
    assert!(!out.path().join("b").exists());

    let limits = Limits::default().with_file(Some(2));
    let mut a = AppleArchive::from_reader(Cursor::new(abc(b"a")), &limits).unwrap();
    assert_eq!(
        a.extract_file("a").unwrap_err().limit_exceeded(),
        Some((3, 2))
    );
}

#[test]
fn base_path_strips_its_prefix() {
    let mut a = archive(&[dir(b"d"), dir(b"d/e"), abc(b"d/e/a"), abc(b"other")]);
    let out = tempdir();
    let stats = a
        .extract_path_with("/d", out.path(), ExtractOptions::default())
        .unwrap();
    assert_eq!((stats.files, stats.dirs), (1, 2));
    assert!(out.path().join("e/a").exists());
    assert!(!out.path().join("other").exists());
    assert!(matches!(
        a.extract_path_with("nope", out.path(), ExtractOptions::default()),
        Err(DppError::NoEntriesFound(_))
    ));
}

fn write_temp(bytes: &[u8]) -> tempfile::NamedTempFile {
    let f = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(f.path(), bytes).unwrap();
    f
}

fn pbzx_wrap(stream: &[u8]) -> Vec<u8> {
    let mut w = pbzx::PbzxWriter::new(Vec::new()).compression_level(0);
    w.write_cpio(stream).unwrap();
    w.finish().unwrap()
}

#[test]
fn open_payload_file_sniffs_the_payload() {
    let aa = [dir(b"d"), abc(b"d/a")].concat();
    let f = write_temp(&aa);
    assert!(matches!(
        open_payload_file(f.path(), &Limits::default()).unwrap(),
        Payload::AppleArchive(_)
    ));

    let f = write_temp(&pbzx_wrap(&aa));
    let Payload::AppleArchive(mut a) = open_payload_file(f.path(), &Limits::default()).unwrap()
    else {
        panic!("pbzx around AA01 is an Apple Archive");
    };
    assert_eq!(a.codec(), Some(apple_aar::Codec::Lzma));
    assert_eq!(a.extract_file("d/a").unwrap(), b"abc");

    let mut cpio = pbzx::writer::CpioBuilder::new();
    cpio.add_file("hello.txt", b"hi\n", 0o644);
    let f = write_temp(&pbzx_wrap(&cpio.finish()));
    let Payload::Cpio(c) = open_payload_file(f.path(), &Limits::default()).unwrap() else {
        panic!("pbzx around cpio is cpio");
    };
    assert_eq!(c.extract_file("hello.txt").unwrap(), b"hi\n");

    let f = write_temp(b"AEA1\x00\x00\x00\x00");
    assert!(matches!(
        open_payload_file(f.path(), &Limits::default()),
        Err(DppError::AppleArchive {
            source: AarError::Unsupported(_),
            ..
        })
    ));
}

// ── Fixture oracles ─────────────────────────────────────────────────────

const FIXTURES: &str = "../tests/apple-archive";
const AARS: [&str; 7] = ["default", "raw", "lzma", "lzfse", "lzbitmap", "zlib", "lz4"];

fn fixture(rel: &str) -> PathBuf {
    Path::new(FIXTURES).join(rel)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `src.sha256`: path (without `./`) to digest.
fn src_digests() -> BTreeMap<String, String> {
    std::fs::read_to_string(fixture("src.sha256"))
        .unwrap()
        .lines()
        .map(|l| {
            let (sha, path) = l.split_once("  ").unwrap();
            (path.trim_start_matches("./").to_string(), sha.to_string())
        })
        .collect()
}

/// Every regular file under `root`, by relative path, with its SHA-256.
fn tree_digests(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let t = e.file_type().unwrap();
            assert!(!t.is_symlink(), "symlink created: {:?}", e.path());
            if t.is_dir() {
                stack.push(e.path());
            } else {
                let rel = e
                    .path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let data = std::fs::read(e.path()).unwrap();
                out.insert(rel, hex(&sha2::Sha256::digest(&data)));
            }
        }
    }
    out
}

#[test]
#[ignore]
fn every_aar_extracts_to_src_sha256() {
    let want = src_digests();
    for name in AARS {
        let Payload::AppleArchive(mut a) =
            open_payload_file(fixture(&format!("{name}.aar")), &Limits::default()).unwrap()
        else {
            panic!("{name}.aar is an Apple Archive");
        };
        let out = tempdir();
        let stats = a
            .extract_all(out.path(), ExtractOptions::default())
            .unwrap();
        assert_eq!(stats.symlinks_skipped, 2, "{name}");
        assert_eq!(stats.files as usize, want.len(), "{name}");
        // The AppleDouble files beside src's xattr'd files are not entries.
        assert_eq!(tree_digests(out.path()), want, "{name}");
    }
}

#[test]
#[ignore]
fn a_flipped_dat_byte_fails_extraction() {
    let mut bytes = std::fs::read(fixture("raw.aar")).unwrap();
    // The first byte of dir/hello.txt's 6-byte DAT, "hello\n".
    let at = bytes.windows(6).position(|w| w == b"hello\n").unwrap();
    bytes[at] ^= 1;
    let mut a = AppleArchive::from_reader(Cursor::new(bytes), &Limits::default()).unwrap();
    let out = tempdir();
    let err = a
        .extract_all(out.path(), ExtractOptions::default())
        .unwrap_err();
    assert!(
        matches!(
            &err,
            DppError::AppleArchive {
                entry: Some(e),
                source: AarError::DigestMismatch { .. },
            } if e == "dir/hello.txt"
        ),
        "{err:?}"
    );
    assert!(!out.path().join("dir/hello.txt").exists());
}

#[test]
#[ignore]
fn ota_chunk_files_match_the_ecc_sh1() {
    let limits = Limits::default();
    let Payload::AppleArchive(mut ecc) =
        open_payload_file(fixture("ota/payload.005.ecc"), &limits).unwrap()
    else {
        panic!("the .ecc is an Apple Archive");
    };
    assert_eq!(ecc.magic(), Some(apple_aar::Magic::Yaa1));
    let sh1: BTreeMap<String, String> = ecc
        .list()
        .unwrap()
        .iter()
        .filter_map(|h| match h.get(b"SH1") {
            Some(apple_aar::FieldValue::Bytes(b)) => Some((
                String::from_utf8(h.path().unwrap().to_vec()).unwrap(),
                hex(b),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(sh1.len(), 1189);

    let Payload::AppleArchive(mut chunk) =
        open_payload_file(fixture("ota/payload.005"), &limits).unwrap()
    else {
        panic!("the chunk is an Apple Archive");
    };
    assert_eq!(chunk.codec(), Some(apple_aar::Codec::Lzma));
    let out = tempdir();
    let stats = chunk
        .extract_all(out.path(), ExtractOptions::default())
        .unwrap();
    assert_eq!((stats.files, stats.dirs), (1189, 2655));
    for (path, want) in &sh1 {
        let data = std::fs::read(out.path().join(path)).unwrap();
        assert_eq!(&hex(&sha1::Sha1::digest(&data)), want, "{path}");
    }
}

#[test]
#[ignore]
fn aea_is_unsupported() {
    for name in ["aea/key.aea", "aea/pw.aea"] {
        let err = open_payload_file(fixture(name), &Limits::default())
            .err()
            .unwrap();
        assert!(
            matches!(
                err,
                DppError::AppleArchive {
                    source: AarError::Unsupported(_),
                    ..
                }
            ),
            "{name}: {err:?}"
        );
    }
}
