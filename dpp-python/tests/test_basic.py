"""Basic tests for the dpp Python bindings.

These tests verify the module loads correctly and classes are accessible.
Tests that require DMG fixtures are skipped if no fixture is available.
"""

import os
import pytest

import dpp


# ── Module-level tests ──────────────────────────────────────────────────


def test_module_imports():
    """All public names should be importable."""
    assert hasattr(dpp, "open")
    assert hasattr(dpp, "find_packages")
    assert hasattr(dpp, "extract_pkg_payload")
    assert hasattr(dpp, "DmgPipeline")
    assert hasattr(dpp, "FilesystemHandle")
    assert hasattr(dpp, "DmgArchive")
    assert hasattr(dpp, "DmgBuilder")
    assert hasattr(dpp, "PkgReader")
    assert hasattr(dpp, "XarArchive")
    assert hasattr(dpp, "Archive")
    assert hasattr(dpp, "CpioBuilder")
    assert hasattr(dpp, "PbzxWriter")
    assert hasattr(dpp, "HfsVolume")
    assert hasattr(dpp, "ApfsVolume")


def test_data_types_importable():
    """Data types should be importable."""
    assert hasattr(dpp, "Xattr")
    assert hasattr(dpp, "PartitionInfo")
    assert hasattr(dpp, "DirEntry")
    assert hasattr(dpp, "FileStat")
    assert hasattr(dpp, "VolumeInfo")
    assert hasattr(dpp, "WalkEntry")
    assert hasattr(dpp, "FileEntry")
    assert hasattr(dpp, "CompressionInfo")
    assert hasattr(dpp, "DmgStats")
    assert hasattr(dpp, "XarFile")
    assert hasattr(dpp, "ChunkInfo")
    assert hasattr(dpp, "ArchiveStats")
    assert hasattr(dpp, "ExtractStats")


def test_exceptions_importable():
    """Exception types should be importable and form a hierarchy."""
    assert issubclass(dpp.IoError, dpp.DppError)
    assert issubclass(dpp.InvalidFormatError, dpp.DppError)
    assert issubclass(dpp.FileNotFoundError, dpp.DppError)
    assert issubclass(dpp.DecompressionError, dpp.DppError)
    assert issubclass(dpp.UnsupportedError, dpp.DppError)
    assert issubclass(dpp.LimitExceededError, dpp.DppError)
    assert issubclass(dpp.DppError, Exception)


# ── Error handling tests ────────────────────────────────────────────────


def test_open_nonexistent_file():
    """Opening a nonexistent file should raise IoError."""
    with pytest.raises(dpp.IoError):
        dpp.open("/nonexistent/path/to/file.dmg")


def test_open_invalid_dmg(tmp_path):
    """Opening an invalid DMG should raise InvalidFormatError."""
    bad_dmg = tmp_path / "bad.dmg"
    bad_dmg.write_bytes(b"this is not a dmg file at all")
    with pytest.raises((dpp.InvalidFormatError, dpp.IoError)):
        dpp.open(str(bad_dmg))


def test_dmg_archive_nonexistent():
    """DmgArchive.open on nonexistent file should raise IoError."""
    with pytest.raises(dpp.IoError):
        dpp.DmgArchive.open("/nonexistent/path.dmg")


# ── CpioBuilder tests ──────────────────────────────────────────────────


def test_cpio_builder_basic():
    """CpioBuilder should create valid CPIO archives."""
    cpio = dpp.CpioBuilder()
    cpio.add_directory(".", mode=0o755)
    cpio.add_directory("./usr", mode=0o755)
    cpio.add_directory("./usr/bin", mode=0o755)
    cpio.add_file("./usr/bin/hello", b"#!/bin/sh\necho hello\n", mode=0o755)
    data = cpio.finish()

    assert isinstance(data, bytes)
    assert len(data) > 0
    # CPIO magic: "070701"
    assert data[:6] == b"070701"


