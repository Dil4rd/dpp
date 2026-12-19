//! Synthetic entries, well-formed and not.
//!
//! Every byte is written out from the format as observed (see
//! `docs/FORMATS.md`), not built from the crate's own constants.

use std::io::{Cursor, ErrorKind, Read};

use apple_aar::{EntryKind, EntryReader, Error, FieldValue, Limits, Timestamp, list_line, open};

/// An entry: magic, u16 LE header size (6 + fields), fields, then blobs.
fn entry(magic: &[u8; 4], fields: &[u8], blobs: &[u8]) -> Vec<u8> {
    let mut out = magic.to_vec();
    out.extend_from_slice(&(6 + fields.len() as u16).to_le_bytes());
    out.extend_from_slice(fields);
    out.extend_from_slice(blobs);
    out
}

/// sha256("abc").
const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// A file "a" holding "abc", with CKS, SH2, a 3-byte DAT and one xattr,
/// blobs in Apple's order: DAT, then XAT.
fn file_abc(sha: &[u8]) -> Vec<u8> {
    let mut f = Vec::new();
    f.extend_from_slice(b"TYP1F");
    f.extend_from_slice(b"PATP\x01\x00a");
    f.extend_from_slice(b"MOD2\xa4\x01"); // 0o644
    f.extend_from_slice(b"FLG1\x00");
    f.extend_from_slice(b"MTMS\x01\x00\x00\x00\x00\x00\x00\x00");
    f.extend_from_slice(b"CTMT\x02\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00");
    // cksum("abc") = 1219131554 = 0x48aa78a2.
    f.extend_from_slice(b"CKSF\xa2\x78\xaa\x48");
    f.extend_from_slice(b"SH2H");
    f.extend_from_slice(sha);
    f.extend_from_slice(b"DATA\x03\x00");
    f.extend_from_slice(b"XATA\x0b\x00");
    // One record: length 11 (itself included), "n\0", "value".
    let blobs = b"abc\x0b\x00\x00\x00n\x00value";
    entry(b"AA01", &f, blobs)
}

fn reader(bytes: Vec<u8>) -> EntryReader<Cursor<Vec<u8>>> {
    EntryReader::new(Cursor::new(bytes))
}

fn first_error(bytes: Vec<u8>) -> Error {
    let mut r = reader(bytes);
    loop {
        match r.next() {
            Some(Ok(mut e)) => {
                if let Err(err) = e.data().and_then(|mut d| {
                    std::io::copy(&mut d, &mut std::io::sink()).map_err(Error::from)
                }) {
                    return err;
                }
            }
            Some(Err(e)) => return e,
            None => panic!("no error"),
        }
    }
}

#[test]
fn a_file_entry_reads_lists_and_verifies() {
    let mut bytes = file_abc(&hex(SHA256_ABC));
    bytes.extend(entry(b"YAA1", b"TYP1DPATP\x00\x00", b""));
    let mut r = reader(bytes);

    let mut e = r.next().unwrap().unwrap();
    let h = e.header();
    assert_eq!(h.kind(), Some(EntryKind::File));
    assert_eq!(h.path(), Some(&b"a"[..]));
    assert_eq!(h.mode(), Some(0o644));
    assert_eq!(
        h.mtime(),
        Some(Timestamp {
            secs: 1,
            nanos: None
        })
    );
    assert_eq!(h.data_size(), Some(3));
    assert_eq!(
        list_line(h),
        format!(
            "F PAT=a MOD=00644 FLG=0x00000000 MTM=1.000000000 CTM=2.000000005 \
             CKS=1219131554 SH2={SHA256_ABC} DAT[3] XAT[11]"
        )
    );
    let mut data = Vec::new();
    let mut v = e.verified_data().unwrap();
    v.read_to_end(&mut data).unwrap();
    assert_eq!(v.verified().len(), 2);
    drop(v);
    assert_eq!(data, b"abc");
    let x = e.xattrs().unwrap();
    assert_eq!((x[0].name(), x[0].value()), (&b"n"[..], &b"value"[..]));

    let e = r.next().unwrap().unwrap();
    assert_eq!(e.header().kind(), Some(EntryKind::Directory));
    assert_eq!(list_line(e.header()), "D PAT=");
    assert!(r.next().is_none());
    assert_eq!(r.entries_read(), 2);
}

