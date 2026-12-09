# AGENTS.md — SigmaOS-dpkg-repack

## Build & Test

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only.
- Single `main` branch; tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.
- NO DEMO & NO STUB — real working code only.

## Component notes

- dpkg-repack(1)-compatible: reads `var/lib/dpkg/status` stanzas and
  `var/lib/dpkg/info/<pkg>.{list,md5sums}` under `SIGMAOS_DPKG_ROOT`
  (default `/`), emits a valid `.deb`: `ar` archive (`debian-binary`,
  `control.tar`, `data.tar`), `ustar` payload preserving modes/symlinks,
  control fields in Debian field order.
- Verified by `dpkg-deb -I`/`-c` in tests when available.
