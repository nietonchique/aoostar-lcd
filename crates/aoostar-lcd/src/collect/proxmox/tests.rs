use super::*;
use crate::collect::sources::enabled_sources;
use crate::model::{
    ProblemClass, Severity,
    proxmox::{Guest, GuestState, Resources, Storage, Task, TaskKind, TaskResult},
};

fn profile(extra: &str) -> Config {
    Config::parse(&format!(
        r#"
[display]
device = "/dev/ttyS0"
[proxmox]
kind = "pve"
node = "one"
url = "https://pve.example:8006"
token_file = "/run/lcd/token"
guests.required = [101]
guests.ignore = [102]
storage.required = ["local"]
{extra}
"#
    ))
    .unwrap()
}

fn inventory(state: GuestState) -> Resources {
    Resources {
        guests: vec![
            Guest {
                id: 101,
                node: "one".into(),
                state,
                ..Guest::default()
            },
            Guest {
                id: 102,
                node: "one".into(),
                state: GuestState::Stopped,
                ..Guest::default()
            },
        ],
        storage: vec![Storage {
            node: "one".into(),
            name: "local".into(),
            available: Some(true),
            ..Storage::default()
        }],
    }
}

#[test]
fn a_guest_moving_to_another_node_is_not_a_local_failure() {
    let cfg = profile("");
    let api = cfg.proxmox.as_ref().unwrap();
    let mut observation = Observation::default();
    let now = Instant::now();
    let mut observe = |sample, seconds| {
        observation.update(
            sample,
            api,
            cfg.thresholds.space_used_percent,
            now + Duration::from_secs(seconds),
            Duration::from_secs(30),
        )
    };
    let stopped = || inventory(GuestState::Stopped);
    let first = observe(stopped(), 0);
    assert_eq!(first.unavailable_guests, []);
    assert_eq!(first.visible.guests.len(), 1);
    let second = observe(stopped(), 10);
    let mut issues = Vec::new();
    policy::problems(api, Some(&second), None, None, 0, None, &mut issues);
    assert!(matches!(
        issues.as_slice(),
        [Problem {
            class: ProblemClass::Outage,
            severity: Severity::Critical,
            ..
        }]
    ));
    issues.clear();
    let tasks = Tasks {
        active: vec![Task {
            kind: TaskKind::Migration,
            guest_id: Some(101),
            ..Task::default()
        }],
        recent: vec![],
    };
    policy::problems(api, Some(&second), Some(&tasks), None, 0, None, &mut issues);
    assert_eq!(issues, []);
    let mut moved = inventory(GuestState::Running);
    moved.guests[0].node = "two".to_owned();
    let third = observe(moved, 20);
    assert!(third.visible.guests.is_empty());
    assert_eq!(third.unavailable_guests, []);
    assert_eq!(observe(stopped(), 30).unavailable_guests, []);
    assert_eq!(observe(stopped(), 70).unavailable_guests, []);
}

#[test]
fn task_expiry_does_not_invalidate_resources_or_invent_backup_failures() {
    let cfg = profile("tasks_interval_secs=2\nbackups.max_age_hours=24");
    let api = cfg.proxmox.as_ref().unwrap();
    let now = Instant::now();
    let mut samples = Slots::prepare(&cfg, now).proxmox;
    let mut raw = inventory(GuestState::Running);
    raw.storage[0].available = Some(false);
    let inv = Observation::default().update(
        raw,
        api,
        cfg.thresholds.space_used_percent,
        now,
        Duration::from_secs(30),
    );
    samples.resources.record_at(Ok(inv), now);
    samples.cluster.record_at(Ok(Cluster::default()), now);
    samples.tasks.record_at(Ok(Tasks::default()), now);
    samples
        .tasks
        .record_at(Err("timeout".to_owned()), now + Duration::from_secs(2));
    let later = now + Duration::from_secs(7);
    let mut missing = Vec::new();
    samples.unavailable(later, 3, &mut missing);
    assert_eq!(missing, [TASKS]);
    let mut issues = Vec::new();
    let snap = samples
        .snapshot(&cfg, later, 100_000, None, &mut issues)
        .unwrap();
    assert!(snap.tasks.is_none());
    assert!(snap.resources.is_some());
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].detail, "storage offline");
}

