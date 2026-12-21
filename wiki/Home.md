# SigmaOS-dpkg-repack Wiki

Welcome to the SigmaOS-dpkg-repack documentation.

dpkg-repack(1)-compatible repackager: installed package -> .deb archive.

## Pages

- [dpkg-repack_Wiki](dpkg-repack_Wiki.md)

## Quick links

- [README](../README.md) — quick-start and usage
- [COMPONENT.toml](../COMPONENT.toml) — SigmaOS component metadata
- [STATUS.md](../STATUS.md) — component status and agent notes

## Debian-track readiness

Ships as a `sigmaos-*` `.deb` in the `trixie-sigmaos` apt overlay
(`scripts/build-deb.sh`, `deb-lintian` CI gate). Open release gates —
signed publish via `SigmaOS-pkgs-deb`, HTTPS hosting via
`SIGMAOS_DEB_REPO_URL`, installed-system `apt install` +
piuparts/autopkgtest verification — are tracked in `STATUS.md`
"Debian-track readiness". Fleet release checklist: SigmaOS-meta
`STATUS.md` "Debian-edition readiness".

## Verification

Verified byte-identical vs real dpkg-repack 1.52 across ~70 differential scenarios (stdout/stderr/rc + generated trees), including `--root` fake-dpkg fixtures, diversion/conffile states, X-field transfer, and full…
