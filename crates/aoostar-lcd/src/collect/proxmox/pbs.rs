//! Proxmox Backup Server read-only API collectors.
//!
//! Uses only read-only endpoints:
//! * `GET /api2/json/status/datastore-usage` (requires `Datastore.Audit` on `/datastore`)
//! * `GET /api2/json/nodes/{node}/tasks?limit=500` (requires `Sys.Audit` on `/system/tasks`)

use serde::Deserialize;

use crate::config::proxmox::ProxmoxConfig;
use crate::model::proxmox::{Resources, Storage, Task, TaskKind, TaskResult, Tasks};

use super::Client;

/// Number of recent task entries requested from `/nodes/{node}/tasks`.
///
/// PBS iterates active tasks first and then finished tasks newest-first, so a
/// single bounded request captures all running tasks plus enough history to
/// cover daily and weekly verify/sync/prune/GC jobs without risking the
/// response size limit.
const TASK_HISTORY_LIMIT: usize = 500;

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct RawDatastoreStatus {
    #[serde(default)]
    store: String,
    #[serde(default)]
    total: Option<i64>,
    #[serde(default)]
    used: Option<i64>,
    #[serde(default)]
    avail: Option<i64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    mount_status: Option<String>,
    #[serde(default)]
    backend_type: Option<String>,
}

#[derive(Deserialize)]
struct RawTask {
    #[serde(default)]
    worker_type: String,
    #[serde(default)]
    worker_id: Option<String>,
    #[serde(default)]
    starttime: i64,
    #[serde(default)]
    endtime: Option<i64>,
    #[serde(default)]
    status: Option<String>,
}

pub(super) fn resources(client: &Client, config: &ProxmoxConfig) -> anyhow::Result<Resources> {
    let raw: Vec<RawDatastoreStatus> = client.get("/status/datastore-usage")?;
    Ok(parse_resources(&raw, &config.node))
}

pub(super) fn tasks(client: &Client, config: &ProxmoxConfig) -> anyhow::Result<Tasks> {
    let path = format!("/nodes/{}/tasks?limit={TASK_HISTORY_LIMIT}", config.node);
    let raw: Vec<RawTask> = client.get(&path)?;
    Ok(parse_tasks(&raw, config))
}

fn parse_resources(items: &[RawDatastoreStatus], node: &str) -> Resources {
    let mut storage = Vec::with_capacity(items.len());
    for item in items {
        let name = item.store.trim();
        if name.is_empty() {
            continue;
        }
        let has_error = item
            .error
            .as_deref()
            .is_some_and(|err| !err.trim().is_empty());
        let not_mounted = item
            .mount_status
            .as_deref()
            .map(str::trim)
            .is_some_and(|status| {
                status.eq_ignore_ascii_case("notmounted")
                    || status.eq_ignore_ascii_case("not-mounted")
            });
        let has_negative = [item.total, item.used, item.avail]
            .into_iter()
            .flatten()
            .any(|bytes| bytes < 0);

        let backend = item
            .backend_type
            .as_deref()
            .map(str::trim)
            .filter(|ty| !ty.is_empty())
            .unwrap_or("datastore")
            .to_owned();

        let (available, used, total) = if has_error || not_mounted || has_negative {
            (Some(false), None, None)
        } else {
            let raw_total = item.total.and_then(|v| u64::try_from(v).ok());
            let raw_used = item.used.and_then(|v| u64::try_from(v).ok());
            let raw_avail = item.avail.and_then(|v| u64::try_from(v).ok());

            let total =
                raw_total.or_else(|| raw_used.zip(raw_avail).map(|(u, a)| u.saturating_add(a)));
            let used = raw_used.or_else(|| total.zip(raw_avail).map(|(t, a)| t.saturating_sub(a)));
            let available =
                (raw_total.is_some() || raw_used.is_some() || raw_avail.is_some()).then_some(true);
            (available, used, total)
        };

        storage.push(Storage {
            name: name.to_owned(),
            node: node.to_owned(),
            backend,
            available,
            used,
            total,
        });
    }
    storage.sort_by(|a, b| a.name.cmp(&b.name));
    Resources {
        guests: Vec::new(),
        storage,
    }
}

