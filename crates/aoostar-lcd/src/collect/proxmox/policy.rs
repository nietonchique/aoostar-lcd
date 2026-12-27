//! Evaluate required guests against the whole cluster before applying the
//! display scope. One stale poll or a migration must not trigger a takeover.
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::collect::systemd::SystemdState;
use crate::config::{
    Level, Tone,
    proxmox::{ProxmoxConfig, Scope, Sort},
};
use crate::model::{
    Problem, ProblemClass, Severity,
    proxmox::{Cluster, GuestState, Kind, Resources, TaskKind, TaskResult, Tasks},
};

pub(super) struct Inventory {
    pub(super) visible: Resources,
    pub(super) unavailable_guests: Vec<(u32, &'static str)>,
    problems: Vec<Problem>,
}

/// Confirm a stopped/missing guest on a second fresh observation, not on
/// two consecutive display frames of the same observation.
#[derive(Default)]
pub(super) struct Observation {
    previous: Option<Instant>,
    down: HashSet<u32>,
}

fn warning(subject: String, detail: &str) -> Problem {
    Problem {
        subject,
        detail: detail.to_owned(),
        severity: Severity::Warning,
        class: ProblemClass::Alert,
        count: 1,
        hardware: false,
        since: None,
    }
}

fn outage(subject: String, detail: &str) -> Problem {
    Problem {
        severity: Severity::Critical,
        class: ProblemClass::Outage,
        ..warning(subject, detail)
    }
}

impl Observation {
    pub(super) fn update(
        &mut self,
        mut visible: Resources,
        api: &ProxmoxConfig,
        thresholds: Level,
        now: Instant,
        ttl: Duration,
    ) -> Inventory {
        let mut problems = Vec::new();
        let mut unavailable_guests = Vec::new();
        if self
            .previous
            .replace(now)
            .is_none_or(|t| now.duration_since(t) > ttl)
        {
            self.down.clear();
        }
        if !api.guests.required.is_empty() {
            let mut states = HashMap::new();
            for guest in &visible.guests {
                // During handover a VMID can appear twice. Prefer live evidence.
                let state = states.entry(guest.id).or_insert(guest.state);
                if matches!(guest.state, GuestState::Running | GuestState::Migrating) {
                    *state = guest.state;
                }
            }
            for &id in &api.guests.required {
                let reason = match states.get(&id) {
                    Some(GuestState::Running | GuestState::Migrating) => {
                        self.down.remove(&id);
                        continue;
                    }
                    Some(GuestState::Unknown) => {
                        self.down.remove(&id);
                        problems.push(warning(format!("PVE {id}"), "guest unknown"));
                        continue;
                    }
                    Some(GuestState::Paused | GuestState::Stopped) => "guest stopped",
                    None => "guest missing",
                };
                if !self.down.insert(id) {
                    unavailable_guests.push((id, reason));
                }
            }
        }
        let in_scope =
            |node: &str| api.scope == Scope::Cluster || api.kind == Kind::Pbs || node == api.node;
        visible
            .guests
            .retain(|g| in_scope(&g.node) && !api.guests.ignore.contains(&g.id));
        visible.guests.sort_unstable_by(|a, b| {
            match api.guests.sort {
                Sort::Cpu => b
                    .cpu_percent
                    .unwrap_or(-1.0)
                    .total_cmp(&a.cpu_percent.unwrap_or(-1.0)),
                Sort::Memory => b.mem_used.cmp(&a.mem_used),
                Sort::Id => std::cmp::Ordering::Equal,
            }
            .then_with(|| a.id.cmp(&b.id))
        });
        visible.storage.retain(|s| in_scope(&s.node));
        for store in &visible.storage {
            let subject = || format!("{} {}:{}", api.kind.as_str(), store.node, store.name);
            if store.available == Some(false) {
                problems.push(if api.storage.required.contains(&store.name) {
                    outage(subject(), "storage offline")
                } else {
                    warning(subject(), "storage offline")
                });
            } else if thresholds.classify_opt(store.used_percent()) == Tone::Critical {
                problems.push(Problem {
                    severity: Severity::Critical,
                    ..warning(subject(), "storage full")
                });
            }
        }
        for name in &api.storage.required {
            if !visible.storage.iter().any(|s| &s.name == name) {
                problems.push(outage(
                    format!("{} {name}", api.kind.as_str()),
                    "storage offline",
                ));
            }
        }
        Inventory {
            visible,
            unavailable_guests,
            problems,
        }
    }
}

fn task_problems(api: &ProxmoxConfig, tasks: &Tasks, unix: i64, out: &mut Vec<Problem>) {
    let mut last_success = None;
    for task in &tasks.recent {
        if task.kind == TaskKind::Backup {
            if !api.backups.enabled {
                continue;
            }
            if task.result == Some(TaskResult::Ok) {
                last_success = last_success.max(task.ended_at.filter(|&t| t <= unix));
            }
        }
        let detail = match task.result {
            Some(TaskResult::Error) => "task failed",
            Some(TaskResult::Warning) => "task warning",
            Some(TaskResult::Ok) | None => continue,
        };
        out.push(Problem {
            since: task.ended_at,
            ..warning(format!("{} {}", api.kind.as_str(), task.target), detail)
        });
    }
    if let Some(hours) = api.backups.max_age_hours
        && last_success.is_none_or(|t| unix.saturating_sub(t) > i64::from(hours) * 3600)
    {
        out.push(warning(api.kind.as_str().to_owned(), "backup overdue"));
    }
}

pub(super) fn problems(
    api: &ProxmoxConfig,
    inventory: Option<&Inventory>,
    tasks: Option<&Tasks>,
    cluster: Option<&Cluster>,
    unix: i64,
    systemd: Option<&SystemdState>,
    out: &mut Vec<Problem>,
) {
    if let Some(data) = inventory {
        let guests = data.unavailable_guests.iter().filter_map(|&(id, detail)| {
            let migrating = tasks.is_some_and(|t| {
                t.active
                    .iter()
                    .any(|job| job.kind == TaskKind::Migration && job.guest_id == Some(id))
            });
            (!migrating).then(|| outage(format!("PVE {id}"), detail))
        });
        for mut issue in data.problems.iter().cloned().chain(guests) {
            if issue.class == ProblemClass::Outage
                && systemd.is_some_and(|state| state.in_maintenance(&issue.subject))
            {
                issue.severity = Severity::Maintenance;
                "maintenance".clone_into(&mut issue.detail);
            }
            out.push(issue);
        }
    }
    if let Some(cluster) = cluster {
        if cluster.quorate == Some(false) {
            out.push(outage(format!("PVE {}", cluster.name), "quorum lost"));
        }
        for node in &cluster.nodes {
            if node.online == Some(false) {
                out.push(warning(format!("PVE {}", node.name), "node offline"));
            }
        }
    }
    if let Some(tasks) = tasks {
        task_problems(api, tasks, unix, out);
    }
}