#[test]
fn quorum_outage_and_failed_or_late_backups_have_distinct_severities() {
    let cfg = profile("backups.max_age_hours=1");
    let api = cfg.proxmox.as_ref().unwrap();
    let tasks = Tasks {
        active: vec![],
        recent: vec![
            Task {
                kind: TaskKind::Backup,
                target: "nightly".into(),
                result: Some(TaskResult::Error),
                ended_at: Some(5000),
                ..Task::default()
            },
            Task {
                kind: TaskKind::Backup,
                target: "other".into(),
                result: Some(TaskResult::Ok),
                ended_at: Some(2000),
                ..Task::default()
            },
        ],
    };
    let cluster = Cluster {
        name: "lab".into(),
        quorate: Some(false),
        nodes: vec![],
    };
    for (time, overdue) in [(5600, false), (5601, true)] {
        let mut issues = Vec::new();
        policy::problems(
            api,
            None,
            Some(&tasks),
            Some(&cluster),
            time,
            None,
            &mut issues,
        );
        assert_eq!(
            issues
                .iter()
                .filter(|p| p.class == ProblemClass::Outage)
                .count(),
            1
        );
        assert!(
            issues
                .iter()
                .any(|p| p.detail == "quorum lost" && p.severity == Severity::Critical)
        );
        assert!(
            issues
                .iter()
                .any(|p| p.detail == "task failed" && p.severity == Severity::Warning)
        );
        assert_eq!(issues.iter().any(|p| p.detail == "backup overdue"), overdue);
    }
}

#[test]
fn maintenance_suppresses_only_the_selected_outage() {
    let cfg = profile("");
    let api = cfg.proxmox.as_ref().unwrap();
    let mut raw = inventory(GuestState::Running);
    raw.storage[0].available = Some(false);
    let sample = Observation::default().update(
        raw,
        api,
        cfg.thresholds.space_used_percent,
        Instant::now(),
        Duration::from_secs(30),
    );
    let mut services = SystemdState::default();
    services.maintenance.insert("PVE one:local".into());
    let cluster = Cluster {
        name: "lab".into(),
        quorate: Some(false),
        ..Cluster::default()
    };
    let mut issues = Vec::new();
    policy::problems(
        api,
        Some(&sample),
        None,
        Some(&cluster),
        0,
        Some(&services),
        &mut issues,
    );
    assert_eq!(issues[0].severity, Severity::Maintenance);
    assert_eq!(issues[1].severity, Severity::Critical);
    assert_eq!(issues[1].detail, "quorum lost");
}

#[test]
fn simultaneous_failure_and_success_keep_both_failure_and_backup_age() {
    let success = Task {
        kind: TaskKind::Backup,
        target: "100".into(),
        started_at: 20,
        ended_at: Some(50),
        result: Some(TaskResult::Ok),
        ..Task::default()
    };
    let error = Task {
        result: Some(TaskResult::Error),
        ..success.clone()
    };
    for input in [vec![success.clone(), error.clone()], vec![error, success]] {
        let history = history::summarize(Vec::new(), input);
        assert_eq!(
            history
                .recent
                .iter()
                .filter_map(|task| task.result)
                .collect::<Vec<_>>(),
            [TaskResult::Error, TaskResult::Ok]
        );
    }
}
#[test]
fn disabled_profiles_do_not_open_credentials_or_poll() {
    let cfg = profile("[sources.proxmox]\nenabled=false");
    assert!(
        enabled_sources(&cfg)
            .iter()
            .all(|s| !s.id().starts_with("proxmox."))
    );
    let slots = Slots::prepare(&cfg, Instant::now());
    assert!(
        slots
            .proxmox
            .snapshot(&cfg, Instant::now(), 0, None, &mut Vec::new())
            .is_none()
    );
    let cfg = profile("cluster='off'");
    assert!(enabled_sources(&cfg).iter().all(|s| s.id() != CLUSTER));
}
