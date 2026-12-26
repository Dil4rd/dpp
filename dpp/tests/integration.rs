use std::io::BufReader;
use udif::PartitionType;

// ---------------------------------------------------------------------------
// Synthetic test fixture builder (no external files needed)
// ---------------------------------------------------------------------------

/// The CPIO archive every synthetic payload holds: `usr/hello.txt`.
fn test_cpio() -> Vec<u8> {
    let mut cpio = pbzx::writer::CpioBuilder::new();
    cpio.add_directory("usr", 0o755);
    cpio.add_file("usr/hello.txt", b"Hello from CPIO!\n", 0o644);
    cpio.finish()
}

/// `cpio` wrapped in PBZX.
fn pbzx_payload(cpio: &[u8]) -> Vec<u8> {
    let mut writer = pbzx::PbzxWriter::new(Vec::new())
        .chunk_size(64 * 1024)
        .compression_level(0); // no compression for speed
    writer.write_cpio(cpio).unwrap();
    writer.finish().unwrap()
}

/// `cpio` gzip-compressed, as older packages ship it.
fn gzip_payload(cpio: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(cpio).unwrap();
    encoder.finish().unwrap()
}

/// Build a complete DMG containing an HFSX partition with a hello.txt and
/// a valid .pkg (XAR → PBZX → CPIO) file. Returns the raw DMG bytes.
fn build_test_dmg() -> Vec<u8> {
    build_test_dmg_with_payload(&pbzx_payload(&test_cpio()))
}

/// Like [`build_test_dmg`], with `payload` as the package's `Payload`.
fn build_test_dmg_with_payload(payload: &[u8]) -> Vec<u8> {
    // --- XAR/PKG archive containing the payload as "Payload" ---
    let pkg_data = build_xar_pkg(payload);

    // --- Layer 4: HFS+ image with hello.txt + test.pkg ---
    let hfs_image = {
        let mut builder = hfsplus::testutil::HfsPlusImageBuilder::new();
        builder
            .add_file("hello.txt", b"Hello, World!\n", 0o644)
            .add_file("test.pkg", &pkg_data, 0o644);
        builder.build()
    };

    // --- Layer 5: DMG wrapping the HFS+ partition ---
    let mut dmg_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut dmg_bytes);
        let mut writer = udif::DmgWriter::new(cursor)
            .compression(udif::CompressionMethod::Raw)
            .skip_checksums(true);
        writer.add_partition("Apple_HFSX", &hfs_image).unwrap();
        writer.finish().unwrap();
    }
    dmg_bytes
}

/// Build a minimal XAR archive (component .pkg) with the given data as "Payload".
fn build_xar_pkg(payload: &[u8]) -> Vec<u8> {
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    let toc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<xar>
  <toc>
    <file id="1">
      <name>Payload</name>
      <type>file</type>
      <data>
        <offset>0</offset>
        <length>{len}</length>
        <size>{len}</size>
        <encoding style="application/octet-stream"/>
      </data>
    </file>
  </toc>
</xar>"#,
        len = payload.len()
    );

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(toc_xml.as_bytes()).unwrap();
    let compressed_toc = encoder.finish().unwrap();

    let mut buf = Vec::new();
    // XAR header (28 bytes, big-endian)
    buf.extend_from_slice(&0x78617221u32.to_be_bytes()); // magic "xar!"
    buf.extend_from_slice(&28u16.to_be_bytes()); // header_size
    buf.extend_from_slice(&1u16.to_be_bytes()); // version
    buf.extend_from_slice(&(compressed_toc.len() as u64).to_be_bytes());
    buf.extend_from_slice(&(toc_xml.len() as u64).to_be_bytes());
    buf.extend_from_slice(&0u32.to_be_bytes()); // checksum_algo = none

    // Compressed TOC
    buf.extend_from_slice(&compressed_toc);

    // Heap: raw payload data
    buf.extend_from_slice(payload);

    buf
}

/// Write the test DMG to a temp file and return the handle (keeps file alive).
fn write_test_dmg_to_file() -> tempfile::NamedTempFile {
    write_dmg_to_file(&build_test_dmg())
}

fn write_dmg_to_file(data: &[u8]) -> tempfile::NamedTempFile {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(data).unwrap();
    tmp
}

// ---------------------------------------------------------------------------
// Non-ignored tests using synthetic fixtures
// ---------------------------------------------------------------------------

#[test]
fn test_pipeline_dmg_to_hfs() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();

    let partitions = pipeline.partitions();
    assert!(!partitions.is_empty(), "DMG should have partitions");
    assert!(
        partitions
            .iter()
            .any(|p| p.partition_type == PartitionType::Hfsx),
        "Should have an HFSX partition"
    );

    let mut hfs = pipeline
        .open_hfs_with_mode(dpp::ExtractMode::InMemory)
        .unwrap();

    let entries = hfs.list_directory("/").unwrap();
    let names: Vec<String> = entries.iter().map(|e| e.name_str().unwrap()).collect();
    assert_eq!(names, vec!["hello.txt", "test.pkg"]);

    let data = hfs.read_file("/hello.txt").unwrap();
    assert_eq!(data, b"Hello, World!\n");
}

