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
/// end, the partitions tile it,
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

/// `decompress_all_to` produces the same bytes as `decompress_all` on real
/// images.
///
/// Requires ../tests/{kdk,googlechrome,upscayl}.dmg.
#[test]
#[ignore]
fn test_extract_all_to_matches_extract_all() {
    for path in [
        "../tests/kdk.dmg",
        "../tests/googlechrome.dmg",
        "../tests/upscayl.dmg",
    ] {
        let mut reader = DmgReader::open(path).unwrap();
        let expected = reader.decompress_all().unwrap();
        let mut streamed = std::io::Cursor::new(Vec::new());
        let written = reader.decompress_all_to(&mut streamed).unwrap();
        assert_eq!(written, expected.len() as u64, "{path}");
        assert_eq!(streamed.into_inner(), expected, "{path}");
    }
}

/// Every real image: the koly trailer parses at its documented offsets, its
/// sector count equals the partitions' total, and the master checksum (CRC32
/// over the partitions' own 4-byte checksums) matches the stored value.
///
/// Requires the four UDIF fixtures named below (the cryptex images are raw
/// APFS, not UDIF).
#[test]
#[ignore]
fn test_koly_fields_and_master_checksum_on_real_images() {
    use udif::format::{KOLY_SIZE, koly_offset as o};

    for name in ["kdk", "googlechrome", "upscayl", "SF-Pro"] {
        let path = format!("../tests/{name}.dmg");
        let raw = std::fs::read(&path).unwrap();
        let t = &raw[raw.len() - KOLY_SIZE..];
        let be32 = |at: usize| u32::from_be_bytes(t[at..at + 4].try_into().unwrap());
        let be64 = |at: usize| u64::from_be_bytes(t[at..at + 8].try_into().unwrap());

        // Opening verifies the master checksum when one is stored.
        let reader = DmgReader::open(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        let koly = reader.koly();

        assert_eq!(koly.master_checksum_type, be32(o::MASTER_CHECKSUM_TYPE));
        assert_eq!(koly.master_checksum_size, be32(o::MASTER_CHECKSUM_SIZE));
        assert_eq!(koly.image_variant, be32(o::IMAGE_VARIANT));
        assert_eq!(koly.sector_count, be64(o::SECTOR_COUNT));
        assert_eq!(&koly.master_checksum[..], &t[o::MASTER_CHECKSUM..][..128]);

        let sectors: u64 = reader
            .partitions()
            .iter()
            .map(|p| p.block_map.sector_count)
            .sum();
        assert_ne!(koly.sector_count, 0, "{name}");
        assert_eq!(koly.sector_count, sectors, "{name}: partition total");

        // The stored master checksum is present and equals our computation.
        assert_eq!(koly.master_checksum_type, 2, "{name}");
        let mut cat = Vec::new();
        for p in reader.partitions() {
            cat.extend_from_slice(&p.block_map.checksum[..4]);
        }
        let stored = u32::from_be_bytes(koly.master_checksum[..4].try_into().unwrap());
        eprintln!(
            "{name}: variant {} sectors {} master stored {stored:08x} computed {:08x} ({} partitions)",
            koly.image_variant,
            koly.sector_count,
            crc32(&cat),
            reader.partitions().len()
        );
        assert_eq!(stored, crc32(&cat), "{name}: master checksum");
    }
}

/// An ADC (`UDCO`) image `hdiutil` made on macOS 26.7.4 from a 2.2 MB file of
/// random, repeated, zero and patterned runs, with
/// `hdiutil create -srcfolder <dir> -fs HFS+ -format UDCO`. Every path decodes
/// it to the bytes `hdiutil convert -format UDTO` wrote: sha256 below.
///
/// The `_auto` calls take the parallel paths only with `--features parallel`;
/// without it they repeat the sequential checks. Run it with the feature so
/// both paths are covered.
///
/// Requires ../tests/udco.dmg fixture.
/// Run with `cargo test -p udif --features parallel -- --ignored`.
#[test]
#[ignore]
fn test_adc_dmg_udco() {
    use sha2::{Digest, Sha256};
    const UDTO_SHA256: &str = "96bdc7e5d1f1cdc65c955971e89f57a0638d0d32ee3a2ea12a1693cf5f5c81bd";
    let test_dmg = "../tests/udco.dmg";
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();

    let mut reader = DmgReader::open(test_dmg).unwrap();
    let info = reader.compression_info();
    assert!(info.adc_blocks > 0, "Should have ADC blocks");

    let image = reader.decompress_all().unwrap();
    assert_eq!(image.len(), 4_590_592);
    assert_eq!(hex(&Sha256::digest(&image)), UDTO_SHA256);

    // The in-memory and streaming partition paths agree with the whole image.
    let ids: Vec<(i32, usize, usize)> = reader
        .partitions()
        .iter()
        .map(|p| {
            let start = (p.block_map.first_sector * 512) as usize;
            (p.id, start, (p.block_map.sector_count * 512) as usize)
        })
        .collect();
    for (id, start, len) in ids {
        let expected = &image[start..start + len];
        assert!(reader.decompress_partition(id).unwrap() == expected, "{id}");
        let mut compare = Compare { expected, pos: 0 };
        reader.decompress_partition_to(id, &mut compare).unwrap();
        assert_eq!(compare.pos, len, "partition {id}");
        assert!(
            reader.decompress_partition_auto(id).unwrap() == expected,
            "{id}"
        );
        let mut compare = Compare { expected, pos: 0 };
        reader
            .decompress_partition_to_auto(id, &mut compare)
            .unwrap();
        assert_eq!(compare.pos, len, "partition {id}");
    }
}
