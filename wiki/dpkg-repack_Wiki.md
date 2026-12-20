# SigmaOS-dpkg-repack Component Wiki

dpkg-repack(1)-compatible repackager: installed package -> .deb archive

## Overview

SigmaOS-dpkg-repack is a SigmaOS component. **Language:** rust · **Tier:** 2 · **Stability:** beta

**Provides:** `dpkg-repack`

**Depends on:** (none)

**License:** GPL-3.0-or-later · **Maturity:** Verified

**Test evidence:** 23 unit tests; differential harness vs real dpkg-repack 1.52: ~70 scenarios byte-identical (stdout/stderr/rc + generated trees); .deb output verified by dpkg-deb -I; tests/build-deb.sh PASS

## Engineering principles

SigmaOS components follow fleet-wide rules: single responsibility,
fail-fast errors, secure defaults, SOLID/GRASP, DRY/KISS/YAGNI,
AAA + FIRST testing, SigmaOS identity only, GPL-3.0-or-later, and
`#![forbid(unsafe_code)]` outside kernel/driver modules.

## Development & verification

Run the build/test/lint gates before committing:

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

See `AGENTS.md` and `COMPONENT.toml` for the full contract and agent rules.

## Roadmap

**Next milestone:** perl hash-order debug paths if any; multi-arch conffile corner cases

## See Also

- [Home](Home.md)
- [SigmaOS connector](https://github.com/AaryanSinghChauhan09/SigmaOS) — fleet registry and hub

---

*This page summarizes registry metadata; implementation details are established from the component repository's source, CI, and release evidence.*
