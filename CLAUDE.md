# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Quick Reference

```bash
cargo build --release              # Build all crates
cargo test                         # Run all tests (skips if fixtures missing)
cargo test -p <crate>              # Test single crate
cargo test -- --nocapture          # Show diagnostic output
cargo run -p dpp-tool -- <cmd>     # CLI tool (dmg, fs, hfs, apfs, pkg, payload, info, bench, completions)
```

## Pre-Commit Verification

**Run all four checks before considering any code change complete.** These mirror the CI pipeline and must all pass:

```bash
cargo fmt --all --check                                      # 1. Formatting
cargo clippy --workspace --all-targets -- -D warnings        # 2. Lints (zero warnings)
cargo test --workspace --exclude dpp-python                  # 3. Tests
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --exclude dpp-python  # 4. Docs
```

A fifth check runs on every dependency change, and is worth running before any
release:

```bash
cargo audit                          # 5. known advisories against Cargo.lock
```

`Cargo.lock` is committed, so this audits what is actually built. CI enforces
it in the `audit` job and, separately, audits a freshly resolved dependency set
in `audit-fresh` — every crate but `dpp-tool` is a library, and a library's
consumers never see our lockfile, so both questions matter. Both run on a daily schedule as
well as on pull requests, because advisories are published against
dependencies nobody touched: both `quick-xml` advisories affecting this
workspace landed with no change on our side.

Note that `cargo audit` reads the RustSec database directly. Dependabot only
sees the GitHub Advisory Database, which had no `quick-xml` entries at all, so
it is not a substitute. That gap is part of why `dependabot.yml` was removed:
`release-readiness.yml` reports stale dependencies weekly and on every release
pull request, and `cargo audit` is the authority on advisories. Dependabot
*security* updates stay enabled in repository settings, because writing the fix
promptly is the one thing it does that CI does not.

Any change that adds, removes or upgrades a dependency also needs checks 6 and
7:

```bash
cargo machete                        # 6. dependencies nothing references
cargo about generate dpp-python/about.hbs \
  --manifest-path dpp-python/Cargo.toml \
  -o dpp-python/THIRD-PARTY-LICENSES.md   # 7. wheel licence notices
git diff --exit-code dpp-python/THIRD-PARTY-LICENSES.md
```

Both are enforced by `dependencies.yml` on pull requests. `cargo about` needs
`cargo install cargo-about --features cli` — without that feature the crate
builds as a library and installs no subcommand.

Check 7 fails in two ways, and they mean different things. A licence not in
`dpp-python/about.toml`'s `accepted` list stops generation: decide whether to accept it,
because that list is what keeps an unreviewed licence out of the wheels.
A changed file means the committed notices no longer match what the wheels
link, and the regenerated file should be committed. Upgrading `bzip2` to 0.6
tripped the first: its pure-Rust backend arrives under `bzip2-1.0.6`.

The notice file only covers the wheels. The crates.io packages ship source, so
their consumers resolve these dependencies themselves.

Any change to a crate that is already published must move that crate's version
to a `-dev` suffix in the same batch. crates.io refuses to republish a version,
and `ci/publish.sh` excludes every version the registry already holds, so an
unbumped edit publishes nothing while CI stays green. The unit compared is the packaged archive; the
bundled `Cargo.lock` counts only for a crate that ships a binary, since only
then can a consumer read it. `immutability.yml` enforces this on every pull
request, and `publish.yml` again before upload.
See [Development](.claude/docs/DEVELOPMENT.md) for the release flow.

Repository automation lives in the `xtask` crate, so `cargo fmt`, `clippy` and
`cargo doc` cover it like any other member. It is `publish = false` and nothing
depends on it, so it appears in no published manifest and no bundled lockfile.

```bash
cargo xtask immutability       # published archives must match this tree
cargo xtask actions-current    # pinned actions must be at their newest release
```

If a change touches `pbzx` or `dpp` with the `parallel` feature, also run:

```bash
cargo test -p pbzx --features parallel
cargo test -p dpp --features parallel
```

If a change touches a format parser, also run the fixture tests. They are `#[ignore]`d, so neither `cargo test` nor CI runs them — a green pipeline says nothing about whether real images still parse:

```bash
cargo test -p apfs -- --ignored     # likewise hfsplus, udif, dpp, cmpfs, apple-lzbitmap, pbzx, apple-aar
```

`cmpfs`'s fixtures are captured rather than collected, on a Mac. See
`cmpfs/docs/FIXTURES.md` for the layout, the capture approach, and what a
current macOS can and cannot produce.

`dpp-python` is excluded from checks 3 and 4 because they run without Python headers. It is **not** excluded from clippy — do not add `--exclude dpp-python` to check 2. Its exhaustive `ApfsError` match is what catches a new error variant that has no Python mapping.

The bindings are covered by the `python` CI job, which builds the extension module with maturin, installs the wheel and runs `dpp-python/tests` on the oldest and newest supported Python. To reproduce it locally:

```bash
python3 -m venv /tmp/dppvenv && /tmp/dppvenv/bin/pip install maturin pytest
/tmp/dppvenv/bin/maturin build --out /tmp/dppdist --manifest-path dpp-python/Cargo.toml
/tmp/dppvenv/bin/pip install --no-index --find-links /tmp/dppdist dpp-py
/tmp/dppvenv/bin/pytest dpp-python/tests
RUSTDOCFLAGS="-D warnings" cargo doc -p dpp-python --no-deps   # needs the headers
```

Do not rely on the PyPI publish workflow for verification. It runs no tests. On a pull request to `main` it only builds the release wheels and sdist (a dry run, with no publish token); on push to `main` it builds and publishes, and only when the version differs from what is on PyPI.

The toolchain is pinned in `rust-toolchain.toml`, so these commands use the same compiler as CI.

## Coding Guidelines

See **[Coding](.claude/docs/CODING.md)** for full coding standards, safety rules, and error handling conventions.

## Deeper Documentation

- **[Architecture](.claude/docs/ARCHITECTURE.md)** — Crate diagram, data flow, design patterns, crate responsibilities.
- **[Coding](.claude/docs/CODING.md)** — Coding standards, safety rules, error handling conventions.
- **[Development](.claude/docs/DEVELOPMENT.md)** — Full build/test/run commands, test fixtures, workspace conventions, CI/CD.