def test_cpio_builder_symlink():
    """CpioBuilder should support symlinks."""
    cpio = dpp.CpioBuilder()
    cpio.add_directory(".", mode=0o755)
    cpio.add_file("./target", b"content", mode=0o644)
    cpio.add_symlink("./link", "./target", mode=0o777)
    data = cpio.finish()

    assert isinstance(data, bytes)
    assert len(data) > 0


def test_cpio_builder_repr():
    """CpioBuilder repr should indicate state."""
    cpio = dpp.CpioBuilder()
    assert "CpioBuilder" in repr(cpio)
    cpio.finish()
    assert "finished" in repr(cpio)


def test_cpio_builder_double_finish():
    """Finishing a CpioBuilder twice should raise."""
    cpio = dpp.CpioBuilder()
    cpio.finish()
    with pytest.raises(RuntimeError):
        cpio.finish()


# ── Archive extraction tests ──────────────────────────────────────────


def _make_test_archive():
    """Build a small CPIO archive for testing extraction."""
    cpio = dpp.CpioBuilder()
    cpio.add_directory(".", mode=0o755)
    cpio.add_directory("./usr", mode=0o755)
    cpio.add_directory("./usr/bin", mode=0o755)
    cpio.add_file("./usr/bin/hello", b"#!/bin/sh\necho hello\n", mode=0o755)
    cpio.add_file("./usr/bin/world", b"#!/bin/sh\necho world\n", mode=0o755)
    cpio.add_directory("./etc", mode=0o755)
    cpio.add_file("./etc/config", b"key=value\n", mode=0o644)
    data = cpio.finish()
    return dpp.Archive.from_cpio(data)


def test_archive_extract_all_returns_stats(tmp_path):
    """extract_all should return ExtractStats with correct counts."""
    archive = _make_test_archive()
    stats = archive.extract_all(str(tmp_path))
    assert isinstance(stats, dpp.ExtractStats)
    assert stats.files > 0
    assert stats.bytes > 0
    assert stats.dirs > 0
    assert "ExtractStats" in repr(stats)


def test_archive_extract_path(tmp_path):
    """extract_path should extract only files under the given base path."""
    archive = _make_test_archive()
    stats = archive.extract_path("./usr/bin", str(tmp_path))
    assert isinstance(stats, dpp.ExtractStats)
    assert stats.files >= 1
    assert stats.bytes > 0


# ── DmgBuilder tests ───────────────────────────────────────────────────


def test_dmg_builder_repr():
    """DmgBuilder repr should show compression and partition count."""
    builder = dpp.DmgBuilder()
    assert "DmgBuilder" in repr(builder)
    assert "zlib" in repr(builder)


def test_dmg_builder_compression_property():
    """DmgBuilder compression should be gettable/settable."""
    builder = dpp.DmgBuilder()
    assert builder.compression == "zlib"

    builder.compression = "bzip2"
    assert builder.compression == "bzip2"

    builder.compression = "raw"
    assert builder.compression == "raw"

    builder.compression = "lzfse"
    assert builder.compression == "lzfse"


def test_dmg_builder_invalid_compression():
    """DmgBuilder should reject invalid compression methods."""
    builder = dpp.DmgBuilder()
    with pytest.raises(ValueError):
        builder.compression = "invalid"


def test_dmg_builder_roundtrip(tmp_path):
    """Build a DMG and verify it can be opened."""
    dmg_path = str(tmp_path / "test.dmg")

    # Create a simple partition with some data
    partition_data = b"\x00" * 4096
    builder = dpp.DmgBuilder()
    builder.compression = "zlib"
    builder.add_partition("test partition", partition_data)
    builder.build(dmg_path)

    assert os.path.exists(dmg_path)

    # Verify we can open it
    with dpp.DmgArchive.open(dmg_path) as archive:
        parts = archive.partitions
        assert len(parts) >= 1

        stats = archive.stats
        assert stats.partition_count >= 1

        info = archive.compression_info
        assert isinstance(info, dpp.CompressionInfo)


