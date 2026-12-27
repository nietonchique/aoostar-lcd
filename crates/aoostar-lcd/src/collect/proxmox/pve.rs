//! Proxmox VE read-only API adapters: cluster resources, local node tasks, and cluster status.

use std::collections::HashSet;

use serde::Deserialize;
use serde::de::{self, Deserializer};

use super::Client;
use crate::config::proxmox::ProxmoxConfig;
use crate::model::proxmox::{
    Cluster, Guest, GuestKind, GuestState, Node, Resources, Storage, Task, TaskKind, TaskResult,
    Tasks,
};

const ACTIVE_TASK_LIMIT: usize = 100;
const BACKUP_ARCHIVE_LIMIT: usize = 200;

/// Fetches all cluster-wide guests and storage entries in a single `/cluster/resources` call.
///
/// Preserves guests and storage across all nodes so the parent policy can correlate migrations
/// and cluster-wide guest state before applying display scope and ignore filters. Only templates
/// are filtered here according to `config.show_templates`.
pub(super) fn resources(client: &Client, config: &ProxmoxConfig) -> anyhow::Result<Resources> {
    let entries: Vec<RawResource> = client.get("/cluster/resources")?;
    Ok(parse_resources(&entries, config))
}

/// Fetches active tasks and (when enabled) recent archived backup tasks for `config.node`.
pub(super) fn tasks(client: &Client, config: &ProxmoxConfig) -> anyhow::Result<Tasks> {
    let active_entries: Vec<RawTask> = client.get(&active_tasks_path(&config.node))?;
    let archive_entries = if config.backups.enabled {
        client.get(&backup_archive_path(&config.node))?
    } else {
        Vec::new()
    };
    Ok(parse_tasks(&active_entries, &archive_entries, config))
}

/// Fetches cluster quorum and member state from `/cluster/status`.
///
/// Standalone nodes omit the `cluster` entry in `/cluster/status` and return `Cluster::default()`
/// with an empty node list.
pub(super) fn cluster(client: &Client, config: &ProxmoxConfig) -> anyhow::Result<Cluster> {
    if !config.monitors_cluster() {
        return Ok(Cluster::default());
    }
    let entries: Vec<RawClusterEntry> = client.get("/cluster/status")?;
    Ok(parse_cluster(&entries))
}

fn active_tasks_path(node: &str) -> String {
    format!("/nodes/{node}/tasks?source=active&limit={ACTIVE_TASK_LIMIT}")
}

fn backup_archive_path(node: &str) -> String {
    format!("/nodes/{node}/tasks?source=archive&typefilter=vzdump&limit={BACKUP_ARCHIVE_LIMIT}")
}

#[derive(Deserialize)]
struct RawResource {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    vmid: Option<u32>,
    name: Option<String>,
    node: Option<String>,
    status: Option<String>,
    lock: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_pve_bool")]
    template: Option<bool>,
    cpu: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    mem: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    maxmem: Option<u64>,
    storage: Option<String>,
    plugintype: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    disk: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    maxdisk: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_pve_bool")]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_pve_bool")]
    active: Option<bool>,
}

fn parse_resources(entries: &[RawResource], config: &ProxmoxConfig) -> Resources {
    let offline_nodes: HashSet<&str> = entries
        .iter()
        .filter(|entry| {
            entry.kind.as_deref() == Some("node")
                && trimmed_non_empty(entry.status.as_deref())
                    .is_some_and(|status| status.eq_ignore_ascii_case("offline"))
        })
        .filter_map(|entry| trimmed_non_empty(entry.node.as_deref()))
        .collect();

    let mut guests = Vec::new();
    let mut storage = Vec::new();

    for raw in entries {
        match raw.kind.as_deref() {
            Some("qemu") => {
                if let Some(guest) = parse_guest(raw, GuestKind::Vm, config, &offline_nodes) {
                    guests.push(guest);
                }
            }
            Some("lxc") => {
                if let Some(guest) = parse_guest(raw, GuestKind::Lxc, config, &offline_nodes) {
                    guests.push(guest);
                }
            }
            Some("storage") => {
                if let Some(store) = parse_storage(raw, &offline_nodes) {
                    storage.push(store);
                }
            }
            _ => {}
        }
    }

    guests.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.node.cmp(&b.node)));
    storage.sort_by(|a, b| a.node.cmp(&b.node).then_with(|| a.name.cmp(&b.name)));

    Resources { guests, storage }
}