#[test]
fn unread_data_is_skipped() {
    let mut bytes = file_abc(&hex(SHA256_ABC));
    bytes.extend(file_abc(&hex(SHA256_ABC)));
    let mut r = reader(bytes);
    let mut n = 0;
    while let Some(e) = r.next() {
        e.unwrap();
        n += 1;
    }
    assert_eq!(n, 2);
}

#[test]
fn a_digest_mismatch_fails_at_end_of_data() {
    let mut sha = hex(SHA256_ABC);
    sha[0] ^= 1;
    let mut r = reader(file_abc(&sha));
    let mut e = r.next().unwrap().unwrap();
    let err = e
        .verified_data()
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidData);
    let inner = err.into_inner().unwrap().downcast::<Error>().unwrap();
    assert!(matches!(*inner, Error::DigestMismatch { key } if &key == b"SH2"));
}

#[test]
fn data_is_gone_once_a_later_blob_is_read() {
    let mut r = reader(file_abc(&hex(SHA256_ABC)));
    let mut e = r.next().unwrap().unwrap();
    assert_eq!(e.xattrs().unwrap().len(), 1);
    assert!(matches!(e.data(), Err(Error::DataConsumed)));
}

#[test]
fn bad_magic_is_fatal() {
    let bytes = entry(b"AA02", b"TYP1F", b"");
    assert!(matches!(
        first_error(bytes),
        Error::BadMagic { offset: 0, magic } if &magic == b"AA02"
    ));
}

#[test]
fn header_size_below_six_is_fatal() {
    assert!(matches!(
        first_error(b"AA01\x05\x00".to_vec()),
        Error::HeaderTooSmall { size: 5, .. }
    ));
}

#[test]
fn truncated_header_is_fatal() {
    // Declares 0x20 bytes of header, holds 11.
    assert!(matches!(
        first_error(b"AA01\x20\x00TYP1F".to_vec()),
        Error::Truncated { .. }
    ));
    assert!(matches!(
        first_error(b"AA0".to_vec()),
        Error::Truncated { .. }
    ));
}

#[test]
fn field_overrunning_its_header_is_fatal() {
    // PAT claims 9 bytes; the header holds 1.
    let bytes = entry(b"AA01", b"PATP\x09\x00a", b"");
    assert!(matches!(
        first_error(bytes),
        Error::FieldOverrun { key, .. } if &key == b"PAT"
    ));
    // A key cut short by the header's end.
    let bytes = entry(b"AA01", b"TYP1FPA", b"");
    assert!(matches!(first_error(bytes), Error::FieldOverrun { .. }));
}

#[test]
fn unknown_type_character_is_fatal() {
    let bytes = entry(b"AA01", b"TYP1FQQQz\x00", b"");
    assert!(matches!(
        first_error(bytes),
        Error::UnknownFieldType { key, ty: b'z', offset: 11 } if &key == b"QQQ"
    ));
}

#[test]
fn duplicate_key_is_refused() {
    let bytes = entry(b"AA01", b"TYP1FPATP\x01\x00aPATP\x01\x00b", b"");
    assert!(matches!(
        first_error(bytes),
        Error::DuplicateField { key, .. } if &key == b"PAT"
    ));
}

#[test]
fn unknown_key_is_kept_and_listed() {
    let bytes = entry(b"AA01", b"TYP1FZZZ1\x05", b"");
    let mut r = reader(bytes);
    let e = r.next().unwrap().unwrap();
    let f = &e.header().fields()[1];
    assert!(!f.is_modelled());
    assert_eq!(f.value(), &FieldValue::UInt(5));
    assert_eq!(list_line(e.header()), "F ZZZ=5");
}

#[test]
fn unknown_entry_type_is_listed_and_counted() {
    let mut r = reader(entry(b"AA01", b"TYP1Q", b""));
    let e = r.next().unwrap().unwrap();
    assert_eq!(e.header().kind(), Some(EntryKind::Unmodelled(b'Q')));
    assert_eq!(list_line(e.header()), "Q");
    assert!(r.next().is_none());
    assert_eq!(r.unmodelled_entries(), 1);
}

