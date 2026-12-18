# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-18

### Added

- Initial release: a strict, dependency-free, `no_std` decoder for Apple's
  LZBITMAP compression, ported from libzbitmap by way of zbitmap
- `decode_into` decodes one stream into a buffer of its exact length;
  `decode_to_vec` sizes the output itself, up to a caller's limit;
  `decode::stream_len` finds where a stream ends, for containers such as
  decmpfs that leave slack after it
- Refuses trailing bytes, unused literals, distances, masks and selectors,
  out-of-order areas, short or out-of-range copies, and padding other than
  what Apple's encoder writes. `docs/FORMATS.md` lists every rule and its source