fn parse_guest(
    raw: &RawResource,
    kind: GuestKind,
    config: &ProxmoxConfig,
    offline_nodes: &HashSet<&str>,
) -> Option<Guest> {
    let id = raw.vmid.filter(|&vmid| vmid > 0)?;
    if raw.template == Some(true) && !config.show_templates {
        return None;
    }

    let node = trimmed_non_empty(raw.node.as_deref()).unwrap_or_default();
    let name = trimmed_non_empty(raw.name.as_deref())
        .unwrap_or_default()
        .to_owned();
    let node_offline = !node.is_empty() && offline_nodes.contains(node);

    let state = if node_offline {
        GuestState::Unknown
    } else {
        classify_guest_state(raw.status.as_deref(), raw.lock.as_deref())
    };

    // PVE populates synthetic zero CPU/RAM for stopped guests in RRD dumps and may retain
    // stale RRD metrics briefly after a node goes offline; omit live usage in those cases.
    let status_stopped = trimmed_non_empty(raw.status.as_deref())
        .is_some_and(|status| status.eq_ignore_ascii_case("stopped"));
    let live_metrics = !node_offline
        && !status_stopped
        && !matches!(state, GuestState::Stopped | GuestState::Unknown);

    let cpu_percent = if live_metrics {
        raw.cpu
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|fraction| (fraction * 100.0).clamp(0.0, 100.0) as f32)
    } else {
        None
    };
    let mem_used = if live_metrics { raw.mem } else { None };
    let mem_total = raw.maxmem.filter(|&bytes| bytes > 0);

    Some(Guest {
        id,
        kind,
        name,
        node: node.to_owned(),
        state,
        cpu_percent,
        mem_used,
        mem_total,
    })
}

fn classify_guest_state(status: Option<&str>, lock: Option<&str>) -> GuestState {
    if trimmed_non_empty(lock).is_some_and(|value| value.eq_ignore_ascii_case("migrate")) {
        return GuestState::Migrating;
    }
    let Some(status) = trimmed_non_empty(status) else {
        return GuestState::Unknown;
    };
    if status.eq_ignore_ascii_case("running") {
        GuestState::Running
    } else if status.eq_ignore_ascii_case("stopped") {
        GuestState::Stopped
    } else if status.eq_ignore_ascii_case("paused")
        || status.eq_ignore_ascii_case("suspended")
        || status.eq_ignore_ascii_case("prelaunch")
    {
        GuestState::Paused
    } else if status.eq_ignore_ascii_case("inmigrate")
        || status.eq_ignore_ascii_case("postmigrate")
        || status.eq_ignore_ascii_case("finish-migrate")
        || status.eq_ignore_ascii_case("migrating")
    {
        GuestState::Migrating
    } else {
        GuestState::Unknown
    }
}

fn parse_storage(raw: &RawResource, offline_nodes: &HashSet<&str>) -> Option<Storage> {
    let (id_node, id_storage) = parse_storage_id(raw.id.as_deref());
    let name = trimmed_non_empty(raw.storage.as_deref())
        .or(id_storage)?
        .to_owned();
    let node = trimmed_non_empty(raw.node.as_deref())
        .or(id_node)
        .unwrap_or_default();
    let backend = trimmed_non_empty(raw.plugintype.as_deref())
        .unwrap_or_default()
        .to_owned();

    let node_offline = !node.is_empty() && offline_nodes.contains(node);
    let available = if node_offline || raw.enabled == Some(false) || raw.active == Some(false) {
        Some(false)
    } else {
        classify_storage_status(raw.status.as_deref())
    };

    let (used, total) = if available == Some(false) {
        (None, None)
    } else {
        let total = raw.maxdisk.filter(|&bytes| bytes > 0);
        let used = if total.is_some() { raw.disk } else { None };
        (used, total)
    };

    Some(Storage {
        name,
        node: node.to_owned(),
        backend,
        available,
        used,
        total,
    })
}

fn parse_storage_id(id: Option<&str>) -> (Option<&str>, Option<&str>) {
    let Some(rest) = id.and_then(|value| value.trim().strip_prefix("storage/")) else {
        return (None, None);
    };
    let Some((node, store)) = rest.split_once('/') else {
        return (None, None);
    };
    (
        trimmed_non_empty(Some(node)),
        trimmed_non_empty(Some(store)),
    )
}

