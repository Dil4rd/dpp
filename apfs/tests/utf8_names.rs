//! Names that are not UTF-8, against `../tests/utf8-crafted/`: two files,
//! `x\xff` holding `AAAA` and `x\xfe` holding `BBBB`, patched into an image
//! macOS wrote. macOS itself refuses to create such names.
//!
//! `#[ignore]`d like the other fixture tests.

use apfs::{ApfsError, ApfsVolume};

fn check(image: &str) {
    let file = std::fs::File::open(format!("../tests/utf8-crafted/{image}")).unwrap();
    let mut vol = ApfsVolume::open(std::io::BufReader::new(file)).unwrap();

    let mut entries = vol.list_directory("/fixture").unwrap();
    entries.retain(|e| e.name.starts_with(b"x"));
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<&[u8]> = entries.iter().map(|e| e.name.as_slice()).collect();
    assert_eq!(names, [b"x\xfe".as_slice(), b"x\xff".as_slice()], "{image}");

    for (entry, expected) in entries.iter().zip([b"BBBB", b"AAAA"]) {
        assert!(
            matches!(entry.name_str(), Err(ApfsError::CorruptedData(_))),
            "{image}"
        );
        let stat = vol.stat_by_oid(entry.oid).unwrap();
        assert_eq!(stat.oid, entry.oid, "{image}");
        let by_oid = vol.read_file_by_oid(entry.oid).unwrap();
        assert!(by_oid.starts_with(expected), "{image}: {by_oid:?}");
        let mut data = Vec::new();
        vol.read_file_to_by_oid(entry.oid, &mut data).unwrap();
        assert!(data.starts_with(expected), "{image}: {data:?}");
    }
    assert_eq!(
        vol.resolve_components(&[b"fixture", b"x\xff"]).unwrap(),
        entries[1].oid,
        "{image}"
    );
    assert!(!vol.exists("/fixture/x\u{FFFD}").unwrap(), "{image}");
}

#[test]
#[ignore]
fn invalid_utf8_names_stay_distinct() {
    check("crafted-A.raw.img");
    check("crafted-B.raw.img");
}
