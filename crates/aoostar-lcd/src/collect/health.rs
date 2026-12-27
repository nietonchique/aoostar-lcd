//! Turns alerts and local checks into the sorted problem list the status bar
//! and problem pages show. Pure functions over already-collected data.

use std::collections::HashMap;

use crate::model::{Disk, Health, Pool, Problem, ProblemClass, Severity, SourceState};

use super::alerts::{Alert, NO_TOKEN};
use super::docker::{ContainerHealth, DockerState};
use super::systemd::{SystemdState, UnitState};

/// What the Grafana source currently offers.
#[derive(Debug, Clone, Copy)]
pub enum AlertsInput<'a> {
    /// `[alerts]` is not configured or disabled.
    Disabled,
    /// No fetch has completed yet.
    Pending,
    /// Token file missing or unreadable.
    NoToken,
    /// Grafana could not be reached or answered garbage.
    Unavailable(&'a str),
    Active(&'a [Alert]),
}

pub struct Inputs<'a> {
    pub alerts: AlertsInput<'a>,
    pub local_node: Option<&'a str>,
    pub outage_families: &'a [String],
    pub systemd: Option<&'a SystemdState>,
    pub docker: Option<&'a DockerState>,
    pub pools: &'a [Pool],
    pub disks: &'a [Disk],
    pub node_prefix: Option<&'a str>,
    pub extra: &'a [Problem],
}

pub fn build(inputs: &Inputs) -> Health {
    let mut problems = local_problems(inputs);
    problems.extend(inputs.extra.iter().cloned());

    let alerts = match inputs.alerts {
        AlertsInput::Disabled => SourceState::Disabled,
        AlertsInput::Pending => SourceState::Unavailable("starting".to_owned()),
        AlertsInput::NoToken => {
            problems.push(Problem {
                class: ProblemClass::Outage,
                severity: Severity::Warning,
                subject: "grafana".to_owned(),
                detail: "alerts unavailable".to_owned(),
                since: None,
                count: 1,
                hardware: false,
            });
            SourceState::Unavailable(NO_TOKEN.to_owned())
        }
        AlertsInput::Unavailable(reason) => {
            problems.push(Problem {
                class: ProblemClass::Outage,
                severity: Severity::Warning,
                subject: "grafana".to_owned(),
                detail: "alerts unavailable".to_owned(),
                since: None,
                count: 1,
                hardware: false,
            });
            SourceState::Unavailable(reason.to_owned())
        }
        AlertsInput::Active(alerts) => {
            problems.extend(alert_problems(
                alerts,
                inputs.local_node,
                inputs.outage_families,
                inputs.systemd,
                inputs.node_prefix,
            ));
            SourceState::Ok
        }
    };

    let (containers_running, containers_total) = inputs.docker.map_or((0, 0), |docker| {
        (
            docker.containers.iter().filter(|c| c.running).count() as u32,
            docker.containers.len() as u32,
        )
    });

    Health {
        problems: merge_and_sort(problems),
        alerts,
        containers_running,
        containers_total,
    }
}

fn format_node<'a>(node: &'a str, prefix: Option<&str>) -> &'a str {
    match prefix {
        Some(prefix) => node.strip_prefix(prefix).unwrap_or(node),
        None => node,
    }
}

