//! Names that are not UTF-8, against `../tests/utf8-crafted/`: two files,
//! `x\xff` holding `AAAA` and `x\xfe` holding `BBBB`, patched into an image
//! macOS wrote. macOS itself refuses to create such names.
//!
//! `#[ignore]`d like the other fixture tests.

use apfs::ApfsVolume;

fn check(image: &str) {
    let file = std::fs::File::open(format!("../tests/utf8-crafted/{image}")).unwrap();
    let mut vol = ApfsVolume::open(std::io::BufReader::new(file)).unwrap();

    let mut entries = vol.list_directory("/fixture").unwrap();
    entries.retain(|e| e.name_bytes.starts_with(b"x"));
    entries.sort_by(|a, b| a.name_bytes.cmp(&b.name_bytes));
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, [r"x\xfe", r"x\xff"], "{image}");

    for (entry, expected) in entries.iter().zip([b"BBBB", b"AAAA"]) {
        let mut data = Vec::new();
        vol.read_file_to_by_oid(entry.oid, &mut data).unwrap();
        assert!(data.starts_with(expected), "{image}: {data:?}");
    }
    assert!(!vol.exists("/fixture/x\u{FFFD}").unwrap(), "{image}");
}

#[test]
#[ignore]
fn invalid_utf8_names_stay_distinct() {
    check("crafted-A.raw.img");
    check("crafted-B.raw.img");
}