fn classify_storage_status(status: Option<&str>) -> Option<bool> {
    let status = trimmed_non_empty(status)?;
    if status.eq_ignore_ascii_case("available") {
        Some(true)
    } else if status.eq_ignore_ascii_case("unavailable")
        || status.eq_ignore_ascii_case("disabled")
        || status.eq_ignore_ascii_case("offline")
        || status.eq_ignore_ascii_case("inactive")
        // PVE `/cluster/resources` reports enabled storages with no active `pvestatd` RRD
        // (unreachable/unmounted/inactive) as `status: "unknown"` with no disk metrics.
        || status.eq_ignore_ascii_case("unknown")
    {
        Some(false)
    } else {
        None
    }
}

#[derive(Deserialize)]
struct RawTask {
    #[serde(default)]
    upid: Option<String>,
    #[serde(default)]
    node: Option<String>,
    #[serde(rename = "type")]
    task_type: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    starttime: Option<i64>,
    #[serde(default)]
    endtime: Option<i64>,
    #[serde(default)]
    status: Option<String>,
}

fn parse_tasks(
    active_entries: &[RawTask],
    archive_entries: &[RawTask],
    config: &ProxmoxConfig,
) -> Tasks {
    let mut active = Vec::new();
    let mut seen_active_upids = HashSet::new();
    let mut completed_backups = Vec::new();

    // Active entries can finish before the archive flush. Conversely a missing
    // status in the archive means a failed task, not a running one.
    for (entries, archived) in [(active_entries, false), (archive_entries, true)] {
        for raw in entries {
            if !archived
                && let Some(upid) = trimmed_non_empty(raw.upid.as_deref())
                && !seen_active_upids.insert(upid)
            {
                continue;
            }
            let Some(started_at) = task_starttime(raw) else {
                continue;
            };
            let ended_at = raw.endtime.filter(|&ts| ts > 0);
            let status = trimmed_non_empty(raw.status.as_deref());
            let running = ended_at.is_none()
                && status.map_or(!archived, |s| s.eq_ignore_ascii_case("RUNNING"));
            let task_type = task_type_str(raw);
            let kind = classify_task_kind(task_type);
            let backup = kind == TaskKind::Backup;
            if (backup && !config.backups.enabled) || (archived && running) || (!running && !backup)
            {
                continue;
            }
            let task = Task {
                kind,
                target: task_target(raw, &config.node),
                guest_id: extract_guest_id(task_type, kind, raw.id.as_deref()),
                started_at,
                ended_at,
                result: (!running).then(|| classify_completed_status(status)),
            };
            if running {
                active.push(task);
            } else {
                completed_backups.push(task);
            }
        }
    }
    super::history::summarize(active, completed_backups)
}

fn task_starttime(raw: &RawTask) -> Option<i64> {
    raw.starttime
        .filter(|&ts| ts > 0)
        .or_else(|| upid_field(raw.upid.as_deref()?, 4).and_then(parse_upid_hex_ts))
}

fn task_type_str(raw: &RawTask) -> Option<&str> {
    trimmed_non_empty(raw.task_type.as_deref())
        .or_else(|| raw.upid.as_deref().and_then(|upid| upid_field(upid, 5)))
}

fn upid_field(upid: &str, index: usize) -> Option<&str> {
    // UPID:<node>:<pid>:<pstart>:<starttime_hex>:<type>:<id>:<user>:
    upid.trim().split(':').nth(index).filter(|s| !s.is_empty())
}

fn parse_upid_hex_ts(hex: &str) -> Option<i64> {
    if hex.len() > 16 {
        return None;
    }
    i64::from_str_radix(hex, 16).ok().filter(|&ts| ts > 0)
}

fn task_target(raw: &RawTask, default_node: &str) -> String {
    if let Some(id) = trimmed_non_empty(raw.id.as_deref()) {
        return id.to_owned();
    }
    trimmed_non_empty(raw.node.as_deref())
        .unwrap_or(default_node)
        .to_owned()
}

fn classify_task_kind(task_type: Option<&str>) -> TaskKind {
    match trimmed_non_empty(task_type) {
        Some("vzdump") => TaskKind::Backup,
        Some(
            "qmigrate" | "vzmigrate" | "hamigrate" | "migrateall" | "bulk-migrate"
            | "qmremote-migrate" | "vzremote-migrate",
        ) => TaskKind::Migration,
        Some("qmrestore" | "vzrestore") => TaskKind::Restore,
        Some(
            "qmsnapshot" | "vzsnapshot" | "qmdelsnapshot" | "vzdelsnapshot" | "qmrollback"
            | "vzrollback",
        ) => TaskKind::Snapshot,
        _ => TaskKind::Other,
    }
}