# ── Context manager tests ──────────────────────────────────────────────


def test_pipeline_context_manager_repr():
    """DmgPipeline should show open/closed state."""
    # Can't test with real DMG, but we can test the error path
    with pytest.raises(dpp.IoError):
        with dpp.open("/nonexistent.dmg") as dmg:
            pass


def test_dmg_archive_context_manager(tmp_path):
    """DmgArchive context manager should close on exit."""
    dmg_path = str(tmp_path / "test.dmg")
    builder = dpp.DmgBuilder()
    builder.add_partition("test", b"\x00" * 512)
    builder.build(dmg_path)

    archive = dpp.DmgArchive.open(dmg_path)
    assert "open" in repr(archive)
    archive.__exit__(None, None, None)
    assert "closed" in repr(archive)


# ── Size limits ─────────────────────────────────────────────────────────


def test_default_limits_exposed():
    """The default limits are module constants."""
    assert dpp.DEFAULT_MAX_IN_MEMORY == 4 << 30
    assert dpp.DEFAULT_MAX_PAYLOAD == 2 << 30


def _write_pbzx(path, content):
    cpio = dpp.CpioBuilder()
    cpio.add_file("./blob", content, mode=0o644)
    writer = dpp.PbzxWriter(str(path), compression_level=0)
    writer.write_cpio(cpio.finish())
    writer.finish()


def test_pbzx_open_max_size(tmp_path):
    """Archive.open refuses a payload over max_size before decompressing."""
    path = tmp_path / "payload.pbzx"
    _write_pbzx(path, b"x" * 65536)

    with pytest.raises(dpp.LimitExceededError):
        dpp.Archive.open(str(path), max_size=1024)

    # The default and no limit both read it.
    assert any(f.path == "./blob" for f in dpp.Archive.open(str(path)).list())
    assert dpp.Archive.open(str(path), max_size=None).list()


def test_dmg_archive_max_in_memory(tmp_path):
    """DmgArchive.open bounds partitions extracted into memory."""
    dmg_path = str(tmp_path / "test.dmg")
    builder = dpp.DmgBuilder()
    builder.add_partition("test", b"\x00" * 8192)
    builder.build(dmg_path)

    with dpp.DmgArchive.open(dmg_path, max_in_memory=1024) as archive:
        part = archive.partitions[0]
        with pytest.raises(dpp.LimitExceededError):
            archive.extract_partition(part.id)

        # Streaming to a file is not bounded by the in-memory limit.
        out = tmp_path / "part.bin"
        archive.extract_partition_to(part.id, str(out))
        assert out.stat().st_size >= 8192

    with dpp.DmgArchive.open(dmg_path, max_in_memory=None) as archive:
        assert len(archive.extract_partition(archive.partitions[0].id)) >= 8192


def test_limit_exceeded_is_a_dpp_error(tmp_path):
    """LimitExceededError is catchable as DppError."""
    path = tmp_path / "payload.pbzx"
    _write_pbzx(path, b"y" * 4096)
    with pytest.raises(dpp.DppError):
        dpp.Archive.open(str(path), max_size=16)


def test_limit_keywords_accepted():
    """Every entry point takes its limit keyword, including None."""
    for call in (
        lambda: dpp.open("/nonexistent.dmg", max_in_memory=None, max_payload=None),
        lambda: dpp.open("/nonexistent.dmg", max_in_memory=1 << 20),
        lambda: dpp.find_packages("/nonexistent.dmg", max_in_memory=None),
        lambda: dpp.extract_pkg_payload(
            "/nonexistent.dmg", "/a.pkg", "", max_in_memory=None, max_payload=6 << 30
        ),
        lambda: dpp.DmgArchive.open("/nonexistent.dmg", max_in_memory=None),
        lambda: dpp.HfsVolume.open("/nonexistent.img", max_in_memory=None),
        lambda: dpp.ApfsVolume.open("/nonexistent.img", max_in_memory=1 << 30),
        lambda: dpp.ApfsVolume.open("/nonexistent.img", verify_seal=False),
        lambda: dpp.open("/nonexistent.dmg", verify_seal=False),
        lambda: dpp.DmgPipeline("/nonexistent.dmg", verify_seal=False),
        lambda: dpp.XarArchive.open("/nonexistent.xar", max_file_size=None),
        lambda: dpp.Archive.open("/nonexistent.pbzx", max_size=None),
    ):
        with pytest.raises(dpp.IoError):
            call()


