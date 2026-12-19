//! Every `pbz?` codec against Apple's own `aa archive` output.
//!
//! `tests/apple-archive/` is gitignored (see its README), so these are
//! `#[ignore]`d: `cargo test -p pbzx -- --ignored`. `<codec>.aar` holds the
//! same tree archived with each codec, and `raw.aar` is the bare `AA01`
//! stream, so every container must decode to exactly `raw.aar`.
//! `default.aar` (lzfse, default fields) is checked for its codec and magic.

use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use pbzx::{Archive, Codec, PbzxError, PbzxReader};

fn dir() -> Option<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/apple-archive");
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("skipping: {} not present", dir.display());
        None
    }
}

#[test]
#[ignore = "needs tests/apple-archive"]
fn every_codec_decodes_to_the_raw_stream() {
    let Some(dir) = dir() else { return };
    let raw = fs::read(dir.join("raw.aar")).unwrap();
    assert_eq!(&raw[..4], b"AA01");
    for (name, codec) in [
        ("lzma", Codec::Lzma),
        ("lzfse", Codec::Lzfse),
        ("lzbitmap", Codec::Lzbitmap),
        ("zlib", Codec::Zlib),
        ("lz4", Codec::Lz4),
        ("default", Codec::Lzfse),
    ] {
        // `default.aar` was written with the default field set, so its
        // stream differs from `raw.aar`; it must still be an AA01 stream.
        let raw = if name == "default" {
            let file = fs::read(dir.join("default.aar")).unwrap();
            let out = PbzxReader::new(Cursor::new(&file))
                .unwrap()
                .decompress()
                .unwrap();
            assert_eq!(&out[..4], b"AA01");
            out
        } else {
            raw.clone()
        };
        let file = fs::read(dir.join(format!("{name}.aar"))).unwrap();
        let mut reader = PbzxReader::new(Cursor::new(&file)).unwrap();
        assert_eq!(reader.codec(), codec, "{name}");
        assert_eq!(reader.decompress().unwrap(), raw, "{name}");

        let mut streamed = Vec::new();
        PbzxReader::new(Cursor::new(&file))
            .unwrap()
            .into_stream()
            .read_to_end(&mut streamed)
            .unwrap();
        assert_eq!(streamed, raw, "{name} stream");

        #[cfg(feature = "parallel")]
        assert_eq!(
            PbzxReader::new(Cursor::new(&file))
                .unwrap()
                .decompress_parallel()
                .unwrap(),
            raw,
            "{name} parallel"
        );

        match Archive::from_reader(Cursor::new(&file)) {
            Err(PbzxError::Unsupported(m)) => assert!(m.contains("Apple Archive"), "{m}"),
            Err(e) => panic!("{name}: wrong error {e}"),
            Ok(_) => panic!("{name}: an Apple Archive was accepted as cpio"),
        }
    }
}

#[test]
#[ignore = "needs tests/apple-archive"]
fn ota_payload_chunks_decode_to_yaa1() {
    let Some(dir) = dir() else { return };
    for name in ["payload.005", "payload.005.ecc"] {
        let file = fs::read(dir.join("ota").join(name)).unwrap();
        let mut reader = PbzxReader::new(Cursor::new(&file)).unwrap();
        assert_eq!(reader.codec(), Codec::Lzma);
        let out = reader.decompress().unwrap();
        assert_eq!(&out[..4], b"YAA1", "{name}");
    }
}