fn parse_tasks(items: &[RawTask], config: &ProxmoxConfig) -> Tasks {
    let mut active = Vec::new();
    let mut completed = Vec::new();

    for raw in items {
        let worker_type = raw.worker_type.trim();
        let kind = classify_kind(worker_type);
        if kind == TaskKind::Backup && !config.backups.enabled {
            continue;
        }

        let running = is_active(raw);
        if !running && !is_tracked_recent(kind) {
            continue;
        }
        let task = Task {
            kind,
            target: format_target(kind, worker_type, raw.worker_id.as_deref(), &config.node),
            guest_id: None,
            started_at: raw.starttime,
            ended_at: raw.endtime,
            result: parse_status(raw.status.as_deref()),
        };
        if running {
            active.push(task);
        } else {
            completed.push(task);
        }
    }
    super::history::summarize(active, completed)
}

fn classify_kind(worker_type: &str) -> TaskKind {
    match worker_type {
        "backup" | "tape-backup" | "tape-backup-job" => TaskKind::Backup,
        "verify" | "verificationjob" | "verify_group" | "verify_snapshot" => TaskKind::Verify,
        "sync" | "syncjob" => TaskKind::Sync,
        "prune" | "prunejob" => TaskKind::Prune,
        "garbage_collection" => TaskKind::Gc,
        "reader" | "tape-restore" => TaskKind::Restore,
        _ => TaskKind::Other,
    }
}

const fn is_tracked_recent(kind: TaskKind) -> bool {
    matches!(
        kind,
        TaskKind::Backup | TaskKind::Verify | TaskKind::Sync | TaskKind::Prune | TaskKind::Gc
    )
}

fn is_active(raw: &RawTask) -> bool {
    raw.endtime.is_none()
        && raw
            .status
            .as_deref()
            .map(str::trim)
            .is_none_or(|status| status.is_empty() || status.eq_ignore_ascii_case("running"))
}

fn parse_status(status: Option<&str>) -> Option<TaskResult> {
    let status = status?.trim();
    if status.is_empty()
        || status.eq_ignore_ascii_case("unknown")
        || status.eq_ignore_ascii_case("running")
    {
        None
    } else if status == "OK" {
        Some(TaskResult::Ok)
    } else if status.starts_with("WARNINGS:") || status.eq_ignore_ascii_case("warning") {
        Some(TaskResult::Warning)
    } else {
        Some(TaskResult::Error)
    }
}

fn format_target(kind: TaskKind, worker_type: &str, worker_id: Option<&str>, node: &str) -> String {
    let Some(raw) = worker_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return if kind == TaskKind::Other && !worker_type.is_empty() {
            worker_type.to_owned()
        } else {
            node.to_owned()
        };
    };

    match worker_type {
        "syncjob" => normalize_sync_target(raw),
        "prune" | "prunejob" => normalize_prune_target(raw),
        "verify_snapshot" | "reader" => strip_snapshot_timestamp(raw).to_owned(),
        _ => raw.to_owned(),
    }
}

/// Condenses PBS `syncjob` worker IDs (`remote:remote_store:local_store:[ns]:job_id`
/// or legacy 4-part `remote:remote_store:local_store:job_id`) to `local_store[/ns]:job_id`.
fn normalize_sync_target(raw: &str) -> String {
    let mut parts = raw.split(':');
    match (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) {
        (Some(_remote), Some(_remote_store), Some(local_store), Some(ns), Some(job_id), None)
            if !local_store.is_empty() && !job_id.is_empty() =>
        {
            if ns.is_empty() {
                format!("{local_store}:{job_id}")
            } else {
                format!("{local_store}/{ns}:{job_id}")
            }
        }
        (Some(_remote), Some(_remote_store), Some(local_store), Some(job_id), None, None)
            if !local_store.is_empty() && !job_id.is_empty() =>
        {
            format!("{local_store}:{job_id}")
        }
        _ => raw.to_owned(),
    }
}

/// Cleans empty-namespace colons emitted by PBS 3/4 prune tasks
/// (for example `store:` -> `store`, `store::host/node` -> `store:host/node`).
fn normalize_prune_target(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(':');
    if let Some((store, rest)) = trimmed.split_once("::") {
        format!("{store}:{rest}")
    } else {
        trimmed.to_owned()
    }
}

/// Strips trailing hex snapshot timestamps from `verify_snapshot` and `reader`
/// worker IDs (`store:vm/100/66DED70D` -> `store:vm/100`) so repeated runs
/// against the same backup group deduplicate cleanly.
fn strip_snapshot_timestamp(raw: &str) -> &str {
    let Some((prefix, tail)) = raw.rsplit_once('/') else {
        return raw;
    };
    if prefix.contains(':')
        && prefix.contains('/')
        && (8..=16).contains(&tail.len())
        && tail.bytes().all(|b| b.is_ascii_hexdigit())
    {
        prefix
    } else {
        raw
    }
}

#[cfg(test)]
mod tests;