/// Groups firing Grafana alerts by `(subject, is_outage, is_maintenance)` without
/// escalating alerts into outages across groups.
pub fn alert_problems(
    alerts: &[Alert],
    local_node: Option<&str>,
    outage_families: &[String],
    systemd: Option<&SystemdState>,
    node_prefix: Option<&str>,
) -> Vec<Problem> {
    type GroupKey = (String, bool, bool);
    let mut order: Vec<GroupKey> = Vec::new();
    let mut groups: HashMap<GroupKey, Vec<&Alert>> = HashMap::new();

    for alert in alerts {
        let base = alert.service.as_deref().unwrap_or(&alert.alertname);
        let (subject, is_local) = match (alert.node.as_deref(), local_node) {
            (Some(node), Some(local)) if node != local => (
                format!("{} · {base}", format_node(node, node_prefix)),
                false,
            ),
            (_, Some(_)) => (base.to_owned(), true),
            (_, None) => (base.to_owned(), false),
        };
        let is_outage = alert
            .family
            .as_ref()
            .is_some_and(|family| outage_families.contains(family));
        let is_maintenance =
            is_outage && is_local && systemd.is_some_and(|state| state.in_maintenance(base));

        let key = (subject, is_outage, is_maintenance);
        groups
            .entry(key.clone())
            .or_insert_with(|| {
                order.push(key);
                Vec::new()
            })
            .push(alert);
    }

    order
        .into_iter()
        .filter_map(|key| {
            let group = groups.remove(&key)?;
            let (subject, is_outage, is_maintenance) = key;
            let detail = if is_maintenance {
                "maintenance".to_owned()
            } else if let [only] = group.as_slice() {
                only.summary
                    .clone()
                    .unwrap_or_else(|| only.alertname.clone())
            } else {
                format!("{} alerts: {}", group.len(), most_frequent_name(&group))
            };
            let severity = if is_maintenance {
                Severity::Maintenance
            } else {
                group
                    .iter()
                    .map(|alert| alert.severity)
                    .max()
                    .unwrap_or_default()
            };
            Some(Problem {
                class: if is_outage {
                    ProblemClass::Outage
                } else {
                    ProblemClass::Alert
                },
                severity,
                subject,
                detail,
                since: group.iter().filter_map(|alert| alert.starts_at).min(),
                count: group.len() as u32,
                hardware: false,
            })
        })
        .collect()
}

/// Most frequent alert name; ties go to the alphabetically first.
fn most_frequent_name<'a>(group: &[&'a Alert]) -> &'a str {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for alert in group {
        *counts.entry(alert.alertname.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0)))
        .map_or("", |(name, _)| name)
}

fn local_problem(
    subject: &str,
    detail: &str,
    since: Option<i64>,
    maintenance: bool,
    hardware: bool,
) -> Problem {
    Problem {
        class: ProblemClass::Outage,
        severity: if maintenance {
            Severity::Maintenance
        } else {
            Severity::Critical
        },
        subject: subject.to_owned(),
        detail: if maintenance { "maintenance" } else { detail }.to_owned(),
        since,
        count: 1,
        hardware,
    }
}

