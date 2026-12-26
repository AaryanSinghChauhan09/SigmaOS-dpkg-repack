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

- Faithful port of upstream dpkg-repack 1.52 (perl): shells out to
  `dpkg-query` (`-s` status, `-L` file list under `LC_ALL=C`,
  `--control-path` control files) and `dpkg-deb --build`, with `cp -p` /
  `cp -pd` / `cp -a` payload copies, `fakeroot -u` re-exec when not root
  (fakeroot detected via FAKED_MODE/LD_PRELOAD env since rustix bypasses
  libc's geteuid interposition), perl `$!`/die exit-status model,
  `Dpkg::Control` field-transfer + HashCore ordering, Getopt::Long
  posix_default semantics, and `--tag`/`--generate`/`--root`/`--arch`/
  `--deb-option` options.
- Replicates upstream quirks: `foreach` no-op `$x++` means diversion
  annotation lines are processed as filenames (warn "cannot find file");
  conffile `cannot find file` warning only for non-conffiles; `-t` is NOT
  a valid short option for `--tag`.
- Verified byte-identical vs real dpkg-repack 1.52 across ~70 differential
  scenarios (stdout/stderr/rc + generated trees), including `--root`
  fake-dpkg fixtures, diversion/conffile states, X-field transfer,
  and full `.deb` builds checked with `dpkg-deb -I`.

## Repository Skill

- Read `.agents/skills/sigmaos-dpkg-repack-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.

## Debian / Mint Track (Stability & Packaging)

- [ ] Signed .deb publish into trixie-sigmaos via SigmaOS-pkgs-deb/scripts/publish-deb.sh
- [ ] Installed-system verification on clean trixie: apt install sigmaos-dpkg-repack
- [ ] Output byte-identical to Debian reference implementation on trixie

Maintenance & R&D (Debian-like stability):

- Track Debian stable releases and backport safe semantics compatible with SigmaOS identity.
- Maintain a compatibility matrix: every flag/option vs. Debian reference behavior.
- Regression watch: run differential tests on every Debian point release in CI; record results in wiki/Regression-matrix.md.
