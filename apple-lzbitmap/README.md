<div align="center">

# apple-lzbitmap

**Strict decoder for Apple's LZBITMAP compression**

[![Crates.io](https://img.shields.io/crates/v/apple-lzbitmap.svg)](https://crates.io/crates/apple-lzbitmap)
[![Documentation](https://docs.rs/apple-lzbitmap/badge.svg)](https://docs.rs/apple-lzbitmap)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**Pure Rust, zero unsafe, zero dependencies, `no_std`**

</div>

---

## Why apple-lzbitmap?

LZBITMAP is the codec behind APFS transparent compression types 13 and 14
(macOS 12 and later) and `COMPRESSION_LZBITMAP` in Apple's Compression
framework. Apple has not published the format.

The existing decoders either accept damaged input, or need a C toolchain and
AVX2. This one is a port of [libzbitmap]'s decoder, as [zbitmap] did, but
held to every rule the other readers and Apple's own encoder agree on. A
stream that is damaged in a way a laxer decoder would read past, often to
the right length and sometimes to the right bytes, is refused here.

## Usage

```rust
// One stream, decoded into a buffer of its known length, as in decmpfs.
let mut out = vec![0u8; expected_len];
apple_lzbitmap::decode_into(stream, &mut out)?;

// Or sized by the decoder, up to a limit.
let out = apple_lzbitmap::decode_to_vec(stream, 64 * 1024)?;

// A container that leaves slack after the stream trims it first.
let n = apple_lzbitmap::decode::stream_len(block)?;
apple_lzbitmap::decode_into(&block[..n], &mut out)?;
```

One call decodes one stream: `ZBM`, a version byte, chunks of up to 32 KiB,
an end chunk. Framing several streams into a file is the container's job:
decmpfs type 14 keeps an offset table in the resource fork, type 13 keeps
the stream inline after the attribute header, and both mark stored blocks
with a first byte whose low nibble is `0xF`.

## Guarantees

- No `unsafe` (`#![forbid(unsafe_code)]`), no panics on any input, no
  dependencies.
- Output never exceeds the caller's buffer or limit, and nothing is
  allocated from a size the input declares.
- A stream is refused when any part of it goes unused or contradicts another
  part: bytes after the end chunk, leftover literals, distances, masks or
  selectors, out-of-order areas, copies from before the output's start or
  from inside the step being written, padding that is not Apple's.

Each rule, and where it comes from, is in [`docs/FORMATS.md`](docs/FORMATS.md).
The decoder reproduces zbitmap's output for all 1,643 LZBITMAP streams in
two Apple cryptex images, and accepts every stream in libzbitmap's test suite.

Speed, on those 1,643 blocks (19.2 MB), measured on one machine: about
230-270 MB/s, against zbitmap's 162 MB/s.

## Encoding

Decode only. An encoder is planned, as an `encode` module behind an
off-by-default `encode` feature; adding it will not change the decoding API.

## Acknowledgements

The format was reverse-engineered by Ernesto A. Fernández in
[libzbitmap] (MIT, Copyright (c) 2022 Corellium LLC). The decoder follows
[zbitmap] 0.1.0 (MIT, Copyright (c) 2026 Valentino Grande), a Rust port of
libzbitmap, and takes its stricter rules from the decoder in [ferrosys] 0.9.0
(MIT OR Apache-2.0, Copyright (c) 2026 The ferrosys Authors). Their licence
notices are in [`NOTICE`](NOTICE).

[libzbitmap]: https://github.com/eafer/libzbitmap
[zbitmap]: https://crates.io/crates/zbitmap
[ferrosys]: https://crates.io/crates/ferrosys

## License

MIT