/// Checks derived from this host's own state.
fn local_problems(inputs: &Inputs) -> Vec<Problem> {
    let mut problems = Vec::new();
    let in_maintenance = |subject: &str| inputs.systemd.is_some_and(|s| s.in_maintenance(subject));

    if let Some(systemd) = inputs.systemd {
        for stack in systemd.stacks.iter().filter(|unit| !unit.is_active()) {
            problems.push(local_problem(
                &stack.subject,
                "stack inactive",
                stack.since,
                in_maintenance(&stack.subject),
                false,
            ));
        }
        for unit in systemd.units.iter().filter(|unit| !unit.is_active()) {
            let detail = if unit.active == "failed" {
                "unit failed"
            } else if unit.load == "not-found" {
                "unit missing"
            } else {
                "unit inactive"
            };
            problems.push(local_problem(
                &unit.subject,
                detail,
                unit.since,
                in_maintenance(&unit.subject),
                false,
            ));
        }
        let mut failed_jobs: Vec<&UnitState> = Vec::new();
        for unit in &systemd.failed {
            if unit.job {
                failed_jobs.push(unit);
                continue;
            }
            problems.push(local_problem(
                &unit.subject,
                "unit failed",
                unit.since,
                in_maintenance(&unit.subject),
                false,
            ));
        }
        if !failed_jobs.is_empty() {
            let names: Vec<&str> = failed_jobs
                .iter()
                .map(|unit| unit.subject.as_str())
                .collect();
            problems.push(Problem {
                class: ProblemClass::Alert,
                severity: Severity::Critical,
                subject: "failed jobs".to_owned(),
                detail: names.join(", "),
                since: failed_jobs.iter().filter_map(|unit| unit.since).min(),
                count: failed_jobs.len() as u32,
                hardware: false,
            });
        }
        for warning in &systemd.warnings {
            problems.push(Problem {
                class: ProblemClass::Alert,
                severity: Severity::Warning,
                subject: "systemd".to_owned(),
                detail: warning.clone(),
                since: None,
                count: 1,
                hardware: false,
            });
        }
    }

    if let Some(docker) = inputs.docker {
        for container in docker.containers.iter().filter(|c| !c.ci_step) {
            let detail = match container.health {
                ContainerHealth::Unhealthy => "container unhealthy",
                ContainerHealth::Restarting => "container restarting",
                _ => continue,
            };
            let subject = container.subject();
            problems.push(local_problem(
                subject,
                detail,
                None,
                in_maintenance(subject),
                false,
            ));
        }
    }

    for disk in inputs.disks {
        if !disk.present {
            problems.push(local_problem(
                &disk.label,
                "disk missing",
                None,
                false,
                true,
            ));
        } else if disk.smart_failed {
            problems.push(local_problem(
                &disk.label,
                "SMART failed",
                None,
                false,
                true,
            ));
        }
    }

    for pool in inputs.pools {
        if pool.health != "ONLINE" {
            problems.push(local_problem(
                &pool.name,
                &format!("pool {}", pool.health),
                None,
                false,
                true,
            ));
        } else if pool.errors > 0 {
            problems.push(local_problem(&pool.name, "pool errors", None, false, true));
        }
    }
    problems
}

