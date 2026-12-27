# Changelog

## v1.3.0 — 2026-12-27

### Proxmox VE and Backup Server

- See running VM and LXC counts, busiest guests, datastore capacity, active tasks, recent backups and cluster quorum on the LCD.
- Monitor required guests across migrations. Get a warning when a backup fails or the latest successful backup is too old.
- Download `proxmox.sh` and the Debian package from this release for automatic host and display detection. See the [setup guide](https://github.com/nietonchique/aoostar-lcd/blob/v1.3.0/docs/proxmox.md) for read-only access and configuration.
- Existing Linux installations keep their configuration. Proxmox polling starts only when configured.

### Languages and source builds

- Require Rust 1.101 for source builds and update the HTTP, graphics, TOML and serial port libraries.
- Add 14 [Caucasus language options](README.md#languages) and embed fonts for Armenian, Georgian and extended Cyrillic.
- Recognize hyphenated locales, handle Armenian zero counts and use the correct form for 101 in English.
- Fit long startup and shutdown labels and show a red headline in the default alarm preview.
- Adopt [MITNC-1.0](LICENSE) for the application and original project materials.
  Earlier releases, the display driver and the fonts keep their existing licenses.

## v1.2.0 — 2026-12-27

### Added
- Independent source workers with `[sources.<id>]` settings (`enabled`, `interval_secs`, `required`) and shared `[sources]` limits (`grace_intervals`, `snapshot_timeout_secs`, `max_external`)
- Configurable hwmon chip/label selectors (`[sources.hwmon]`), GPU device selector (`[sources.gpu] device`), and rotating page list / per-page durations (`[display] pages`, `[display.durations]`)
- `[alarms]` takeover policy (`services`, `missing_disk`, `smart_failed`, `pool_unhealthy`, `pool_errors`, `flash = "title" | "full" | "off"`)
- Multi-provider Docker CI classifiers (`[ci] providers = ["woodpecker", "gitea"]`) and configurable Prometheus queue PromQL (`[ci] queue_query`, `oldest_query`)
- Safe local JSON `[[external]]` metric/alert sources and rotating `Page::External`
- `AooScreen::send_rgba`, configurable serial packet batching (`batch_chunks`), automatic USB reconnect with backoff, and graceful SIGTERM/SIGINT shutdown

### Changed
- `systemd` discovery defaults to `template_scope = "enabled"` with `UnitFileState` and `Names` alias resolution; `services.failed_units = "all" | "off"`
- Alert grouping separates outages from alerts and respects local-only maintenance flags and configurable `[alerts.labels]` / `node_prefix` / `critical_values`
- `ureq` TLS enabled for HTTPS Alertmanager/Prometheus endpoints; subprocess capture uses non-blocking `rustix` I/O, `LC_ALL=C`, and a background reaper
- Systemd units decouple from fixed USB device paths and add verified sandboxing directives; `.deb` no longer auto-enables on fresh install and `.rpm` marks `/etc/aoostar-lcd.toml` as `config(noreplace)`
- `packaging/install.sh` uses `/releases/latest`, HTTPS-only downloads, `SHA256SUMS.txt` verification, and safe Arch tarball/pacman handling

### Fixed
- Prevent mixed Warning Outage + Critical Alert from falsely escalating to a full-screen critical alarm
- Prevent multi-alarm headline/grid overlap and CI overflow clipping
- Count only `inactive`/`failed` units as stopped during shutdown, map `kexec.target` to reboot, and bound shutdown queries to the overall deadline
- Accept explicit `smart_status.passed = false` without temperature/self-test fields and raise hardware alarms on `ONLINE` ZFS pools with non-zero errors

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
