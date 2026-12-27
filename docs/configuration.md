# Configuration

Copy [config.example.toml](../config.example.toml) to `/etc/aoostar-lcd.toml` on a new installation. Set `display.device` to your panel’s serial path. `aoostar-lcd check --config /etc/aoostar-lcd.toml` validates the profile and collects one sample without opening the panel. Restart the service to apply changes.

## Rotation

Edit the existing `[display]` table. For example, this rotation shows Home for 15 seconds, Problems when needed, then Space for 8 seconds.

```toml
[display]
device = "/dev/serial/by-id/usb-Synwit_USB_Virtual_COM-if00"
language = "auto"
pages = ["home", "problems", "space"]
page_seconds = 8

[display.durations]
home = 15
```

Include at least one of `home`, `temps`, `load` or `space`. Each page can occur once. Omit `pages` for the default order. Home normally gets twice `page_seconds`. Startup and alarms take over automatically.

## Services and alerts

- List required systemd units under `services.units`. A disabled, masked or missing unit on this list still counts. Aliases count once.
- Template prefixes end in `@`. The default `template_scope = "enabled"` watches active and enabled instances. Choose `"loaded"` to watch every loaded instance. Discovery skips masked units.
- `failed_units = "off"` disables the extra failed-unit scan. Failed oneshots and optional mounts normally appear as failed jobs.
- Create `<maintenance_dir>/<subject>` or `<maintenance_dir>/ALL` during planned downtime. Remove the marker when maintenance ends. Set `alerts.local_node` to apply markers to local Grafana outages. Remote outages remain visible.
- Grafana uses `alerts.labels` to read the subject, node, family and severity. A critical alert and a warning outage for one service stay separate. Only a critical outage can trigger a service alarm.

## Storage and alarms

Use `[[disk]]` with a stable `/dev/disk/by-id/` path, `[[volume]]` for filesystem space and `zfs.pools` for pool health. Thresholds are inclusive `[warning, critical]` pairs. A busy HDD, self-test or active pool scan brings storage pages into rotation.

`[alarms]` controls full-screen warnings for services, missing disks, SMART failures, unhealthy pools and pool errors, including errors on an `ONLINE` pool. Turning a rule off keeps the event on Problems. `flash = "title"` pulses the heading, `"full"` flashes the screen and `"off"` keeps the heading red.

See [data sources](data-sources.md) for sensors, CI jobs, polling and local JSON files.