# ── DMG fixture-based tests (skipped if no fixture) ────────────────────

DMG_FIXTURE = os.environ.get("DPP_TEST_DMG")


@pytest.mark.skipif(DMG_FIXTURE is None, reason="DPP_TEST_DMG not set")
def test_pipeline_open_and_list():
    """Open a real DMG and list partitions."""
    with dpp.open(DMG_FIXTURE) as dmg:
        parts = dmg.partitions
        assert len(parts) > 0
        for p in parts:
            assert isinstance(p, dpp.PartitionInfo)
            assert isinstance(p.name, str)
            assert isinstance(p.size, int)


@pytest.mark.skipif(DMG_FIXTURE is None, reason="DPP_TEST_DMG not set")
def test_pipeline_filesystem():
    """Open a real DMG filesystem and list root."""
    with dpp.open(DMG_FIXTURE) as dmg:
        with dmg.filesystem() as fs:
            assert fs.fs_type in ("hfsplus", "apfs")
            entries = fs.list_directory("/")
            assert len(entries) > 0
            for e in entries:
                assert isinstance(e, dpp.DirEntry)
                assert isinstance(e.name, str)
                assert isinstance(e.id, int)
                assert isinstance(e.display_name, str)
                assert isinstance(e.raw_name, bytes)
                assert e.kind in ("file", "directory", "symlink")


@pytest.mark.skipif(DMG_FIXTURE is None, reason="DPP_TEST_DMG not set")
def test_pipeline_walk():
    """Walk a DMG filesystem."""
    with dpp.open(DMG_FIXTURE) as dmg:
        with dmg.filesystem() as fs:
            entries = fs.walk()
            assert len(entries) > 0
            for e in entries:
                assert isinstance(e, dpp.WalkEntry)
                assert isinstance(e.path, str)
                assert isinstance(e.display_path, str)


@pytest.mark.skipif(DMG_FIXTURE is None, reason="DPP_TEST_DMG not set")
def test_pipeline_xattrs_and_compression():
    """List extended attributes and read one back.

    Compression machinery is reported, not hidden, so a caller replicating
    metadata can skip it: read_file has already applied it.
    """
    with dpp.open(DMG_FIXTURE) as dmg:
        with dmg.filesystem() as fs:
            files = [e for e in fs.walk() if e.kind == "file"]
            assert files, "fixture has no files"

            # Capped: a fixture can hold thousands of files, and each one costs
            # a B-tree walk per attribute.
            for entry in files[:50]:
                attrs = fs.list_xattrs(entry.path)
                for a in attrs:
                    assert isinstance(a, dpp.Xattr)
                    assert isinstance(a.name, str)
                    assert a.kind in ("user", "compression")
                    assert fs.get_xattr(entry.path, a.name) is not None

                stat = fs.stat(entry.path)
                if stat.compression_type is not None:
                    # A compressed file must advertise the header attribute as
                    # machinery, since that is what resolved it.
                    kinds = {a.name: a.kind for a in attrs}
                    assert kinds.get("com.apple.decmpfs") == "compression"

            assert fs.get_xattr(files[0].path, "com.apple.nonexistent") is None


def test_hfs_volume_has_volume_name():
    assert callable(getattr(dpp.HfsVolume, "volume_name", None))