#[test]
fn test_pipeline_dmg_to_pkg() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut hfs = pipeline
        .open_hfs_with_mode(dpp::ExtractMode::InMemory)
        .unwrap();

    let pkg = hfs.open_pkg("/test.pkg").unwrap();
    let files = pkg.xar().files();
    assert!(!files.is_empty(), "PKG should contain files");

    let payload_entry = pkg
        .xar()
        .find("Payload")
        .expect("PKG should have a Payload entry");
    assert_eq!(payload_entry.name, "Payload");
    assert!(payload_entry.data.is_some());

    // It should be a component package
    let components = pkg.components();
    assert_eq!(components.len(), 1);
    assert_eq!(components[0], ""); // empty string = component package
}

#[test]
fn test_pipeline_full() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut hfs = pipeline
        .open_hfs_with_mode(dpp::ExtractMode::InMemory)
        .unwrap();

    // Open .pkg
    let mut pkg = hfs.open_pkg("/test.pkg").unwrap();
    let components = pkg.components();
    assert_eq!(components.len(), 1);

    // Extract Payload (PBZX data)
    let payload_data = pkg.payload(&components[0]).unwrap();
    assert!(
        payload_data.len() >= 4,
        "Payload should be at least 4 bytes"
    );
    assert_eq!(
        &payload_data[..4],
        b"pbzx",
        "Payload should start with PBZX magic"
    );

    // Decompress PBZX → CPIO
    let archive = pbzx::Archive::from_reader(std::io::Cursor::new(payload_data)).unwrap();
    let entries = archive.list().unwrap();
    assert!(!entries.is_empty(), "PBZX should contain CPIO entries");

    // Verify the CPIO contains our test file
    let hello = entries.iter().find(|e| e.path == "usr/hello.txt");
    assert!(hello.is_some(), "Should find usr/hello.txt in CPIO");
}

#[test]
fn test_pipeline_find_packages() {
    let tmp = write_test_dmg_to_file();

    let pkgs = dpp::pipeline::find_packages(tmp.path()).unwrap();
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0], "/test.pkg");
}

#[test]
fn test_pipeline_filesystem_auto_detect() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();

    let mut fs = pipeline
        .open_filesystem_with_mode(dpp::ExtractMode::InMemory)
        .unwrap();
    assert!(fs.as_hfs().is_some(), "Should auto-detect as HFS+");

    let entries = fs.list_directory("/").unwrap();
    assert_eq!(entries.len(), 2);

    let walk = fs.walk().unwrap();
    assert_eq!(walk.len(), 2);

    assert!(fs.exists("/hello.txt").unwrap());
    assert!(fs.exists("/test.pkg").unwrap());
    assert!(!fs.exists("/missing").unwrap());
}

/// A DMG holding one HFSX partition with `files` in its root.
fn hfs_dmg(files: &[(&str, &[u8])]) -> tempfile::NamedTempFile {
    let mut builder = hfsplus::testutil::HfsPlusImageBuilder::new();
    for (name, content) in files {
        builder.add_file(name, content, 0o644);
    }
    let hfs_image = builder.build();
    let mut dmg_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut dmg_bytes);
        let mut writer = udif::DmgWriter::new(cursor)
            .compression(udif::CompressionMethod::Raw)
            .skip_checksums(true);
        writer.add_partition("Apple_HFSX", &hfs_image).unwrap();
        writer.finish().unwrap();
    }
    write_dmg_to_file(&dmg_bytes)
}

/// The host file name extraction writes for path component `name`: as is on
/// Unix; on Windows ':' and '\' take their Services for Macintosh code
/// points (`U+F022` and `U+F026`), matching `host_path::host_component`.
fn host_name(name: &str) -> String {
    if cfg!(windows) {
        name.replace(':', "\u{F022}").replace('\\', "\u{F026}")
    } else {
        name.to_string()
    }
}

