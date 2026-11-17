//! Fixture tests: the only coverage that runs the reader against images macOS
//! actually wrote.
//!
//! Every test here is `#[ignore]`d, so neither `cargo test` nor CI runs it —
//! the fixtures in `tests/` are gitignored and exist only on a maintainer's
//! machine. Run them with `cargo test -p udif -- --ignored` before calling
//! parser work finished. They `.unwrap()` on `File::open`, so they panic
//! rather than skip when the fixtures are absent.

use udif::*;

/// Requires ../tests/kdk.dmg fixture.
/// Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_real_dmg_if_available() {
    let test_dmg = "../tests/kdk.dmg";

    let archive = DmgArchive::open(test_dmg).unwrap();
    let stats = archive.stats();

    assert_eq!(stats.version, 4);
    assert!(stats.partition_count > 0);
    assert!(stats.total_uncompressed > stats.total_compressed);

    let partitions = archive.partitions();
    assert!(!partitions.is_empty());

    let hfsx = partitions.iter().find(|p| p.name.contains("HFSX"));
    assert!(hfsx.is_some(), "Should have HFSX partition");
}
/// Requires ../tests/kdk.dmg fixture.
/// Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_real_dmg_decompress() {
    let test_dmg = "../tests/kdk.dmg";

    let mut archive = DmgArchive::open(test_dmg).unwrap();
    let data = archive.extract_main_partition().unwrap();
    assert_eq!(&data[1024..1026], &[0x48, 0x58], "Should be HFSX signature");

    let mut archive2 = DmgArchive::open(test_dmg).unwrap();
    let mut buf = Vec::new();
    let _n = archive2.extract_main_partition_to(&mut buf).unwrap();
    assert_eq!(&buf[1024..1026], &[0x48, 0x58], "Should be HFSX signature");

    assert_eq!(data.len(), buf.len());
    assert_eq!(
        data, buf,
        "Buffered and streaming should produce identical output"
    );
}
/// Requires ../tests/googlechrome.dmg fixture (XZ-compressed DMG).
/// Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_xz_dmg_googlechrome() {
    let test_dmg = "../tests/googlechrome.dmg";

    let archive = DmgArchive::open(test_dmg).unwrap();
    let comp_info = archive.compression_info();

    // googlechrome.dmg uses XZ (block type 0x80000008)
    assert!(comp_info.xz_blocks > 0, "Should have XZ blocks");

    // Decompress main partition and verify non-zero data
    let mut archive = DmgArchive::open(test_dmg).unwrap();
    let data = archive.extract_main_partition().unwrap();
    assert!(
        !data.iter().all(|&b| b == 0),
        "Decompressed data should not be all zeros"
    );

    // Check for HFS+ signature (0x482B at offset 1024) or HFSX (0x4858)
    if data.len() > 1026 {
        let sig = &data[1024..1026];
        assert!(
            sig == [0x48, 0x2B] || sig == [0x48, 0x58],
            "Should have HFS+/HFSX signature, got {:02X}{:02X}",
            sig[0],
            sig[1]
        );
    }
}

/// A writer that checks every byte it receives against `expected`, so a
/// streamed partition can be compared with a slice without buffering it.
struct Compare<'a> {
    expected: &'a [u8],
    pos: usize,
}

impl std::io::Write for Compare<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let end = self.pos + buf.len();
        assert!(
            end <= self.expected.len(),
            "streamed past the expected bytes"
        );
        assert!(
            buf == &self.expected[self.pos..end],
            "mismatch at {}",
            self.pos
        );
        self.pos = end;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `extract_all` covers every partition. Its length is the furthest partition
/// end (the koly sector count is 0 in these images), the partitions tile it,
/// and each partition's bytes in it match that partition streamed on its own.
///
/// Requires ../tests/{kdk,googlechrome,upscayl}.dmg.
#[test]
#[ignore]
fn test_extract_all_spans_every_partition() {
    for path in [
        "../tests/kdk.dmg",
        "../tests/googlechrome.dmg",
        "../tests/upscayl.dmg",
    ] {
        let mut reader = DmgReader::open(path).unwrap();
        let spans: Vec<(i32, usize, usize)> = reader
            .partitions()
            .iter()
            .map(|p| {
                let start = (p.block_map.first_sector * 512) as usize;
                (p.id, start, (p.block_map.sector_count * 512) as usize)
            })
            .collect();
        let end = spans.iter().map(|&(_, s, l)| s + l).max().unwrap();
        let sum: usize = spans.iter().map(|&(_, _, l)| l).sum();
        assert_eq!(end, sum, "{path}: partitions should tile the image");

        let image = reader.decompress_all().unwrap();
        assert_eq!(image.len(), end, "{path}");

        for (id, start, len) in spans {
            let mut compare = Compare {
                expected: &image[start..start + len],
                pos: 0,
            };
            reader.decompress_partition_to(id, &mut compare).unwrap();
            assert_eq!(compare.pos, len, "{path}: partition {id}");
        }
    }
}
