# SigmaOS-dpkg-repack

dpkg-repack(1)-compatible repackager: installed package -> .deb archive

**Status:** Implemented · stability `beta` · rust · GPL-3.0-or-later

## Component Contract

- **Provides:** `dpkg-repack`, `sigmaos-dpkg-repack`
- **Depends on:** none declared
- **Test evidence:** `23 unit tests; differential harness vs real dpkg-repack 1.52: ~70 scenarios byte-identical (stdout/stderr/rc + generated trees); .deb output verified by dpkg-deb -I; tests/build-deb.sh PASS`
- **Next milestone:** perl hash-order debug paths if any; multi-arch conffile corner cases

## Overview

dpkg-repack(1)-compatible repackager: installed package -> .deb archive

- **Category:** Package Management
- **Engine:** dpkg-repack
- **Tier:** 2
- **Language:** Rust
- **Provides:** `dpkg-repack`

Part of the [SigmaOS](https://github.com/AaryanSinghChauhan09/SigmaOS)
multi-repository component ecosystem.

## Build & Test

```sh
cargo build
cargo test
```

## Contract

This component declares its interface in `COMPONENT.toml`:

- `provides` — capabilities other components may depend on
- `depends_on` — component names this component requires

## License

GPL-3.0-or-later — see [LICENSE](../LICENSE).

## Packaging

`scripts/build-deb.sh` builds the binary with cargo and packs it as
`sigmaos-dpkg-repack_<ver>_<arch>.deb` via `dpkg-deb` for the SigmaOS Debian overlay
(`SigmaOS-pkgs-deb`, suite `trixie-sigmaos`). The binary
installs as `/usr/bin/sigmaos-dpkg-repack` — never the upstream archive name — so
it cannot collide with the corresponding Debian package.
`tests/build-deb.sh` verifies the package. Flags: `--debug`,
`--output=DIR`, `--version=VER` (default `0.1.0-1` from `Cargo.toml`).

## What's next

- Declared next milestone: perl hash-order debug paths if any; multi-arch conffile corner cases
- Verify declared maturity against `cargo test` evidence in STATUS.md; close any gap before claiming a higher tier.
- Agent entry points: `AGENTS.md` (rules), `STATUS.md` (current state + fleet connections), `COMPONENT.toml` (contract), `wiki/` (full docs).

## See Also

## Links

- [Repository](https://github.com/AaryanSinghChauhan09/SigmaOS-dpkg-repack)
- [README](../README.md) · [AGENTS](../AGENTS.md) · [COMPONENT.toml](../COMPONENT.toml)
- [SigmaOS Fleet Registry](https://github.com/AaryanSinghChauhan09/SigmaOS)
- [SigmaOS Documentation](https://github.com/AaryanSinghChauhan09/SigmaOS/wiki)