fn extract_guest_id(task_type: Option<&str>, kind: TaskKind, raw_id: Option<&str>) -> Option<u32> {
    let is_guest_task = matches!(
        kind,
        TaskKind::Backup | TaskKind::Migration | TaskKind::Restore | TaskKind::Snapshot
    ) || trimmed_non_empty(task_type)
        .is_some_and(|ty| ty.starts_with("qm") || ty.starts_with("vz") || ty.starts_with("ha"));
    if !is_guest_task {
        return None;
    }

    let id = trimmed_non_empty(raw_id)?;
    let numeric = id
        .strip_prefix("vm:")
        .or_else(|| id.strip_prefix("ct:"))
        .or_else(|| id.strip_prefix("VM:"))
        .or_else(|| id.strip_prefix("CT:"))
        .unwrap_or(id);
    if !numeric.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    numeric.parse::<u32>().ok().filter(|&vmid| vmid > 0)
}

fn classify_completed_status(status: Option<&str>) -> TaskResult {
    let Some(status) = status else {
        // Missing status on a completed/archived task indicates an abrupt stop or corrupt log;
        // never treat it as Ok.
        return TaskResult::Error;
    };
    if status == "OK" {
        return TaskResult::Ok;
    }
    if let Some(rest) = status
        .strip_prefix("WARNINGS:")
        .or_else(|| status.strip_prefix("warnings:"))
    {
        let count = rest.trim();
        if !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit()) {
            return TaskResult::Warning;
        }
    }
    TaskResult::Error
}

#[derive(Deserialize)]
struct RawClusterEntry {
    #[serde(rename = "type")]
    kind: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_pve_bool")]
    quorate: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_opt_pve_bool")]
    online: Option<bool>,
}

fn parse_cluster(entries: &[RawClusterEntry]) -> Cluster {
    let mut cluster_meta: Option<(String, Option<bool>)> = None;
    let mut nodes = Vec::new();

    for entry in entries {
        match entry.kind.as_deref() {
            Some("cluster") => {
                let name = trimmed_non_empty(entry.name.as_deref())
                    .unwrap_or_default()
                    .to_owned();
                cluster_meta = Some((name, entry.quorate));
            }
            Some("node") => {
                if let Some(name) = trimmed_non_empty(entry.name.as_deref()) {
                    nodes.push(Node {
                        name: name.to_owned(),
                        online: entry.online,
                    });
                }
            }
            _ => {}
        }
    }

    let Some((name, quorate)) = cluster_meta else {
        return Cluster::default();
    };
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    Cluster {
        name,
        quorate,
        nodes,
    }
}

fn trimmed_non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPveBool {
    Bool(bool),
    Int(i64),
    Str(String),
}

fn deserialize_opt_pve_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    match Option::<RawPveBool>::deserialize(deserializer)? {
        None => Ok(None),
        Some(RawPveBool::Bool(value)) => Ok(Some(value)),
        Some(RawPveBool::Int(0)) => Ok(Some(false)),
        Some(RawPveBool::Int(1)) => Ok(Some(true)),
        Some(RawPveBool::Int(other)) => Err(de::Error::custom(format!("invalid PVE bool {other}"))),
        Some(RawPveBool::Str(text)) => match text.trim() {
            "" => Ok(None),
            "0" | "false" | "FALSE" => Ok(Some(false)),
            "1" | "true" | "TRUE" => Ok(Some(true)),
            _ => Err(de::Error::custom("invalid PVE bool string")),
        },
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPveBytes {
    Unsigned(u64),
    Signed(i64),
    Float(f64),
}

fn deserialize_opt_u64<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(match Option::<RawPveBytes>::deserialize(deserializer)? {
        Some(RawPveBytes::Unsigned(value)) => Some(value),
        Some(RawPveBytes::Signed(value)) => u64::try_from(value).ok(),
        Some(RawPveBytes::Float(value)) if value.is_finite() && value >= 0.0 => {
            Some(value.round() as u64)
        }
        None | Some(RawPveBytes::Float(_)) => None,
    })
}

#[cfg(test)]
mod tests;
