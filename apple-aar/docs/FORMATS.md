# Apple Archive Format

As observed in the samples in `tests/apple-archive/` (gitignored; see its
README): `aa archive` output from macOS 26.3, and two iOS 17.7.11 OTA
`payloadv2` chunks. Apple has not published the format. Everything below was
checked against `aa list -v`, which this crate reproduces byte for byte on
every sample. A claim marked *provisional* is not backed by a sample.

## Layers

| First bytes | What | Read by |
|-------------|------|---------|
| `AA01` | bare entry stream (`aa archive -a raw`) | this crate |
| `YAA1` | bare entry stream, OTA variant | this crate |
| `pbzx` `pbze` `pbzb` `pbzz` `pbz4` | entry stream in a `pbz?` container, one magic per codec | `pbzx`, then this crate |
| `AEA1` | Apple Encrypted Archive (`key.aea`, `pw.aea`) | refused: `Unsupported` |

The container is documented in `pbzx/docs/FORMATS.md`. The OTA payloads are
`pbzx` (LZMA) around a `YAA1` stream.

## Entry

```
+----------------+-----------------+-------------------+-------------------+
| magic (4)      | header size u16 | fields            | blobs             |
| AA01 / YAA1    | LE, from magic  | key(3) type(1) .. | in field order    |
+----------------+-----------------+-------------------+-------------------+
```

The header size counts the magic, itself and the fields, not the blobs. The
blobs follow the header in the order of their fields; the next entry follows
the last blob. There is no end marker: the stream ends at EOF.

`raw.aar` opens with `41 41 30 31 47 00`: `AA01`, header size `0x47`. Its
fourth entry, at `0xf6`, is `dir/hello.txt` with header size `0x89`; its
fields end with `DATA 06 00`, `XATA 20 00`, `HLC1 00`, so the 6 bytes at
`0x17f` are the data (`hello\n`) and the 32 at `0x185` the xattrs.

## Field types

| Type | Payload | Example |
|------|---------|---------|
| `*` | none (a flag; *provisional*, unobserved) | |
| `1` `2` `4` `8` | unsigned integer, that many bytes, LE | `UID2 f5 01` = 501 |
| `S` | i64 LE seconds | `CTMS a5 5d 0d 5e 00 00 00 00` |
| `T` | i64 LE seconds, u32 LE nanoseconds | `CTMT` in `raw.aar` entry 0 |
| `F` | 4 bytes | `CKSF 91 ab be b3` = 3015617425 |
| `G` `H` `I` `J` | 20, 32, 48, 64 bytes | `SH2H 58 91 b5 b5 ..` |
| `P` | u16 LE length, then bytes | `PATP 0d 00 dir/hello.txt` |
| `A` `B` `C` | blob size, u16 / u32 / u64 LE | `DATA 06 00`; `DATB` for 100000 |

Any other type character is fatal: its size, and so everything after it, is
unknown. So are a bad magic, a header size under 6, a field running past the
header, and a blob running past the end of the stream. A repeated key is
refused too (*provisional* strictness: the stream stays in step, but which
value is meant is ambiguous).

## Keys

| Key | Type seen | Meaning |
|-----|-----------|---------|
| `TYP` | `1` | entry type letter |
| `PAT` | `P` | relative path; empty for the root |
| `LNK` | `P` | symlink target |
| `UID` `GID` | `1` `2` | owner |
| `MOD` | `2` | permission bits |
| `FLG` | `1` | BSD flags (OTA files carry `0x20`) |
| `CTM` `MTM` | `S` `T` | change and modification times |
| `CKS` | `F` | POSIX `cksum` of the data |
| `SH1` `SH2` | `G` `H` | SHA-1, SHA-256 of the data |
| `SIZ` | `1` `2` | in `.ecc`: size of the payload's data for the same path |
| `DAT` | `A` `B` | file data |
| `XAT` | `A` | extended attributes |
| `HLC` | `1` | seen with value 0 on two hard-linked files |
| `AFT` | `1` | OTA payload files, value 9; meaning unknown |
| `YAF` | `A` | OTA `.ecc` `M` entry: `TYP,PAT,LNK,UID,GID,MOD,FLG,SH1,SIZ,YEC\0` |
| `YEC` | `A` | OTA `.ecc`, 48 or 82 bytes; meaning unknown |

`SH3`, `SH5` (SHA-384, SHA-512), `DEV` and `BTM` are modelled by analogy and
*provisional*. A key not modelled is kept, with its value, and listed.

Entry types seen: `F`, `D`, `L`, and `M` (metadata: the first entry of
`payload.005.ecc`, `59 41 41 31 11 00 54 59 50 31 4d 59 41 46 41 28 00`).
`P`, `C`, `B`, `S` are taken from `aa`'s entry-type letters (`bcdfhlmps`)
and *provisional*. Any other letter is listed and counted, not refused.

## Digests

`CKS` is POSIX `cksum`: CRC-32, polynomial `0x04C11DB7`, unreflected, over
the data and then its length (low byte first, no trailing zero bytes),
complemented, stored LE. `cksum` of `hello\n` is 3015617425, the `CKS` above.
In every codec's sample, `CKS` and `SH2` match all 12 files, and each file's
data matches `src.sha256`. In the OTA pair, the SHA-1 of every `DAT` in
`payload.005` equals the `SH1` that `payload.005.ecc` gives its path, and its
length the `SIZ`: 1189 of 1189.

## Extended attributes

`XAT` is a run of records, each a u32 LE length counting the whole record,
then the NUL-terminated name, then the value. At `0x185` in `raw.aar`:
`20 00 00 00`, `com.example.test\0`, `xattr value`.

## `aa list -v`

One line per entry: the `TYP` letter, then every other field in header order,
space-separated. Blobs print as `KEY[size]`, strings as `KEY=value`, times as
`KEY=secs.nnnnnnnnn` (nine zeros for `S`), `MOD` as five octal digits, `FLG`
as `0x` and eight hex digits, `CKS` and type `F` as decimal, other digests as
lowercase hex, and integers in decimal.