/// Merges problems sharing `(subject.to_lowercase(), is_outage, is_maintenance, hardware)`
/// without escalating alerts into outages, then sorts: active outages, maintenance
/// outages, then alerts; severity descending, oldest first.
pub fn merge_and_sort(problems: Vec<Problem>) -> Vec<Problem> {
    type MergeKey = (String, bool, bool, bool);
    struct Merged {
        problem: Problem,
        severity: Severity,
    }

    let mut merged: Vec<Merged> = Vec::new();
    let mut index: HashMap<MergeKey, usize> = HashMap::new();
    for problem in problems {
        let key = (
            problem.subject.to_lowercase(),
            problem.class == ProblemClass::Outage,
            problem.severity == Severity::Maintenance,
            problem.hardware,
        );
        match index.get(&key) {
            None => {
                index.insert(key, merged.len());
                merged.push(Merged {
                    severity: problem.severity,
                    problem,
                });
            }
            Some(&at) => {
                let slot = &mut merged[at];
                let incoming_sev = problem.severity;
                let target = &mut slot.problem;
                target.severity = target.severity.max(incoming_sev);
                target.count = target.count.saturating_add(problem.count);
                target.since = match (target.since, problem.since) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                if incoming_sev > slot.severity {
                    target.subject = problem.subject;
                    target.detail = problem.detail;
                    slot.severity = incoming_sev;
                }
            }
        }
    }

    let mut problems: Vec<Problem> = merged.into_iter().map(|m| m.problem).collect();
    let group = |problem: &Problem| match (problem.class, problem.severity) {
        (ProblemClass::Outage, Severity::Maintenance) => 1u8,
        (ProblemClass::Outage, _) => 0,
        (ProblemClass::Alert, _) => 2,
    };
    problems.sort_by(|a, b| {
        group(a)
            .cmp(&group(b))
            .then_with(|| b.severity.cmp(&a.severity))
            .then_with(|| {
                a.since
                    .unwrap_or(i64::MAX)
                    .cmp(&b.since.unwrap_or(i64::MAX))
            })
            .then_with(|| a.subject.cmp(&b.subject))
    });
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::docker::ContainerInfo;

    fn alert(
        name: &str,
        service: Option<&str>,
        family: &str,
        severity: Severity,
        at: i64,
    ) -> Alert {
        Alert {
            alertname: name.to_owned(),
            service: service.map(str::to_owned),
            family: Some(family.to_owned()),
            node: None,
            severity,
            summary: None,
            starts_at: Some(at),
        }
    }

    fn families() -> Vec<String> {
        ["docker-state", "availability"].map(str::to_owned).to_vec()
    }

    fn inputs<'a>(alerts: AlertsInput<'a>, families: &'a [String]) -> Inputs<'a> {
        Inputs {
            alerts,
            local_node: Some("srv-main"),
            outage_families: families,
            systemd: None,
            docker: None,
            pools: &[],
            disks: &[],
            node_prefix: None,
            extra: &[],
        }
    }

    fn unit(subject: &str, active: &str, since: Option<i64>) -> UnitState {
        UnitState {
            subject: subject.to_owned(),
            load: "loaded".to_owned(),
            active: active.to_owned(),
            since,
            job: false,
        }
    }

    #[test]
    fn failed_jobs_are_one_alert_not_an_outage() {
        let families = families();
        let job = |subject: &str, since| UnitState {
            job: true,
            ..unit(subject, "failed", Some(since))
        };
        let systemd = SystemdState {
            failed: vec![
                job("nightly-backup", 2000),
                job("proxy-health", 1000),
                unit("smb", "failed", Some(3000)),
            ],
            ..SystemdState::default()
        };
        let mut input = inputs(AlertsInput::Active(&[]), &families);
        input.systemd = Some(&systemd);
        let health = build(&input);

        assert_eq!(health.active_outages().count(), 1);
        assert_eq!(health.active_outages().next().unwrap().subject, "smb");
        let jobs: Vec<_> = health.alerts().collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].count, 2);
        assert_eq!(jobs[0].since, Some(1000));
        assert_eq!(jobs[0].detail, "nightly-backup, proxy-health");
    }

    fn container(name: &str, project: Option<&str>, health: ContainerHealth) -> ContainerInfo {
        ContainerInfo {
            id: name.to_owned(),
            name: name.to_owned(),
            running: !matches!(
                health,
                ContainerHealth::Stopped | ContainerHealth::Restarting
            ),
            health,
            project: project.map(str::to_owned),
            labels: HashMap::new(),
            ci_step: false,
            created: 0,
        }
    }

    #[test]
    fn unhealthy_ci_step_container_is_not_an_outage() {
        let families = families();
        let docker = DockerState {
            containers: vec![ContainerInfo {
                ci_step: true,
                ..container("wp_01ABC", None, ContainerHealth::Unhealthy)
            }],
            ..DockerState::default()
        };
        let mut input = inputs(AlertsInput::Active(&[]), &families);
        input.docker = Some(&docker);
        assert_eq!(build(&input).problems, Vec::new());
    }

    #[test]
    fn single_alert_uses_summary_then_alertname() {
        let mut with_summary = alert(
            "DiskFull",
            Some("cars"),
            "docker-state",
            Severity::Warning,
            100,
        );
        with_summary.summary = Some("Container cars missing".to_owned());
        let bare = alert(
            "PostgresDeadlocks",
            Some("postgresql"),
            "postgresql",
            Severity::Warning,
            100,
        );
        let problems = alert_problems(
            &[with_summary, bare],
            Some("srv-main"),
            &families(),
            None,
            None,
        );
        assert_eq!(problems.len(), 2);
        assert_eq!(problems[0].subject, "cars");
        assert_eq!(problems[0].detail, "Container cars missing");
        assert_eq!(problems[0].class, ProblemClass::Outage);
        assert_eq!(problems[0].count, 1);
        assert_eq!(problems[1].detail, "PostgresDeadlocks");
        assert_eq!(problems[1].class, ProblemClass::Alert);
    }

    #[test]
    fn warning_outage_and_critical_alert_for_same_service_never_escalate() {
        let outage = alert(
            "ServiceFlap",
            Some("home-assistant"),
            "availability",
            Severity::Warning,
            100,
        );
        let crit_alert = alert(
            "SmokeDetectorSilent",
            Some("home-assistant"),
            "home-assistant",
            Severity::Critical,
            200,
        );
        for order in [
            vec![outage.clone(), crit_alert.clone()],
            vec![crit_alert, outage],
        ] {
            let raw = alert_problems(&order, Some("srv-main"), &families(), None, None);
            let merged = merge_and_sort(raw);
            assert_eq!(merged.len(), 2);
            assert_eq!(merged[0].class, ProblemClass::Outage);
            assert_eq!(merged[0].severity, Severity::Warning);
            assert_eq!(merged[1].class, ProblemClass::Alert);
            assert_eq!(merged[1].severity, Severity::Critical);
        }
    }

    #[test]
    fn several_alerts_group_by_service() {
        let mut alerts: Vec<Alert> = (0..3)
            .map(|i| {
                alert(
                    "BackupStale",
                    Some("backup"),
                    "backup-freshness",
                    Severity::Warning,
                    300 - i,
                )
            })
            .collect();
        alerts.push(alert(
            "BackupCapacity",
            Some("backup"),
            "backup-capacity",
            Severity::Critical,
            500,
        ));
        alerts.push(alert("NoService", None, "misc", Severity::Warning, 50));
        let problems = alert_problems(&alerts, Some("srv-main"), &families(), None, None);
        assert_eq!(problems.len(), 2);
        let backup = &problems[0];
        assert_eq!(backup.subject, "backup");
        assert_eq!(backup.detail, "4 alerts: BackupStale");
        assert_eq!(backup.count, 4);
        assert_eq!(backup.severity, Severity::Critical);
        assert_eq!(backup.since, Some(298));
        assert_eq!(backup.class, ProblemClass::Alert);
        assert_eq!(problems[1].subject, "NoService");
    }

    #[test]
    fn foreign_nodes_are_prefixed() {
        let mut remote = alert(
            "FilesystemPredictedFull",
            Some("filesystem"),
            "filesystem",
            Severity::Warning,
            10,
        );
        remote.node = Some("host-desktop".to_owned());
        let mut local = alert(
            "FilesystemPredictedFull",
            Some("filesystem"),
            "filesystem",
            Severity::Warning,
            20,
        );
        local.node = Some("host-server".to_owned());
        let problems = alert_problems(
            &[remote.clone(), local.clone()],
            Some("host-server"),
            &families(),
            None,
            Some("host-"),
        );
        let subjects: Vec<_> = problems.iter().map(|p| p.subject.as_str()).collect();
        assert_eq!(subjects, ["desktop · filesystem", "filesystem"]);

        // Without node_prefix the full foreign node name is kept.
        let full = alert_problems(
            &[remote.clone(), local],
            Some("host-server"),
            &families(),
            None,
            None,
        );
        assert_eq!(full[0].subject, "host-desktop · filesystem");

        // Without local_node nothing is prefixed.
        let unprefixed = alert_problems(&[remote], None, &families(), None, Some("host-"));
        assert_eq!(unprefixed[0].subject, "filesystem");
    }

    #[test]
    fn maintenance_suppresses_local_outages_only_not_remote_or_alerts() {
        let mut systemd = SystemdState::default();
        systemd.maintenance.insert("ALL".to_owned());

        let mut local_outage = alert("Down", Some("web"), "availability", Severity::Critical, 10);
        local_outage.node = Some("srv-main".to_owned());
        let mut remote_outage = alert("Down", Some("web"), "availability", Severity::Critical, 10);
        remote_outage.node = Some("srv-peer".to_owned());
        let mut local_alert = alert("Slow", Some("web"), "latency", Severity::Warning, 20);
        local_alert.node = Some("srv-main".to_owned());

        let problems = merge_and_sort(alert_problems(
            &[local_outage, remote_outage, local_alert],
            Some("srv-main"),
            &families(),
            Some(&systemd),
            None,
        ));
        assert_eq!(problems.len(), 3);
        // Active outage: remote node is NOT suppressed by ALL.
        assert_eq!(problems[0].subject, "srv-peer · web");
        assert_eq!(problems[0].class, ProblemClass::Outage);
        assert_eq!(problems[0].severity, Severity::Critical);
        // Maintenance outage: local node is suppressed.
        assert_eq!(problems[1].subject, "web");
        assert_eq!(problems[1].class, ProblemClass::Outage);
        assert_eq!(problems[1].severity, Severity::Maintenance);
        // Regular alert: preserved as alert.
        assert_eq!(problems[2].subject, "web");
        assert_eq!(problems[2].class, ProblemClass::Alert);
        assert_eq!(problems[2].severity, Severity::Warning);
    }

    #[test]
    fn merge_rules() {
        let problems = vec![
            Problem {
                class: ProblemClass::Alert,
                severity: Severity::Warning,
                subject: "Cars".into(),
                detail: "slow".into(),
                since: Some(200),
                count: 2,
                hardware: false,
            },
            Problem {
                class: ProblemClass::Outage,
                severity: Severity::Critical,
                subject: "cars".into(),
                detail: "container unhealthy".into(),
                since: Some(300),
                count: 1,
                hardware: false,
            },
            Problem {
                class: ProblemClass::Alert,
                severity: Severity::Warning,
                subject: "CARS".into(),
                detail: "other".into(),
                since: None,
                count: 4,
                hardware: false,
            },
        ];
        let merged = merge_and_sort(problems);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].class, ProblemClass::Outage);
        assert_eq!(merged[0].severity, Severity::Critical);
        assert_eq!(merged[0].count, 1);
        assert_eq!(merged[0].detail, "container unhealthy");
        assert_eq!(merged[0].subject, "cars");

        assert_eq!(merged[1].class, ProblemClass::Alert);
        assert_eq!(merged[1].severity, Severity::Warning);
        assert_eq!(merged[1].since, Some(200));
        assert_eq!(merged[1].count, 6);
        assert_eq!(merged[1].detail, "slow");
    }

    #[test]
    fn ordering_outages_maintenance_alerts() {
        let make = |class, severity, subject: &str, since| Problem {
            class,
            severity,
            subject: subject.to_owned(),
            detail: String::new(),
            since,
            count: 1,
            hardware: false,
        };
        let sorted = merge_and_sort(vec![
            make(
                ProblemClass::Alert,
                Severity::Critical,
                "alert-crit",
                Some(1),
            ),
            make(
                ProblemClass::Outage,
                Severity::Maintenance,
                "maint",
                Some(1),
            ),
            make(
                ProblemClass::Outage,
                Severity::Warning,
                "outage-warn-old",
                Some(10),
            ),
            make(
                ProblemClass::Outage,
                Severity::Critical,
                "outage-crit-new",
                Some(900),
            ),
            make(
                ProblemClass::Outage,
                Severity::Critical,
                "outage-crit-old",
                Some(50),
            ),
            make(ProblemClass::Alert, Severity::Warning, "alert-warn", None),
        ]);
        let subjects: Vec<_> = sorted.iter().map(|p| p.subject.as_str()).collect();
        assert_eq!(
            subjects,
            [
                "outage-crit-old",
                "outage-crit-new",
                "outage-warn-old",
                "maint",
                "alert-crit",
                "alert-warn",
            ]
        );
    }

    #[test]
    fn local_checks_and_maintenance() {
        let families = families();
        let mut systemd = SystemdState {
            stacks: vec![
                unit("shop", "inactive", Some(500)),
                unit("db", "active", Some(100)),
            ],
            units: vec![
                unit("smb", "failed", Some(600)),
                UnitState {
                    subject: "ghost".into(),
                    load: "not-found".into(),
                    active: "inactive".into(),
                    since: None,
                    job: false,
                },
            ],
            ..SystemdState::default()
        };
        systemd.maintenance.insert("shop".to_owned());

        let docker = DockerState {
            containers: vec![
                container("web-1", Some("web"), ContainerHealth::Ok),
                container("cache-1", Some("cache"), ContainerHealth::Unhealthy),
                container("worker", None, ContainerHealth::Restarting),
            ],
            ..DockerState::default()
        };

        let pools = [Pool {
            name: "tank".into(),
            health: "DEGRADED".into(),
            ..Pool::default()
        }];

        let mut input = inputs(AlertsInput::Active(&[]), &families);
        input.systemd = Some(&systemd);
        input.docker = Some(&docker);
        input.pools = &pools;
        let health = build(&input);

        assert_eq!(health.containers_running, 2);
        assert_eq!(health.containers_total, 3);
        let active: Vec<_> = health
            .active_outages()
            .map(|p| (p.subject.as_str(), p.detail.as_str(), p.hardware))
            .collect();
        assert!(active.contains(&("smb", "unit failed", false)));
        assert!(active.contains(&("ghost", "unit missing", false)));
        assert!(active.contains(&("cache", "container unhealthy", false)));
        assert!(active.contains(&("worker", "container restarting", false)));
        assert!(active.contains(&("tank", "pool DEGRADED", true)));
        let maint: Vec<_> = health
            .outages()
            .filter(|p| p.severity == Severity::Maintenance)
            .collect();
        assert_eq!(maint.len(), 1);
        assert_eq!(maint[0].subject, "shop");
        assert_eq!(maint[0].detail, "maintenance");
    }

    #[test]
    fn grafana_states() {
        let families = families();
        let disabled = build(&inputs(AlertsInput::Disabled, &families));
        assert_eq!(disabled.alerts, SourceState::Disabled);
        assert_eq!(disabled.problems, Vec::new());

        let no_token = build(&inputs(AlertsInput::NoToken, &families));
        assert_eq!(no_token.alerts, SourceState::Unavailable(NO_TOKEN.into()));
        assert_eq!(no_token.problems.len(), 1);
        assert_eq!(no_token.problems[0].subject, "grafana");
        assert_eq!(no_token.problems[0].class, ProblemClass::Outage);
        assert_eq!(no_token.problems[0].severity, Severity::Warning);

        let down = build(&inputs(AlertsInput::Unavailable("HTTP 502"), &families));
        assert_eq!(down.alerts, SourceState::Unavailable("HTTP 502".into()));
        assert_eq!(down.problems.len(), 1);
        assert_eq!(down.problems[0].subject, "grafana");
        assert_eq!(down.problems[0].class, ProblemClass::Outage);
        assert_eq!(down.problems[0].severity, Severity::Warning);
    }

    #[test]
    fn pool_errors_without_degraded_state() {
        let families = families();
        let pools = [Pool {
            name: "tank".into(),
            health: "ONLINE".into(),
            errors: 3,
            ..Pool::default()
        }];
        let mut input = inputs(AlertsInput::Active(&[]), &families);
        input.pools = &pools;
        let health = build(&input);
        assert_eq!(health.problems.len(), 1);
        assert_eq!(health.problems[0].subject, "tank");
        assert_eq!(health.problems[0].detail, "pool errors");
        assert!(health.problems[0].hardware);
    }

    #[test]
    fn optional_mount_failure_is_alert_while_required_mount_is_outage() {
        let families = families();
        let systemd = SystemdState {
            failed: vec![
                UnitState {
                    job: true,
                    ..unit("mnt-share", "failed", Some(100))
                },
                unit("mnt-volumes-data", "failed", Some(200)),
            ],
            ..SystemdState::default()
        };
        let mut input = inputs(AlertsInput::Active(&[]), &families);
        input.systemd = Some(&systemd);
        let health = build(&input);
        assert_eq!(health.active_outages().count(), 1);
        assert_eq!(
            health.active_outages().next().unwrap().subject,
            "mnt-volumes-data"
        );
        let jobs: Vec<_> = health.alerts().collect();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].subject, "failed jobs");
        assert_eq!(jobs[0].detail, "mnt-share");
    }
}