def test_raw_name_and_by_id_api_surface():
    """By-ID methods and raw/display entry properties are exposed."""
    for cls in (dpp.FilesystemHandle, dpp.HfsVolume, dpp.ApfsVolume):
        for method in ("list_directory_by_id", "read_file_by_id", "stat_by_id"):
            assert callable(getattr(cls, method, None))
    for prop in ("name", "display_name", "raw_name", "id", "kind", "size"):
        assert hasattr(dpp.DirEntry, prop)
        assert hasattr(dpp.WalkEntry, prop)
    for prop in ("path", "display_path"):
        assert hasattr(dpp.WalkEntry, prop)


HFS_FIXTURE = os.environ.get("DPP_TEST_HFS")


@pytest.mark.skipif(HFS_FIXTURE is None, reason="DPP_TEST_HFS not set")
def test_hfs_volume_name_and_walk_paths():
    """Read the volume name of a raw HFS+ image; walk paths read back."""
    with dpp.HfsVolume.open(HFS_FIXTURE) as vol:
        name = vol.volume_name()
        assert isinstance(name, str) and name
        for entry in vol.walk()[:50]:
            assert vol.exists(entry.path)


CRYPTEX_FIXTURE = os.path.join(
    os.path.dirname(__file__), "..", "..", "tests", "cryptex-ios16.5-appos.dmg"
)


@pytest.mark.skipif(not os.path.exists(CRYPTEX_FIXTURE), reason="no sealed APFS fixture")
def test_apfs_verify_seal(tmp_path):
    """A tampered sealed catalog fails by default and lists with verify_seal=False."""
    with open(CRYPTEX_FIXTURE, "rb") as f:
        image = bytearray(f.read())
    image[21 * 4096 + 2048] ^= 1  # the catalog root, hashed in the seal
    path = tmp_path / "tampered.raw"
    path.write_bytes(bytes(image))

    with dpp.ApfsVolume.open(str(path)) as vol:
        with pytest.raises(dpp.DppError):
            vol.list_directory("/")
    with dpp.ApfsVolume.open(str(path), verify_seal=False) as vol:
        assert vol.list_directory("/")


CRYPTEX_DMG_FIXTURE = os.environ.get("DPP_TEST_CRYPTEX")


@pytest.mark.skipif(
    CRYPTEX_DMG_FIXTURE is None,
    reason="DPP_TEST_CRYPTEX not set (path to cryptex-ios16.5-appos.dmg)",
)
def test_pipeline_reads_lzbitmap_file(tmp_path):
    """An LZBITMAP (decmpfs type 14) file reads through the pipeline, sealed.

    The raw cryptex is wrapped in a UDIF DMG, since the pipeline opens only
    UDIF. The file is a signed fat Mach-O whose page hashes the apfs oracle
    test checks, so the pinned digest is of verified bytes.
    """
    import hashlib

    with open(CRYPTEX_DMG_FIXTURE, "rb") as f:
        raw = f.read()
    dmg_path = str(tmp_path / "cryptex.dmg")
    builder = dpp.DmgBuilder()
    builder.compression = "raw"
    builder.add_partition("Apple_APFS", raw)
    builder.build(dmg_path)

    path = "/usr/libexec/com.apple.Safari.History"
    with dpp.open(dmg_path) as dmg:
        with dmg.filesystem() as fs:
            assert fs.fs_type == "apfs"
            assert fs.stat(path).compression_type == 14
            data = fs.read_file(path)
    assert len(data) == 137696
    assert (
        hashlib.sha256(data).hexdigest()
        == "162dfe11e50ebf997e4aad69a193fde472faf4670206919b23907eb2e5a252a5"
    )


# ── Apple Archive ───────────────────────────────────────────────────────


def _aa_entry(fields, blobs=b""):
    """An AA01 entry: magic, u16 LE header size, fields, blobs."""
    return b"AA01" + (6 + len(fields)).to_bytes(2, "little") + fields + blobs


