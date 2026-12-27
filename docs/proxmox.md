# Proxmox VE and Backup Server

Run the service on the machine connected to the LCD. Choose one API per host. CPU, RAM, disk temperatures and other Linux readings always describe the local machine. Existing installations without a `[proxmox]` section make no Proxmox requests.

## Install on the host

Download `proxmox.sh`, the `.deb` and `SHA256SUMS.txt` from the [same release](https://github.com/nietonchique/aoostar-lcd/releases/latest). In a clean directory, verify both files with `sha256sum --check --ignore-missing SHA256SUMS.txt` and rename the package to `aoostar-lcd.deb` for the commands below.

To build from source instead, use the [host installer](../packaging/proxmox.sh) and a compatible Debian system with the project toolchain, `cargo-deb`, `dpkg-dev`, `pkg-config` and `libudev-dev`.

```sh
cargo build --locked --release -p aoostar-lcd
cargo deb -p aoostar-lcd --no-build --output aoostar-lcd.deb
```

Copy `packaging/proxmox.sh` and `aoostar-lcd.deb` to the host. Run as root with `jq` and `openssl` installed. On VE, the following commands preview the settings and then create a dedicated read-only account, install the package and start the panel.

```sh
bash proxmox.sh install --deb ./aoostar-lcd.deb --provision-pve-token --dry-run
bash proxmox.sh install --deb ./aoostar-lcd.deb --provision-pve-token
```

Provisioning creates `aoostar-lcd@pve` and a privilege-separated token named `lcd`. Both receive `PVEAuditor` on `/`. Provisioning stops if the account, ACLs or token file already exist. For an existing token or PBS, prepare the token file first and omit `--provision-pve-token`.

The installer detects the product, certificate, Synwit serial device, disks and ZFS pools. New profiles use `language = "auto"`. Use `--kind pve` or `--kind pbs` on a host with both products. Use `--device` for a different serial path. The installer checks the proposed profile against the API before replacing the config, saves a dated backup and waits for a new LCD heartbeat on startup.

## Read-only access

Assign audit access to both the account and its token. VE requires visibility of all monitored guests, storage and node tasks. For PBS use the `Audit` role on `/` so the panel can also see tasks owned by other users. A restricted token can silently omit resources.

Store one line in `/etc/aoostar-lcd/proxmox.token`, owned by root with mode `0600` or `0400`. Use a regular file. Keep the token out of TOML, command arguments and shell history. Replace it atomically to rotate credentials. The next request reads the new file.

| Product | File format | Default trust file |
|---|---|---|
| VE | `user@pve!tokenid=secret` | `/etc/pve/pve-root-ca.pem` |
| PBS | `user@pbs!tokenid:secret` | `/etc/proxmox-backup/proxy.pem` for the default self-signed server certificate |

Use an HTTPS origin whose hostname or IP matches the certificate. For a private CA supply `--ca-file /path/to/ca.pem`. For a public certificate omit `ca_file` or pass `--ca-file ''`. Restart the service after replacing the trust file. Requests use the configured origin directly and reject redirects.

## Configure manually

See the [example profile](../config.example.toml) for VE. For a standalone PBS host, add the following to `/etc/aoostar-lcd.toml` and run `aoostar-lcd check --config /etc/aoostar-lcd.toml`.

```toml
[proxmox]
kind = "pbs"
node = "localhost"
url = "https://localhost:8007"
ca_file = "/etc/proxmox-backup/proxy.pem"
token_file = "/etc/aoostar-lcd/proxmox.token"
```

| Page | Contents |
|---|---|
| `pve` | Running and total VM and LXC counts, host CPU and RAM |
| `pve_guests` | Up to four guests sorted by `guests.sort` (`cpu`, `memory` or `id`) |
| `proxmox_storage` | Free space, usage and availability of VE storage or PBS datastores |
| `proxmox_tasks` | Running jobs with elapsed time, latest results and their age |
| `pve_cluster` | Quorum and node status when a cluster exists |

The default rotation includes applicable pages automatically. Add these names to an existing `display.pages` list if you use a custom rotation. To preview without an LCD or credentials, run the following from the project root. Other fixtures include `pve-standalone.json` and `pbs.json`.

```sh
cargo run -p aoostar-lcd -- preview --config config.example.toml \
  --fixture crates/aoostar-lcd/fixtures/pve.json --out-dir /tmp/pve-lcd
```

## Health rules

- VE defaults to `scope = "local"`. Select `"cluster"` to include remote guests and storage. Tasks always belong to the configured node. Set `cluster = "off"` to skip quorum polling. Lost quorum triggers an outage.
- `guests.ignore` excludes VMIDs from the dashboard. Stopped guests count toward totals, and `show_stopped` includes them in the top list. Templates are excluded unless `show_templates` is enabled. These options apply to VE.
- A VMID in `guests.required` triggers an outage after two fresh observations of a stopped, paused or missing guest. A running guest on another node or an active migration for that VMID prevents the alarm. Planned downtime uses [maintenance markers](configuration.md#services-and-alerts) such as `PVE 101`.
- `storage.required` lists storage names. Missing or offline required storage triggers an outage. Other offline storage raises a warning. Capacity uses `thresholds.space_used_percent`. A marker such as `PVE pve01:local` covers the offline store on that node.
- Failed jobs raise warnings. `backups.max_age_hours` checks the latest successful backup across targets in the returned history. It cannot certify coverage of each guest. VE reads up to 200 archived backups and 100 active tasks. PBS reads up to 500 tasks, including verification, sync, prune and garbage collection. Set `backups.enabled = false` to exclude backup jobs and leave the age limit unset.
- Resources, tasks and cluster state expire independently after `sources.grace_intervals` polls. `check` reports a failed API request immediately. Set `[sources.proxmox] enabled = false` to stop all Proxmox polling.

## Manage the installation

```sh
bash proxmox.sh diagnose
bash proxmox.sh configure --device /dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00
bash proxmox.sh preview --out-dir /tmp/lcd
bash proxmox.sh update --deb ./aoostar-lcd.deb
bash proxmox.sh remove
```

An update preserves the config. Removal keeps the config, token file and API account. Revoke the token separately when retiring a display.
