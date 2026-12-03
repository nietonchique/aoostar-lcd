# Changelog

## v1.1.2 — 2026-12-03

### Security
- Ship patched dependencies in release artifacts: `rustix` 1.1.6, `url` 2.5.9,
  `bytes` 1.12.2, `anyhow` 1.0.105, and `crossbeam-epoch` 0.9.21 (all MSRV 1.88
  compatible); remove resolved advisory ignores from `deny.toml`

## v1.1.1 — 2026-12-03

### Changed
- Classify failed optional (`nofail`) and automount-triggered `.mount` units as
  grouped `failed jobs` alerts rather than critical service outages
- Split the monolithic page renderer into cohesive `render/pages/` submodules
- Unify stateless slow-source adapters (`PollingSource`), glyph layout
  (`layout_glyphs`), RGB565 encoding, and shared HTTP/screen helpers; forbid
  `unsafe` in `aoostar-lcd`
- Eliminate per-line heap allocations in 1 Hz `/proc` and `nvidia-smi` parsers
  and reuse a shared `ureq::Agent` connection pool

### Fixed
- Serial writes in `asterctl-lcd` now resume from the first unconfirmed byte
  after a short write + error instead of duplicating the prefix, and invalidate
  `prev_frame` if a frame transfer fails mid-way
- Alarm overflow row now uses the localized `alarm.more` string instead of
  hardcoded Russian text
- Remove duplicated formatting/rendering work in CI and ZFS pages and round HDD
  max temperature consistently on the Home page
- Clamp negative durations in `stopwatch_short`, validate RFC 3339 timezone
  offset bounds, reject `NaN` thresholds and duplicate volume labels in config,
  and guard empty reads / `try_clone` in `FakeSerialPort`

## v1.1.0 — 2026-10-23

### Added
- 8 new languages: Ukrainian, Polish, German, French, Spanish, Turkish,
  Chinese (Simplified), Korean — 10 total
- `[display] language = "auto"` follows the system locale, falls back to English
- `[display] i18n_dir` loads extra/override translation tables at runtime
- CJK rendering via subset Noto Sans SC/KR fonts (per-character fallback)
- Pixel-level layout regression tests (render pages, measure PNG ink symmetry)
- One-command installer (`packaging/install.sh`)
- Release runbook (`packaging/README.md`)
- AUR package `aoostar-lcd-bin`
- `.deb` (cargo-deb) and `.rpm` (cargo-generate-rpm) release artifacts
- Rotation GIF demo in README

### Changed
- UI strings moved from hardcoded Rust to `i18n/*.toml` tables
- Row components center by real ink extents (descender-aware)
- Home page meter keeps uniform panel padding
- Problems page rows are pixel-symmetric (top/bottom padding equal)
- English-only documentation (Russian docs removed)
- README rewritten for scannability

### Fixed
- Alarm screen vertically centered as one block
- Problems overflow row no longer overlaps two lines of text
- udev race on boot: unit ordered after the panel's `.device` unit
- Woodpecker redirects table missing id sequence (after repo rename)

## v1.0.1 — 2026-10-23

### Fixed
- Release workflow no longer stages build artifacts in the repo `dist/` directory

## v1.0.0 — 2026-10-23

Initial public release.
