<div align="center">

# apple-aar

**Streaming reader for Apple Archive (`.aar`)**

[![Crates.io](https://img.shields.io/crates/v/apple-aar.svg)](https://crates.io/crates/apple-aar)
[![Documentation](https://docs.rs/apple-aar/badge.svg)](https://docs.rs/apple-aar)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**Pure Rust, zero unsafe**

</div>

---

Reads what `aa archive` writes and iOS OTA payloads carry: `AA01` and `YAA1`
entry streams, bare or inside any `pbz?` container (LZMA, LZFSE, LZBITMAP,
zlib, LZ4), decoded by [`pbzx`](../pbzx).

- Streams: file data is never buffered, so an archive of any size reads in
  bounded memory. Other blobs are held within `Limits`.
- `list_line` prints an entry exactly as `aa list -v` does.
- `verified_data` checks `CKS`, `SH1` and `SH2` (and `SH3`/`SH5`) while the
  data streams.
- Strict where it matters: an unknown field type, a bad magic, a field past
  its header or a blob past the end of the stream is an error. An unknown
  key is kept and listed, an unknown entry type listed and counted.
- Encrypted archives (`AEA1`) are detected and refused.

## Usage

```rust
let mut entries = apple_aar::open_path("archive.aar")?;
while let Some(entry) = entries.next() {
    let mut entry = entry?;
    println!("{}", apple_aar::list_line(entry.header()));
    std::io::copy(&mut entry.verified_data()?, &mut std::io::sink())?;
    for xattr in entry.xattrs()? {
        println!("  {}", String::from_utf8_lossy(xattr.name()));
    }
}
# Ok::<(), apple_aar::Error>(())
```

Blobs are read in stream order. Asking for one that follows the data, as
`XAT` does in Apple's archives, skips whatever of the data was not read.

## Verification

Against macOS 26.3's `aa list -v`: every line of all seven `aa archive`
samples (one per codec, and the default), and of both OTA chunks (3,844 and
3,845 entries). See [docs/FORMATS.md](docs/FORMATS.md) for the format as
observed.

## License

MIT
