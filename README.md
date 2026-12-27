# aoostar-lcd

[![CI](https://github.com/nietonchique/aoostar-lcd/actions/workflows/ci.yml/badge.svg)](https://github.com/nietonchique/aoostar-lcd/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/nietonchique/aoostar-lcd?sort=semver)](https://github.com/nietonchique/aoostar-lcd/releases)
[![License](https://img.shields.io/badge/license-MITNC--1.0-blue)](LICENSE)
[![AUR](https://img.shields.io/aur/version/aoostar-lcd-bin)](https://aur.archlinux.org/packages/aoostar-lcd-bin)


Linux status dashboard for the AOOSTAR WTR MAX front LCD (960×376, USB serial).

![rotation](docs/img/rotation.gif)

One systemd service drives the display. The examples
use simulated data, including Gitea Actions and Woodpecker jobs, UPS readings
from a local JSON file, and a service outage.

| | | | |
|---|---|---|---|
| ![home](docs/img/home.png) | ![startup](docs/img/startup.png) | ![alarm](docs/img/alarm.png) | ![reboot](docs/img/reboot.png) |
| ![problems](docs/img/problems.png) | ![ci](docs/img/ci.png) | ![hdd](docs/img/hdd.png) | ![zfs](docs/img/zfs.png) |
| ![External metrics](docs/img/external.png) | ![Temperatures](docs/img/temps.png) | ![Workloads](docs/img/load.png) | ![Space](docs/img/space.png) |

## Features

- **Hardware sensors** — check CPU, RAM, NVIDIA GPU, fan speeds and drive temperatures on the LCD.
- **ZFS and SMART** — spot missing drives, pool errors and failed self-tests. Follow scrubs and resilvers.
- **Service health** — track systemd units, Docker containers and Grafana alerts. Critical failures take over the screen.
- **[Proxmox VE and Backup Server](docs/proxmox.md)** — monitor VMs, LXC containers, storage, backup jobs and cluster quorum.
- **CI pipelines** — see active Gitea Actions and Woodpecker jobs, queue depth and wait time.
- **Custom metrics** — display UPS readings or alerts from a local JSON file.
- **Display controls** — set page order and timing in TOML. Track boot and shutdown progress. USB reconnects automatically.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/nietonchique/aoostar-lcd/main/packaging/install.sh | sudo sh
```

The installer checks the SHA-256 digest of the latest stable x86_64 release.
It uses a DEB on apt systems, an RPM on dnf systems and a tarball elsewhere.
On Arch, update a pacman-owned installation through its package manager.

For a manual build from source, install Rust 1.101 or later, `pkg-config`
and the libudev development files, then run

```bash
cargo build --locked --release -p aoostar-lcd
sudo install -Dm755 target/release/aoostar-lcd /usr/local/bin/aoostar-lcd
sudo install -Dm644 dist/aoostar-lcd.service /etc/systemd/system/
test -e /etc/aoostar-lcd.toml || sudo install -Dm644 config.example.toml /etc/aoostar-lcd.toml
sudo systemctl daemon-reload
```

For either method, set `display.device` and choose your [sources](docs/data-sources.md)
in `/etc/aoostar-lcd.toml` before starting the service.

```sh
sudo aoostar-lcd check --config /etc/aoostar-lcd.toml
sudo systemctl enable --now aoostar-lcd
```

## Languages

Choose a `language` in `[display]`. The example uses `"en"`. Choose `"auto"`
to follow the system locale with an English fallback. Set `i18n_dir` to load
custom translations. See [all translation tables](i18n/).

| Languages | Codes |
|---|---|
| English, German, French, Spanish, Polish, Russian, Ukrainian, Turkish, Chinese, Korean | `en` `de` `fr` `es` `pl` `ru` `uk` `tr` `zh` `ko` |
| Georgian, Eastern Armenian, Azerbaijani, Ossetian (Iron) | `ka` `hy` `az` `os` |
| Abkhaz, Adyghe, Kabardian | `ab` `ady` `kbd` |
| Chechen, Ingush, Avar, Lezgian | `ce` `inh` `av` `lez` |
| Kumyk, Karachay-Balkar, Nogai | `kum` `krc` `nog` |

The 14 Caucasus translations in the last four rows are available in source
builds after v1.2.0. Native-speaker corrections are welcome.

## Docs

- **[Configuration](docs/configuration.md)** — settings and [example TOML](config.example.toml).
- **[Data sources](docs/data-sources.md)** — inputs and refresh intervals.
- **[Boot and power transitions](docs/boot-shutdown.md)** — why the unit is
  wired the way it is.
- **[Release runbook](packaging/README.md)** — how to cut a version, tag,
  update AUR.

## CLI

`run` drives the panel · `check` validates settings and queries configured sources without writing to the LCD ·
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

The application and original project materials are source-available under
[MIT + NO CLAUDE 1.0](LICENSE). Section 2 excludes Anthropic and related
parties and applies to redistributions. Releases through [v1.2.0](https://github.com/nietonchique/aoostar-lcd/releases/tag/v1.2.0)
retain their original MIT or Apache-2.0 terms.

- The `asterctl-lcd` driver by Markus Zehnder ([upstream](https://github.com/zehnm/aoostar-rs))
  remains available under [MIT](crates/asterctl-lcd/LICENSE-MIT) or [Apache-2.0](crates/asterctl-lcd/LICENSE-APACHE).
- Roboto Condensed and [Noto Sans fonts](crates/aoostar-lcd/fonts/OFL-Noto.txt)
  retain the [SIL Open Font License 1.1](crates/aoostar-lcd/fonts/OFL.txt).
