# aoostar-lcd

[![CI](https://github.com/nietonchique/aoostar-lcd/actions/workflows/ci.yml/badge.svg)](https://github.com/nietonchique/aoostar-lcd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/nietonchique/aoostar-lcd?sort=semver)](https://github.com/nietonchique/aoostar-lcd/releases)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue)](LICENSE-MIT)
[![AUR](https://img.shields.io/aur/version/aoostar-lcd-bin)](https://aur.archlinux.org/packages/aoostar-lcd-bin)


Status panel for the AOOSTAR WTR MAX front LCD (960×376, USB serial).

![rotation](docs/img/rotation.gif)

One systemd service drives the display in 10 languages. The examples below
use simulated data, including Gitea Actions and Woodpecker jobs, UPS readings
from a local JSON file, and a service outage.

| | | | |
|---|---|---|---|
| ![home](docs/img/home.png) | ![startup](docs/img/startup.png) | ![alarm](docs/img/alarm.png) | ![reboot](docs/img/reboot.png) |
| ![problems](docs/img/problems.png) | ![ci](docs/img/ci.png) | ![hdd](docs/img/hdd.png) | ![zfs](docs/img/zfs.png) |
| ![External metrics](docs/img/external.png) | ![Temperatures](docs/img/temps.png) | ![Workloads](docs/img/load.png) | ![Space](docs/img/space.png) |

## What you see

Choose the page order and timing in TOML. Contextual pages appear when
relevant. Critical service or storage failures can trigger a full-screen
**ALARM**. By default, only the title flashes. On boot a
**STARTUP** page lists watched services that aren't up yet. On poweroff or
reboot, an `ExecStopPost` hook draws **SHUTDOWN / REBOOT** progress until
every watched service is down.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/nietonchique/aoostar-lcd/main/packaging/install.sh | sudo sh
```

The installer checks the download and uses a DEB, RPM or tarball. On Arch,
update an existing pacman package through its package manager. For a fresh
install, the script uses the tarball. Or build from source:

```bash
cargo build --locked --release -p aoostar-lcd
sudo install -Dm755 target/release/aoostar-lcd /usr/local/bin/aoostar-lcd
sudo install -Dm644 config.example.toml /etc/aoostar-lcd.toml   # edit it
sudo install -Dm644 dist/aoostar-lcd.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now aoostar-lcd
```

Available as [`aoostar-lcd-bin`](https://aur.archlinux.org/packages/aoostar-lcd-bin) on AUR,
plus `.deb` and `.rpm` on the [releases page](https://github.com/nietonchique/aoostar-lcd/releases).

## Languages

`i18n/en.toml`, `ru.toml`, `uk.toml`, `pl.toml`, `de.toml`, `fr.toml`,
`es.toml`, `tr.toml`, `zh.toml`, `ko.toml` — embedded in the binary.
`[display] language = "auto"` (the default) picks from the system locale and
falls back to English. Add or override any language by dropping a TOML file
into `[display] i18n_dir` — no rebuild needed. CJK text renders via subset
Noto Sans SC/KR fonts.

## Docs

- **[Data sources](docs/data-sources.md)** — inputs and refresh intervals.
- **[Configuration](config.example.toml)** — annotated settings and examples.
- **[Boot and power transitions](docs/boot-shutdown.md)** — why the unit is
  wired the way it is.
- **[Release runbook](packaging/README.md)** — how to cut a version, tag,
  update AUR.

## CLI

`run` drives the panel · `check` validates config without touching it ·
`snapshot` prints JSON · `preview` renders pages to PNG from a fixture ·
`shutdown` tracks poweroff/reboot progress · `off` blanks the panel.

## Development

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Offline preview of every page
cargo run -p aoostar-lcd -- preview --config config.example.toml \
  --fixture crates/aoostar-lcd/fixtures/busy.json --out-dir /tmp/lcd
```

Layout regressions are caught by pixel-level tests that render pages and
measure the actual PNG output (ink symmetry, card spacing, meter insets).

## License

MIT OR Apache-2.0. Roboto Condensed and Noto Sans subsets under SIL OFL.
Serial protocol from [zehnm/aoostar-rs](https://github.com/zehnm/aoostar-rs).
