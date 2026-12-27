# Data sources

The panel samples `/proc` and NVMe temperatures on each tick. Other sources poll independently. In `[sources.<id>]`, set `interval_secs` to change the interval or `enabled = false` to skip the source entirely. The [example](../config.example.toml) disables Docker and GPU polling.

| Source ID | Default interval | Input |
|---|---|---|
| `hwmon` | 1 s | CPU and RAM temperatures, fans |
| `volumes` | 1 s | Configured `[[volume]]` paths |
| `datasets` | 1 s | Dataset I/O for configured ZFS pools |
| `cgroups` | 2 s | CPU and memory use by workload |
| `systemd` | 5 s | Unit state, failures and maintenance markers |
| `docker` | 5 s | Container health and running CI jobs |
| `gpu` | 5 s | First NVIDIA GPU or `device` by index, UUID or PCI bus ID |
| [`proxmox`](proxmox.md) | 10 s | VE guests and storage or PBS datastores. Tasks poll every 10 s and VE cluster status every 15 s, each with a separate expiry time. |
| `alerts` | 15 s | Grafana alerts using a token from `alerts.token_file` |
| `pools` | 30 s | `zpool` health, errors, capacity and scans |
| `queue` | 30 s | Prometheus queue queries |
| `smart` | 60 s | `smartctl` health, temperatures and self-tests for configured HDDs |

Use `sources.hwmon` chip and CPU label lists to override sensor detection. An empty list disables that category.

## Missing data

Readings expire after `sources.grace_intervals` polling intervals (default 3). Stale values show as `--`. A required source also raises a warning if it fails to produce fresh data. Explicitly enabling a source makes it required by default. Set `required = false` for optional hardware. `snapshot` and `check` wait up to `sources.snapshot_timeout_secs` (default 30 s) for workers.

## CI and Grafana

Set `sources.docker.enabled = true` and `ci.providers = ["woodpecker", "gitea"]` to show both providers. The first match wins. Ephemeral jobs appear on CI. Persistent runners still receive health checks.

- Woodpecker uses step labels and selected `CI_*` fields. The default provider list contains only Woodpecker.
- Gitea Actions uses configured labels or a full container name match outside Compose. See `[ci.gitea]` in the example for the `task`, `workflow` and `job` groups.
- Queue polling requires both `ci.prometheus_url` and `ci.queue_query`. `ci.oldest_query` returns the oldest wait in seconds.
- Use direct HTTPS endpoints for Grafana and Prometheus. The client verifies certificates and skips redirects. Keep the Grafana token readable only by the service account.

## Local JSON

Configure a unique `[[external]]` ID and an absolute file path outside `/proc`, `/sys` and `/dev`. Use a regular file up to 64 KiB. Replace it atomically, filling `timestamp` with current Unix seconds on every update.

```json
{"version":1,"timestamp":1798371213,"metrics":[{"label":"UPS","value":"81 %"}],"alerts":[{"subject":"Battery","severity":"warning","detail":"On battery","class":"alert"}]}
```

Both arrays are optional. The External page cycles through groups of three metrics in file and array order. Alerts accept `warning` or `critical`. Only `allow_outage = true` permits `class = "outage"` to trigger a service alarm.

Set `max_age_secs` at least as high as `interval_secs`. If updates stop or fail validation, the last valid data expires at `timestamp + max_age_secs` and a warning appears. `sources.max_external` defaults to eight enabled files.