def _aa_file(path, data, sha256):
    p = path.encode()
    fields = b"TYP1F" + b"PATP" + len(p).to_bytes(2, "little") + p
    fields += b"SH2H" + sha256 + b"DATA" + len(data).to_bytes(2, "little")
    return _aa_entry(fields, data)


def _write_aar(tmp_path, *entries):
    path = tmp_path / "synthetic.aar"
    path.write_bytes(b"".join(entries))
    return str(path)


def test_apple_archive_synthetic(tmp_path):
    """Extraction verifies digests, refuses to overwrite, counts symlinks."""
    import hashlib

    good = hashlib.sha256(b"abc").digest()
    link = _aa_entry(b"TYP1L" + b"PATP\x04\x00link")
    path = _write_aar(tmp_path, _aa_file("a", b"abc", good), link)
    with dpp.AppleArchive.open(path) as aar:
        assert aar.codec is None
        assert aar.magic == "AA01"
        assert [e.path for e in aar.list()] == ["a", "link"]
        assert aar.list_lines()[1] == "L PAT=link"
        assert aar.extract_file("a") == b"abc"
        out = tmp_path / "out"
        stats = aar.extract_all(str(out))
        assert (stats.files, stats.symlinks_skipped) == (1, 1)
        assert not (out / "link").exists()
        with pytest.raises(dpp.InvalidFormatError):
            aar.extract_all(str(out))
        assert aar.extract_all(str(out), overwrite=True).files == 1

    bad = _write_aar(tmp_path, _aa_file("bad", b"abd", good))
    with dpp.AppleArchive.open(bad) as aar:
        with pytest.raises(dpp.InvalidFormatError, match="bad"):
            aar.extract_all(str(tmp_path / "bad-out"))
    assert not (tmp_path / "bad-out" / "bad").exists()


def test_apple_archive_max_size(tmp_path):
    import hashlib

    path = _write_aar(tmp_path, _aa_file("a", b"abc", hashlib.sha256(b"abc").digest()))
    with dpp.AppleArchive.open(path, max_size=2) as aar:
        with pytest.raises(dpp.LimitExceededError):
            aar.extract_file("a")


APPLE_ARCHIVE_FIXTURE = os.environ.get("DPP_TEST_APPLE_ARCHIVE")


@pytest.mark.skipif(
    APPLE_ARCHIVE_FIXTURE is None,
    reason="DPP_TEST_APPLE_ARCHIVE not set (path to tests/apple-archive)",
)
def test_apple_archive_fixtures(tmp_path):
    """list_lines matches `aa list -v`; extraction reproduces src.sha256."""
    import hashlib

    root = APPLE_ARCHIVE_FIXTURE
    with open(os.path.join(root, "src.sha256")) as f:
        want = {
            line.split("  ", 1)[1].strip().removeprefix("./"): line.split("  ", 1)[0]
            for line in f
        }
    for name in ["default", "raw", "lzma", "lzfse", "lzbitmap", "zlib", "lz4"]:
        with dpp.AppleArchive.open(os.path.join(root, f"{name}.aar")) as aar:
            with open(os.path.join(root, "list", f"{name}.txt")) as f:
                assert aar.list_lines() == f.read().splitlines(), name
            out = tmp_path / name
            stats = aar.extract_all(str(out))
            assert stats.symlinks_skipped == 2
            assert stats.files == len(want)
            for rel, digest in want.items():
                assert hashlib.sha256((out / rel).read_bytes()).hexdigest() == digest

    with dpp.AppleArchive.open(os.path.join(root, "ota", "payload.005")) as aar:
        assert (aar.codec, aar.magic) == ("lzma", "YAA1")
        with open(os.path.join(root, "ota", "payload.005.list.txt")) as f:
            assert aar.list_lines() == f.read().splitlines()

    with pytest.raises(dpp.UnsupportedError):
        dpp.AppleArchive.open(os.path.join(root, "aea", "key.aea"))
