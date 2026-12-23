# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [0.1.0] - 2026-12-23

### Added

- Initial release: a streaming reader for Apple Archive `AA01` and `YAA1`
  entry streams, bare or in any `pbz?` container. `open` sniffs the input and
  refuses `AEA1` (encrypted).
- `EntryReader`, a lending iterator; `Entry::data` streams `DAT` unbuffered,
  other blobs are buffered within `Limits`; `Entry::xattrs` parses `XAT`.
- `Verifier` and `VerifyingReader` check `CKS`, `SH1`, `SH2`, `SH3`, `SH5`.
- `list_line` renders an entry as `aa list -v` does, byte for byte on every
  sample.
