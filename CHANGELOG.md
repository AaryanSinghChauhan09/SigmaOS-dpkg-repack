# Changelog

## Unreleased

### Added

- ship changelog.Debian.gz in .deb payload (2026-12-20, `986df0d`)
- add .deb packaging for the SigmaOS Debian overlay (2026-12-20, `18748d9`)
- real dpkg-repack implementation (status/.list -> .deb ar+ustar) (2026-12-09, `401ae9d`)

### Fixed

- strip ELF payload and repair changelog test (2026-12-20, `4a8ac1f`)
- reference common-licenses/GPL-3 in copyright (2026-12-20, `79a5d1e`)
- add #![forbid(unsafe_code)], SPDX headers, and CLI integration tests (2026-12-19, `27b2d82`)

### Changed

- rewrite as faithful dpkg-repack 1.52 parity implementation (2026-12-15, `a7a0736`)
- Refresh AI-AGENT-STATUS.md (2026-12-09, `6f9dd6c`)