#[test]
fn blob_past_end_of_stream_is_fatal() {
    // DAT declares 10 bytes, 3 follow.
    let bytes = entry(b"AA01", b"TYP1FDATA\x0a\x00", b"abc");
    let mut r = reader(bytes.clone());
    let mut e = r.next().unwrap().unwrap();
    let err = e.data().unwrap().read_to_end(&mut Vec::new()).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
    // Skipping it fails the same way.
    let mut r = reader(bytes);
    r.next().unwrap().unwrap();
    assert!(matches!(r.next(), Some(Err(Error::Truncated { .. }))));
    assert!(r.next().is_none());
}

#[test]
fn huge_dat_allocates_nothing() {
    // DAT of type C declaring 2^63 bytes: skipped, not buffered, and the
    // stream ends long before it.
    let bytes = entry(
        b"AA01",
        b"TYP1FDATC\x00\x00\x00\x00\x00\x00\x00\x80",
        b"xyz",
    );
    let mut r = reader(bytes);
    let mut e = r.next().unwrap().unwrap();
    assert_eq!(e.data().unwrap().remaining(), 1 << 63);
    assert!(matches!(r.next(), Some(Err(Error::Truncated { .. }))));

    // Two blobs whose sizes cannot both be addressed.
    let bytes = entry(
        b"AA01",
        b"DATC\xff\xff\xff\xff\xff\xff\xff\xffXATC\xff\xff\xff\xff\xff\xff\xff\xff",
        b"",
    );
    assert!(matches!(first_error(bytes), Error::Truncated { offset: 0 }));
}

#[test]
fn buffered_blob_is_capped() {
    let mut limits = Limits::default();
    limits.max_blob = 4;
    let bytes = entry(b"AA01", b"TYP1FXATA\x0b\x00", b"\x0b\x00\x00\x00n\x00value");
    let mut r = EntryReader::with_limits(Cursor::new(bytes), limits);
    let mut e = r.next().unwrap().unwrap();
    assert!(matches!(
        e.xattrs(),
        Err(Error::BlobTooLarge {
            size: 11,
            limit: 4,
            ..
        })
    ));
}

#[test]
fn malformed_xattr_records_are_refused() {
    for blob in [
        &b"\x0b\x00\x00"[..],          // short length
        b"\x04\x00\x00\x00",           // shorter than length + NUL
        b"\x20\x00\x00\x00n\x00value", // past the blob
        b"\x0a\x00\x00\x00nvalue",     // no NUL
    ] {
        assert!(matches!(
            apple_aar::parse_xattrs(blob),
            Err(Error::BadXattr { .. })
        ));
    }
}

#[test]
fn open_sniffs_containers() {
    let raw = entry(b"AA01", b"TYP1DPATP\x00\x00", b"");
    let mut r = open(Cursor::new(raw.clone())).unwrap();
    assert!(r.next().unwrap().is_ok());

    // The same entry in a pbz4 container: one stored chunk, since its raw
    // and compressed sizes are equal.
    let mut pbz4 = b"pbz4".to_vec();
    pbz4.extend_from_slice(&0x10000u64.to_be_bytes());
    pbz4.extend_from_slice(&(raw.len() as u64).to_be_bytes());
    pbz4.extend_from_slice(&(raw.len() as u64).to_be_bytes());
    pbz4.extend_from_slice(&raw);
    let mut r = open(Cursor::new(pbz4)).unwrap();
    let e = r.next().unwrap().unwrap();
    assert_eq!(list_line(e.header()), "D PAT=");

    assert!(matches!(
        open(Cursor::new(b"AEA1\x01\x00\x00\x00".to_vec())),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        open(Cursor::new(b"070707".to_vec())),
        Err(Error::BadMagic { .. })
    ));
    assert!(matches!(
        open(Cursor::new(b"AA".to_vec())),
        Err(Error::Truncated { offset: 2 })
    ));
}

#[test]
fn container_errors_surface_as_pbzx() {
    // A pbz4 chunk that is not bv41.
    let mut pbz4 = b"pbz4".to_vec();
    pbz4.extend_from_slice(&0x10000u64.to_be_bytes());
    pbz4.extend_from_slice(&100u64.to_be_bytes());
    pbz4.extend_from_slice(&4u64.to_be_bytes());
    pbz4.extend_from_slice(b"junk");
    let mut r = open(Cursor::new(pbz4)).unwrap();
    assert!(matches!(r.next(), Some(Err(Error::Pbzx(_)))));
}