/// HFS+ names may contain '/'. Extraction must write such a file as one
/// file, not as a directory plus a file, and a name like "../x" must stay
/// inside the destination.
#[test]
fn test_extract_names_containing_slash() {
    let tmp = hfs_dmg(&[("a/b", b"slash\n"), ("../evil", b"evil\n")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let paths: Vec<String> = fs
        .walk()
        .unwrap()
        .into_iter()
        .map(|e| e.path_str().unwrap())
        .collect();
    assert_eq!(paths, ["/..:evil", "/a:b"]);

    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("dest");
    let stats = fs.extract_all(&dest).unwrap();
    assert_eq!(stats.files, 2);
    assert!(
        !dest.join("a").exists(),
        "'a/b' must not create a directory 'a'"
    );
    assert!(!dest.join("b").exists(), "nor be written as 'b'");
    assert_eq!(
        std::fs::read(dest.join(host_name("a:b"))).unwrap(),
        b"slash\n"
    );
    assert_eq!(
        std::fs::read(dest.join(host_name("..:evil"))).unwrap(),
        b"evil\n"
    );
    assert!(!out.path().join("evil").exists());
    let mut written: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    written.sort();
    let mut expected = [host_name("..:evil"), host_name("a:b")];
    expected.sort();
    assert_eq!(written, expected);
}

/// On-disk "x/y" and "x:y" share the path "/x:y". Extraction must refuse
/// rather than write one file's bytes under both entries.
#[test]
fn test_extract_refuses_names_sharing_a_path() {
    let tmp = hfs_dmg(&[("x/y", b"slash"), ("x:y", b"colon")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    assert!(fs.walk().is_err());

    let out = tempfile::tempdir().unwrap();
    let dest = out.path().join("dest");
    assert!(fs.extract_all(&dest).is_err());
    assert!(!dest.exists() || std::fs::read_dir(&dest).unwrap().next().is_none());
}

/// Extraction never overwrites: two entries mapping to one host name (a
/// case-insensitive host, or the SFM mapping) fail instead of keeping only
/// the last. Simulated with a file already at the destination.
#[test]
fn test_extract_never_overwrites() {
    let tmp = hfs_dmg(&[("one", b"from the image")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("one"), b"already here").unwrap();
    let err = fs.extract_all(out.path()).unwrap_err();
    assert!(matches!(err, dpp::DppError::InvalidPath(_)), "{err:?}");
    assert_eq!(
        std::fs::read(out.path().join("one")).unwrap(),
        b"already here"
    );
}

#[test]
fn test_hfs_volume_name_in_volume_info() {
    let tmp = hfs_dmg(&[("f", b"x")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    assert_eq!(fs.volume_info().name.as_deref(), Some("TestVolume"));
    let hfs = fs.as_hfs_mut().unwrap();
    assert_eq!(hfs.volume_name().unwrap(), "TestVolume");
}

// ---------------------------------------------------------------------------
// Existing fixture-based tests (require external files, run with --ignored)
// ---------------------------------------------------------------------------

/// Requires ../tests/kdk.dmg fixture. Run with `cargo test -- --ignored`.
///
/// Covers `XarArchive` reading straight from an `hfsplus` fork reader. Both
/// pipeline entry points copy the pkg out first — `open_pkg` into memory,
/// `open_pkg_streaming` into a temp file — so nothing else exercises XAR's
/// seek pattern against a fork.
#[test]
#[ignore]
fn test_hfsplus_to_xar_to_pbzx() {
    use std::io::Seek;

    // Not hfsp.raw: that is the Google Chrome volume and holds no .pkg. Lift
    // the HFS+ partition out of kdk.dmg instead, so the fork reader still sees
    // a real volume.
    let mut dmg = udif::DmgReader::open("../tests/kdk.dmg").unwrap();
    let partition_id = dmg.main_partition_id().unwrap();
    let mut raw = tempfile::tempfile().unwrap();
    {
        let mut writer = std::io::BufWriter::new(&mut raw);
        dmg.decompress_partition_to(partition_id, &mut writer)
            .unwrap();
    }
    raw.seek(std::io::SeekFrom::Start(0)).unwrap();

    let mut volume = hfsplus::HfsVolume::open(BufReader::new(raw)).unwrap();

    let entries = volume.list_directory("/").unwrap();
    let pkg_entry = entries
        .iter()
        .find(|e| e.name_str().ok().is_some_and(|n| n.ends_with(".pkg")))
        .expect("Should find a .pkg in root directory");

    let pkg_path = format!("/{}", pkg_entry.name_str().unwrap());
    let mut fork_reader = volume.open_file(&pkg_path).unwrap();
    let mut xar = xara::XarArchive::open(&mut fork_reader).unwrap();

    assert!(!xar.files().is_empty(), "XAR should contain files");

    let payload = {
        let payloads: Vec<_> = xar
            .files()
            .iter()
            .filter(|f| f.name == "Payload" && f.data.is_some())
            .collect();
        assert!(
            !payloads.is_empty(),
            "PKG should contain at least one Payload entry"
        );

        let smallest = payloads
            .iter()
            .min_by_key(|f| f.data.as_ref().unwrap().length)
            .unwrap();
        (*smallest).clone()
    };

    let mut payload_bytes = Vec::new();
    let payload_size = xar.read_file_to(&payload, &mut payload_bytes).unwrap();
    assert!(payload_size >= 4, "Payload should be at least 4 bytes");

    if &payload_bytes[..4] == b"pbzx" {
        let cursor = std::io::Cursor::new(payload_bytes);
        let archive = pbzx::Archive::from_reader(cursor).unwrap();
        let file_entries = archive.list().unwrap();
        assert!(!file_entries.is_empty(), "PBZX should contain CPIO entries");
    }
}

/// Requires ../tests/kdk.dmg fixture.
/// Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_dmg_pipeline() {
    let path = "../tests/kdk.dmg";

    let mut pipeline = dpp::DmgPipeline::open(path).unwrap();
    let partitions = pipeline.partitions();
    assert!(!partitions.is_empty());

    let mut hfs = pipeline
        .open_hfs_with_mode(dpp::ExtractMode::TempFile)
        .unwrap();

    let entries = hfs.list_directory("/").unwrap();
    let pkg_entry = entries
        .iter()
        .find(|e| e.name_str().ok().is_some_and(|n| n.ends_with(".pkg")))
        .expect("Should find a .pkg in root directory");

    let pkg_path = format!("/{}", pkg_entry.name_str().unwrap());
    let mut pkg = hfs.open_pkg_streaming(&pkg_path).unwrap();

    let components = pkg.components();
    let smallest_component = components
        .iter()
        .min_by_key(|c| {
            let p = if c.is_empty() {
                "Payload".to_string()
            } else {
                format!("{}/Payload", c)
            };
            pkg.xar()
                .find(&p)
                .and_then(|f| f.data.as_ref())
                .map(|d| d.size)
                .unwrap_or(u64::MAX)
        })
        .unwrap()
        .clone();

    let payload_data = pkg.payload(&smallest_component).unwrap();
    assert!(
        payload_data.len() >= 4,
        "Payload should be at least 4 bytes"
    );

    if &payload_data[..4] == b"pbzx" {
        let archive = pbzx::Archive::from_reader(std::io::Cursor::new(payload_data)).unwrap();
        let entries = archive.list().unwrap();
        assert!(!entries.is_empty(), "PBZX should contain files");
    }
}

/// Requires ../tests/payload.bin fixture. Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_pbzx_standalone() {
    let archive = pbzx::Archive::open("../tests/payload.bin").unwrap();
    let entries = archive.list().unwrap();
    assert!(!entries.is_empty());
}

/// Requires ../tests/upscayl.dmg fixture. Run with `cargo test -- --ignored`.
#[test]
#[ignore]
fn test_apfs_dmg_no_crash() {
    let path = "../tests/upscayl.dmg";

    let mut pipeline = dpp::DmgPipeline::open(path).unwrap();
    let partitions = pipeline.partitions();

    assert!(
        partitions
            .iter()
            .any(|p| p.partition_type == PartitionType::Apfs),
        "Expected APFS partition in this DMG"
    );

    assert!(
        !partitions
            .iter()
            .any(|p| p.partition_type.is_hfs_compatible()),
        "Did not expect HFS partition in this DMG"
    );

    // HFS+ should fail
    let result = pipeline.open_hfs();
    assert!(
        matches!(result, Err(dpp::DppError::NoHfsPartition)),
        "Expected NoHfsPartition error, got: {:?}",
        result.as_ref().map(|_| "(ok)").unwrap_or("other error")
    );

    // APFS should succeed
    let mut apfs = pipeline
        .open_apfs()
        .expect("APFS partition should open successfully");
    let vi = apfs.volume_info();
    assert!(!vi.name.is_empty(), "Volume name should not be empty");

    let entries = apfs.list_directory("/").unwrap();
    assert!(!entries.is_empty(), "Root directory should have entries");
}

/// Requires ../tests/upscayl.dmg fixture. Run with `cargo test -- --ignored`.
/// Full APFS DMG pipeline test: open DMG, extract APFS partition, list root, walk filesystem.
#[test]
#[ignore]
fn test_apfs_dmg_pipeline() {
    let path = "../tests/upscayl.dmg";

    let mut pipeline = dpp::DmgPipeline::open(path).unwrap();

    // open_filesystem should auto-detect APFS
    let mut fs = pipeline.open_filesystem().unwrap();
    assert!(fs.as_apfs().is_some(), "Expected APFS filesystem handle");

    let root = fs.list_directory("/").unwrap();
    assert!(!root.is_empty(), "Root should have entries");

    let walk = fs.walk().unwrap();
    assert!(!walk.is_empty(), "Walk should return entries");

    let file_count = walk
        .iter()
        .filter(|e| e.entry.kind == dpp::FsEntryKind::File)
        .count();
    assert!(file_count > 0, "Should have at least one file");
}

/// Requires ../tests/appfs.raw fixture. Run with `cargo test -- --ignored`.
/// Test opening a raw APFS image directly (not through DMG pipeline).
#[test]
#[ignore]
fn test_apfs_open_and_read() {
    let file = std::fs::File::open("../tests/appfs.raw").unwrap();
    let reader = BufReader::new(file);

    let mut vol = apfs::ApfsVolume::open(reader).unwrap();
    let info = vol.volume_info();

    assert!(!info.name.is_empty(), "Volume name should not be empty");
    assert_eq!(info.block_size, 4096);

    let entries = vol.list_directory("/").unwrap();
    assert!(!entries.is_empty(), "Root directory should have entries");

    let walk = vol.walk().unwrap();
    assert!(!walk.is_empty(), "Walk should return entries");

    // Find and read a small file
    let small_file = walk.iter().find(|e| {
        e.entry.kind == apfs::EntryKind::File && e.entry.size > 0 && e.entry.size < 1_000_000
    });

    if let Some(entry) = small_file {
        let path = entry.path_str().unwrap();
        let data = vol.read_file(&path).unwrap();
        assert_eq!(
            data.len() as u64,
            entry.entry.size,
            "Read size should match stat size"
        );

        let stat = vol.stat(&path).unwrap();
        assert_eq!(stat.size, entry.entry.size);
        assert!(vol.exists(&path).unwrap());
    }
}

// ---------------------------------------------------------------------------
// Size limits
// ---------------------------------------------------------------------------

#[test]
fn test_limits_partition_in_memory_is_refused() {
    let tmp = write_test_dmg_to_file();
    let limits = dpp::Limits::default().with_partition(Some(512));
    let mut pipeline = dpp::DmgPipeline::open_with_limits(tmp.path(), limits).unwrap();
    let Err(err) = pipeline.open_filesystem_with_mode(dpp::ExtractMode::InMemory) else {
        panic!("a partition over the in-memory limit must be refused");
    };
    assert_eq!(err.limit_exceeded().map(|(_, l)| l), Some(512), "{err:?}");

    // Streaming ignores the in-memory partition limit.
    let mut fs = pipeline
        .open_filesystem_with_mode(dpp::ExtractMode::TempFile)
        .unwrap();
    assert!(fs.exists("/hello.txt").unwrap());
}

#[test]
fn test_limits_file_bounds_reads_and_packages() {
    let tmp = write_test_dmg_to_file();
    let limits = dpp::Limits::default().with_file(Some(8));
    let mut pipeline = dpp::DmgPipeline::open_with_limits(tmp.path(), limits).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    // hello.txt is 14 bytes.
    let err = fs.read_file("/hello.txt").unwrap_err();
    assert_eq!(err.limit_exceeded(), Some((14, 8)), "{err:?}");
    assert!(fs.open_pkg("/test.pkg").is_err());

    // Streaming reads are not bounded by the in-memory file limit.
    let mut out = Vec::new();
    assert_eq!(fs.read_file_to("/hello.txt", &mut out).unwrap(), 14);
}

#[test]
fn test_limits_payload_in_memory_and_streaming() {
    let tmp = write_test_dmg_to_file();
    let limits = dpp::Limits::default().with_payload(Some(16));
    let mut pipeline = dpp::DmgPipeline::open_with_limits(tmp.path(), limits).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    let mut pkg = fs.open_pkg_streaming("/test.pkg").unwrap();

    let Err(err) = fs.open_payload(&mut pkg, "") else {
        panic!("a payload over the limit must be refused");
    };
    assert!(
        matches!(
            err,
            dpp::DppError::LimitExceeded {
                what: "payload",
                limit: 16,
                ..
            }
        ),
        "{err:?}"
    );

    let mut streamed = fs.open_payload_streaming(&mut pkg, "").unwrap();
    let names: Vec<String> = streamed
        .list()
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert!(names.iter().any(|n| n.ends_with("hello.txt")), "{names:?}");
}

/// Every payload encoding reads the same, in memory and streamed, through a
/// real package inside a DMG.
#[test]
fn test_payload_encodings_through_the_pipeline() {
    let cpio = test_cpio();
    let payloads = [
        ("pbzx", pbzx_payload(&cpio)),
        ("gzip", gzip_payload(&cpio)),
        ("bare cpio", cpio.clone()),
    ];
    for (name, payload) in payloads {
        let tmp = write_dmg_to_file(&build_test_dmg_with_payload(&payload));
        let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
        let mut fs = pipeline.open_filesystem().unwrap();
        let mut pkg = fs.open_pkg_streaming("/test.pkg").unwrap();

        let archive = fs.open_payload(&mut pkg, "").unwrap();
        assert_eq!(archive.cpio_data(), &cpio[..], "{name}: in memory");
        assert_eq!(
            archive.extract_file("usr/hello.txt").unwrap(),
            b"Hello from CPIO!\n",
            "{name}: in memory"
        );

        let mut streamed = fs.open_payload_streaming(&mut pkg, "").unwrap();
        assert_eq!(
            streamed.decompressed_size(),
            cpio.len() as u64,
            "{name}: streamed"
        );
        assert_eq!(
            streamed.extract_file("usr/hello.txt").unwrap(),
            b"Hello from CPIO!\n",
            "{name}: streamed"
        );
    }
}

/// The payload and output limits hold for every encoding. Gzip declares no
/// size, so it is refused part-way and reports `limit + 1`; the others report
/// what they declare or measure.
#[test]
fn test_payload_limits_for_every_encoding() {
    let cpio = test_cpio();
    let size = cpio.len() as u64;
    let limit = 16;
    assert!(size > limit);
    let expected = [
        ("pbzx", pbzx_payload(&cpio), size),
        ("gzip", gzip_payload(&cpio), limit + 1),
        ("bare cpio", cpio.clone(), size),
    ];
    for (name, payload, reported) in expected {
        let tmp = write_dmg_to_file(&build_test_dmg_with_payload(&payload));
        let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
        let mut fs = pipeline.open_filesystem().unwrap();
        let mut pkg = fs.open_pkg_streaming("/test.pkg").unwrap();

        let Err(err) = dpp::open_payload(&mut pkg, "", Some(limit)) else {
            panic!("{name}: a payload over the limit must be refused in memory");
        };
        assert_eq!(err.limit_exceeded(), Some((reported, limit)), "{name}");

        let Err(err) = dpp::open_payload_streaming(&mut pkg, "", Some(limit)) else {
            panic!("{name}: a payload over the output limit must be refused streaming");
        };
        assert_eq!(err.limit_exceeded(), Some((reported, limit)), "{name}");
    }
}

#[test]
fn test_open_pkg_with_mode_both_sources() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    for mode in [dpp::ExtractMode::InMemory, dpp::ExtractMode::TempFile] {
        let mut pkg = fs.open_pkg_with_mode("/test.pkg", mode).unwrap();
        assert_eq!(pkg.components(), vec![String::new()]);
        assert_eq!(pkg.xar().max_file_size(), Some(dpp::DEFAULT_MAX_IN_MEMORY));
        assert!(fs.open_payload(&mut pkg, "").is_ok());
    }
}

#[test]
fn test_limits_none_is_unbounded() {
    let tmp = write_test_dmg_to_file();
    let mut pipeline = dpp::DmgPipeline::open_with_limits(tmp.path(), dpp::Limits::none()).unwrap();
    assert_eq!(pipeline.limits(), dpp::Limits::none());
    let mut fs = pipeline
        .open_filesystem_with_mode(dpp::ExtractMode::InMemory)
        .unwrap();
    let mut pkg = fs.open_pkg("/test.pkg").unwrap();
    assert!(fs.open_payload(&mut pkg, "").is_ok());
}

/// Requires ../tests/kdk.dmg. The KDK payload decompresses to 3.98 GiB: over
/// the 2 GiB default, so it needs streaming or a raised limit.
#[test]
#[ignore]
fn test_limits_kdk_payload() {
    let path = "../tests/kdk.dmg";
    let pkg_path = "/KernelDebugKit.pkg";

    let mut pipeline = dpp::DmgPipeline::open(path).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    let mut pkg = fs.open_pkg_streaming(pkg_path).unwrap();
    let component = pkg
        .components()
        .into_iter()
        .find(|c| c == "KDK.pkg")
        .expect("KDK component");

    // Default limit: refused before decompressing.
    let Err(err) = fs.open_payload(&mut pkg, &component) else {
        panic!("the KDK payload exceeds the 2 GiB default");
    };
    assert_eq!(
        err.limit_exceeded().map(|(_, l)| l),
        Some(dpp::DEFAULT_MAX_PAYLOAD)
    );

    // Streaming works under the defaults.
    let mut streamed = fs.open_payload_streaming(&mut pkg, &component).unwrap();
    assert!(streamed.decompressed_size() > dpp::DEFAULT_MAX_PAYLOAD);
    let streamed_entries = streamed.list().unwrap().len();
    assert!(streamed_entries > 0);
    drop(streamed);

    // In memory with an explicit 6 GiB limit.
    let limits = dpp::Limits::default().with_payload(Some(6 << 30));
    let archive =
        dpp::pipeline::extract_pkg_payload_with_limits(path, pkg_path, &component, limits).unwrap();
    assert_eq!(archive.list().unwrap().len(), streamed_entries);
}

/// Requires ../tests/SF-Pro.dmg, Apple's SF Pro fonts image
/// (https://devimages-cdn.apple.com/design/resources/download/SF-Pro.dmg).
/// Its package carries a gzip-compressed CPIO payload, not PBZX, which failed
/// with "Invalid PBZX magic" before gzip was supported.
///
/// The image tested was 220,271,104 bytes, sha256 0ad8ad17...ad6ed (Apple
/// last modified it on 2026-12-03). Its payload decodes to 49 entries, 47 of
/// them files, 324,991,020 bytes of file data in all, under `Library/Fonts`.
/// The assertions are loose enough to survive Apple replacing the fonts.
#[test]
#[ignore]
fn test_sf_pro_gzip_payload() {
    let path = "../tests/SF-Pro.dmg";
    let pkg_path = "/SFProFonts.pkg";
    let component = "SFProFontsPackage.pkg";

    let mut pipeline = dpp::DmgPipeline::open(path).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    let mut pkg = fs.open_pkg_streaming(pkg_path).unwrap();
    assert!(pkg.components().iter().any(|c| c == component));

    // The point of the fixture: a payload that is gzip, not PBZX. If Apple
    // switches the format, this stops covering gzip and should be replaced.
    assert_eq!(
        &pkg.payload(component).unwrap()[..2],
        &[0x1f, 0x8b],
        "SF Pro's payload is no longer gzip"
    );

    let files_of = |entries: Vec<pbzx::FileEntry>| -> Vec<(String, u64)> {
        entries
            .into_iter()
            .filter(|e| !e.is_dir)
            .map(|e| (e.path, e.size))
            .collect()
    };

    // Streaming.
    let mut streamed = fs.open_payload_streaming(&mut pkg, component).unwrap();
    let cpio_size = streamed.decompressed_size();
    let streamed_files = files_of(streamed.list().unwrap());
    drop(streamed);
    assert!(streamed_files.len() >= 40, "{}", streamed_files.len());
    assert!(
        streamed_files
            .iter()
            .all(|(path, _)| path.trim_start_matches("./").starts_with("Library/Fonts/")),
        "{streamed_files:?}"
    );

    // In memory, under the default limit: the same entries.
    let archive = fs.open_payload(&mut pkg, component).unwrap();
    assert_eq!(archive.cpio_data().len() as u64, cpio_size);
    assert_eq!(files_of(archive.list().unwrap()), streamed_files);
    drop(archive);

    // The limit is exact on real data: one byte under is refused, the exact
    // size is accepted.
    let open_with = |limit: u64| {
        let limits = dpp::Limits::default().with_payload(Some(limit));
        let mut pipeline = dpp::DmgPipeline::open_with_limits(path, limits).unwrap();
        let mut fs = pipeline.open_filesystem().unwrap();
        let mut pkg = fs.open_pkg_streaming(pkg_path).unwrap();
        fs.open_payload(&mut pkg, component)
            .map(|a| a.cpio_data().len())
    };
    let Err(err) = open_with(cpio_size - 1) else {
        panic!("a limit one byte under the payload must refuse it");
    };
    assert_eq!(err.limit_exceeded(), Some((cpio_size, cpio_size - 1)));
    assert_eq!(open_with(cpio_size).unwrap() as u64, cpio_size);
}

/// `overwrite` replaces what was in the destination before, so extracting
/// twice into one directory works.
#[test]
fn test_extract_overwrite_replaces_existing() {
    let tmp = hfs_dmg(&[("one", b"from the image")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let out = tempfile::tempdir().unwrap();
    std::fs::write(out.path().join("one"), b"already here, and longer").unwrap();
    let options = dpp::ExtractOptions::default().overwrite(true);
    for _ in 0..2 {
        let stats = fs.extract_path_with("/", out.path(), options).unwrap();
        assert_eq!(stats.files, 1);
        assert_eq!(
            std::fs::read(out.path().join("one")).unwrap(),
            b"from the image"
        );
    }
}

/// `overwrite` never writes through a symlink at a file's destination.
#[cfg(unix)]
#[test]
fn test_extract_overwrite_refuses_symlink() {
    let tmp = hfs_dmg(&[("one", b"from the image")]);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let out = tempfile::tempdir().unwrap();
    let target = out.path().join("outside");
    std::fs::write(&target, b"untouched").unwrap();
    let dest = out.path().join("dest");
    std::fs::create_dir(&dest).unwrap();
    std::os::unix::fs::symlink(&target, dest.join("one")).unwrap();

    let options = dpp::ExtractOptions::default().overwrite(true);
    let err = fs.extract_path_with("/", &dest, options).unwrap_err();
    assert!(matches!(err, dpp::DppError::InvalidPath(_)), "{err:?}");
    assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
}

const IOS_CRYPTEX: &str = "../tests/cryptex-ios16.5-appos.dmg";
const MACOS_CRYPTEX: &str = "../tests/cryptex-macos14.6-appos.dmg";

/// A raw APFS container (an app cryptex) wrapped in a UDIF DMG, since the
/// pipeline opens only UDIF.
fn cryptex_dmg(raw: &str) -> tempfile::NamedTempFile {
    let raw = std::fs::read(raw).unwrap();
    let mut dmg = Vec::new();
    {
        let mut writer = udif::DmgWriter::new(std::io::Cursor::new(&mut dmg))
            .compression(udif::CompressionMethod::Raw)
            .skip_checksums(true);
        writer.add_partition("Apple_APFS", &raw).unwrap();
        writer.finish().unwrap();
    }
    write_dmg_to_file(&dmg)
}

/// The seal setting reaches APFS volumes opened from the pipeline, using the
/// iOS 16.5 app cryptex wrapped in a DMG. A resource fork's stored bytes
/// have no hashes of their own, so they read only with verification off.
/// Requires ../tests/cryptex-ios16.5-appos.dmg (a raw APFS container).
#[test]
#[ignore]
fn test_apfs_sealed_verify_seal_flag() {
    let tmp = cryptex_dmg(IOS_CRYPTEX);

    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    assert!(pipeline.verify_seal());
    let mut apfs = pipeline.open_apfs().unwrap();
    assert!(apfs.verify_seal());
    let path = apfs
        .walk()
        .unwrap()
        .into_iter()
        .filter(|e| e.entry.kind == apfs::EntryKind::File)
        .map(|e| e.path_str().unwrap())
        .find(|p| {
            apfs.stat(p)
                .unwrap()
                .compression
                .is_some_and(|h| h.compression_type == 14)
        })
        .unwrap();
    assert!(apfs.get_xattr(&path, "com.apple.ResourceFork").is_err());
    apfs.set_verify_seal(false);
    assert!(
        apfs.get_xattr(&path, "com.apple.ResourceFork")
            .unwrap()
            .is_some()
    );

    pipeline.set_verify_seal(false);
    let mut apfs = pipeline.open_apfs().unwrap();
    assert!(!apfs.verify_seal());
    assert!(
        apfs.get_xattr(&path, "com.apple.ResourceFork")
            .unwrap()
            .is_some()
    );
}

/// Extract a whole cryptex through the pipeline, seal verification on, and
/// compare every file byte for byte with what `apfs` reads from the raw
/// container. LZBITMAP files (decmpfs 13 and 14) must all be among them.
/// Returns (files extracted, LZBITMAP files).
fn extract_cryptex_matches_apfs(raw: &str) -> (u64, usize) {
    let mut direct = {
        let mut reader = std::io::BufReader::new(std::fs::File::open(raw).unwrap());
        let index = apfs::ApfsVolume::volumes(&mut reader).unwrap()[0].index;
        apfs::ApfsVolume::open_volume(reader, index).unwrap()
    };
    assert!(direct.verify_seal());
    let files: Vec<String> = direct
        .walk()
        .unwrap()
        .into_iter()
        .filter(|e| e.entry.kind == apfs::EntryKind::File)
        .map(|e| e.path_str().unwrap())
        .collect();

    let tmp = cryptex_dmg(raw);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();
    let out = tempfile::tempdir().unwrap();
    let stats = fs.extract_all(out.path()).unwrap();
    assert_eq!(stats.files, files.len() as u64);

    let mut lzbitmap = 0;
    for path in &files {
        let expected = direct.read_file(path).unwrap();
        let host = out.path().join(host_name(path.trim_start_matches('/')));
        let extracted = std::fs::read(&host).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(extracted == expected, "{path}: extracted bytes differ");
        let stat = direct.stat(path).unwrap();
        if stat
            .compression
            .is_some_and(|h| matches!(h.compression_type, 13 | 14))
        {
            lzbitmap += 1;
        }
    }
    eprintln!(
        "{raw}: {} files extracted, {lzbitmap} LZBITMAP",
        stats.files
    );
    (stats.files, lzbitmap)
}

/// Requires ../tests/cryptex-ios16.5-appos.dmg (a raw APFS container).
#[test]
#[ignore]
fn test_extract_ios_cryptex_matches_apfs() {
    assert_eq!(extract_cryptex_matches_apfs(IOS_CRYPTEX), (884, 564));
}

/// Requires ../tests/cryptex-macos14.6-appos.dmg (a raw APFS container).
#[test]
#[ignore]
fn test_extract_macos_cryptex_matches_apfs() {
    assert_eq!(extract_cryptex_matches_apfs(MACOS_CRYPTEX), (2326, 1298));
}

/// A file whose extents end before its size must fail extraction, not pass
/// as complete, and must not be left behind short.
#[test]
fn test_extract_refuses_a_short_file() {
    let mut builder = hfsplus::testutil::HfsPlusImageBuilder::new();
    builder.add_file("ok", b"complete", 0o644);
    builder.add_file_with_declared_size("short", &[7u8; 4096], 0o644, 3 * 4096);
    let hfs_image = builder.build();
    let mut dmg_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut dmg_bytes);
        let mut writer = udif::DmgWriter::new(cursor)
            .compression(udif::CompressionMethod::Raw)
            .skip_checksums(true);
        writer.add_partition("Apple_HFSX", &hfs_image).unwrap();
        writer.finish().unwrap();
    }
    let tmp = write_dmg_to_file(&dmg_bytes);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let out = tempfile::tempdir().unwrap();
    let err = fs.extract_all(out.path()).unwrap_err();
    assert!(
        matches!(
            err,
            dpp::DppError::Hfs(hfsplus::HfsPlusError::CorruptedData(_))
        ),
        "{err:?}"
    );
    assert!(
        !out.path().join("short").exists(),
        "no short file left behind"
    );
}

#[test]
fn test_extract_invalid_utf16_names_stay_distinct() {
    let mut builder = hfsplus::testutil::HfsPlusImageBuilder::new();
    builder
        .add_file_utf16(&[0x0061, 0xD800], b"bad1", 0o644)
        .add_file_utf16(&[0x0061, 0xD801], b"bad2", 0o644)
        .add_file(r"a\u{d800}", b"escaped", 0o644);
    let hfs_image = builder.build();

    let mut dmg_bytes = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut dmg_bytes);
        let mut writer = udif::DmgWriter::new(cursor)
            .compression(udif::CompressionMethod::Raw)
            .skip_checksums(true);
        writer.add_partition("Apple_HFSX", &hfs_image).unwrap();
        writer.finish().unwrap();
    }
    let tmp = write_dmg_to_file(&dmg_bytes);
    let mut pipeline = dpp::DmgPipeline::open(tmp.path()).unwrap();
    let mut fs = pipeline.open_filesystem().unwrap();

    let out = tempfile::tempdir().unwrap();
    let stats = fs.extract_all(out.path()).unwrap();
    assert_eq!(stats.files, 3);
    assert_eq!(
        std::fs::read(out.path().join(host_name(r"a\u{d800}"))).unwrap(),
        b"bad1"
    );
    assert_eq!(
        std::fs::read(out.path().join(host_name(r"a\u{d801}"))).unwrap(),
        b"bad2"
    );
    assert_eq!(
        std::fs::read(out.path().join(host_name(r"a\\u{d800}"))).unwrap(),
        b"escaped"
    );
}
