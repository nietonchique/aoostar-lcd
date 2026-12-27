use super::*;

fn test_config(backups_enabled: bool) -> ProxmoxConfig {
    let mut config: ProxmoxConfig = toml::from_str(
        "kind='pbs'\nnode='pbs01'\nurl='https://pbs.example:8007'\ntoken_file='/run/token'",
    )
    .unwrap();
    config.backups.enabled = backups_enabled;
    config
}

#[test]
fn datastore_usage_handles_healthy_offline_unmounted_legacy_and_limited_entries() {
    let json = r#"[
        {"store":"zeta","total":1000,"used":250,"avail":750,"backend-type":"filesystem"},
        {"store":"alpha","total":4000,"avail":1000,"backend-type":"s3"},
        {"store":"derived-total","used":300,"avail":700},
        {"store":"offline","error":"datastore 'offline' is in maintenance mode: offline"},
        {"store":"removable","mount-status":"notmounted"},
        {"store":"legacy-err","total":-1,"used":-1,"avail":-1},
        {"store":"limited"},
        {"store":"   "}
    ]"#;
    let raw: Vec<RawDatastoreStatus> = serde_json::from_str(json).unwrap();
    let res = parse_resources(&raw, "pbs01");
    assert!(res.guests.is_empty());

    let names: Vec<&str> = res.storage.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "alpha",
            "derived-total",
            "legacy-err",
            "limited",
            "offline",
            "removable",
            "zeta",
        ]
    );

    let alpha = &res.storage[0];
    assert_eq!(alpha.node, "pbs01");
    assert_eq!(alpha.backend, "s3");
    assert_eq!(alpha.available, Some(true));
    assert_eq!(alpha.used, Some(3000));
    assert_eq!(alpha.total, Some(4000));
    assert_eq!(alpha.used_percent(), Some(75.0));

    let derived = &res.storage[1];
    assert_eq!(derived.backend, "datastore");
    assert_eq!(derived.available, Some(true));
    assert_eq!(derived.used, Some(300));
    assert_eq!(derived.total, Some(1000));
    assert_eq!(derived.used_percent(), Some(30.0));

    let legacy_err = &res.storage[2];
    assert_eq!(legacy_err.available, Some(false));
    assert_eq!(legacy_err.used, None);
    assert_eq!(legacy_err.total, None);
    assert_eq!(legacy_err.used_percent(), None);

    let limited = &res.storage[3];
    assert_eq!(limited.available, None);
    assert_eq!(limited.used, None);
    assert_eq!(limited.total, None);

    let offline = &res.storage[4];
    assert_eq!(offline.available, Some(false));
    assert_eq!(offline.used, None);
    assert_eq!(offline.total, None);

    let removable = &res.storage[5];
    assert_eq!(removable.available, Some(false));
    assert_eq!(removable.used, None);
    assert_eq!(removable.total, None);

    let zeta = &res.storage[6];
    assert_eq!(zeta.backend, "filesystem");
    assert_eq!(zeta.available, Some(true));
    assert_eq!(zeta.used_percent(), Some(25.0));
}

#[test]
fn tasks_classify_normalize_deduplicate_and_sort_newest_first() {
    let json = r#"[
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":500},
        {"worker_type":"reader","worker_id":"tank:vm/101/66DED70D","starttime":520,"status":"running"},
        {"worker_type":"logrotate","starttime":510},
        {"worker_type":"logrotate","starttime":400,"endtime":405,"status":"OK"},
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":100,"endtime":120,"status":"OK"},
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":300,"endtime":320,"status":"OK"},
        {"worker_type":"verificationjob","worker_id":"tank:v-daily","starttime":200,"endtime":250,"status":"WARNINGS: 2"},
        {"worker_type":"verify_snapshot","worker_id":"tank:ct/200/66DED70D","starttime":210,"endtime":220,"status":"OK"},
        {"worker_type":"verify_snapshot","worker_id":"tank:ct/200/66DF0000","starttime":260,"endtime":270,"status":"verification failed"},
        {"worker_type":"syncjob","worker_id":"remote-a:src:offsite::s-nightly","starttime":150,"endtime":190,"status":"OK"},
        {"worker_type":"syncjob","worker_id":"-:src:offsite:prod:s-local","starttime":160,"endtime":195,"status":"unknown"},
        {"worker_type":"prunejob","worker_id":"tank:","starttime":170,"endtime":180,"status":"OK"},
        {"worker_type":"prune","worker_id":"tank::host/srv01","starttime":175,"endtime":185,"status":"OK"},
        {"worker_type":"garbage_collection","worker_id":"tank","starttime":140,"endtime":290,"status":"OK"}
    ]"#;
    let raw: Vec<RawTask> = serde_json::from_str(json).unwrap();
    let tasks = parse_tasks(&raw, &test_config(true));

    // Active tasks sorted newest started_at first.
    assert_eq!(tasks.active.len(), 3);
    assert_eq!(tasks.active[0].kind, TaskKind::Restore);
    assert_eq!(tasks.active[0].target, "tank:vm/101");
    assert_eq!(tasks.active[0].started_at, 520);
    assert_eq!(tasks.active[0].ended_at, None);
    assert_eq!(tasks.active[0].result, None);

    assert_eq!(tasks.active[1].kind, TaskKind::Other);
    assert_eq!(tasks.active[1].target, "logrotate");
    assert_eq!(tasks.active[1].started_at, 510);

    assert_eq!(tasks.active[2].kind, TaskKind::Backup);
    assert_eq!(tasks.active[2].target, "tank:vm/100");
    assert_eq!(tasks.active[2].started_at, 500);

    // Recent omits completed `logrotate` (Other), deduplicates per (kind, target),
    // and sorts newest ended_at first.
    let summary: Vec<(TaskKind, &str, Option<i64>, Option<TaskResult>)> = tasks
        .recent
        .iter()
        .map(|t| (t.kind, t.target.as_str(), t.ended_at, t.result))
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                TaskKind::Backup,
                "tank:vm/100",
                Some(320),
                Some(TaskResult::Ok)
            ),
            (TaskKind::Gc, "tank", Some(290), Some(TaskResult::Ok)),
            (
                TaskKind::Verify,
                "tank:ct/200",
                Some(270),
                Some(TaskResult::Error)
            ),
            (
                TaskKind::Verify,
                "tank:v-daily",
                Some(250),
                Some(TaskResult::Warning)
            ),
            (TaskKind::Sync, "offsite/prod:s-local", Some(195), None),
            (
                TaskKind::Sync,
                "offsite:s-nightly",
                Some(190),
                Some(TaskResult::Ok)
            ),
            (
                TaskKind::Prune,
                "tank:host/srv01",
                Some(185),
                Some(TaskResult::Ok)
            ),
            (TaskKind::Prune, "tank", Some(180), Some(TaskResult::Ok)),
        ]
    );
}

#[test]
fn recent_retains_latest_successful_backup_overall_for_sla_when_superseded_by_failure() {
    // Target B succeeded at 300 then failed at 400; Target A succeeded earlier at 200.
    // The SLA check needs Target B's 300 OK backup preserved alongside the 400 failure.
    let json = r#"[
        {"worker_type":"backup","worker_id":"tank:vm/101","starttime":390,"endtime":400,"status":"backup failed"},
        {"worker_type":"backup","worker_id":"tank:vm/101","starttime":290,"endtime":300,"status":"OK"},
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":190,"endtime":200,"status":"OK"}
    ]"#;
    let raw: Vec<RawTask> = serde_json::from_str(json).unwrap();
    let tasks = parse_tasks(&raw, &test_config(true));

    let summary: Vec<(&str, Option<i64>, Option<TaskResult>)> = tasks
        .recent
        .iter()
        .map(|t| (t.target.as_str(), t.ended_at, t.result))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("tank:vm/101", Some(400), Some(TaskResult::Error)),
            ("tank:vm/101", Some(300), Some(TaskResult::Ok)),
            ("tank:vm/100", Some(200), Some(TaskResult::Ok)),
        ]
    );

    // When Target A's retained OK backup (350) is already newer than Target B's
    // superseded OK backup (300), no extra backup entry is needed.
    let covered_json = r#"[
        {"worker_type":"backup","worker_id":"tank:vm/101","starttime":390,"endtime":400,"status":"backup failed"},
        {"worker_type":"backup","worker_id":"tank:vm/101","starttime":290,"endtime":300,"status":"OK"},
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":340,"endtime":350,"status":"OK"}
    ]"#;
    let covered_raw: Vec<RawTask> = serde_json::from_str(covered_json).unwrap();
    let covered = parse_tasks(&covered_raw, &test_config(true));
    assert_eq!(covered.recent.len(), 2);
    assert_eq!(covered.recent[0].result, Some(TaskResult::Error));
    assert_eq!(covered.recent[1].target, "tank:vm/100");
    assert_eq!(covered.recent[1].result, Some(TaskResult::Ok));
}

#[test]
fn disabled_backups_omits_backup_tasks_while_keeping_maintenance_jobs() {
    let json = r#"[
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":500},
        {"worker_type":"backup","worker_id":"tank:vm/100","starttime":300,"endtime":320,"status":"OK"},
        {"worker_type":"garbage_collection","worker_id":"tank","starttime":400,"endtime":420,"status":"OK"},
        {"worker_type":"verify","worker_id":"tank","starttime":510}
    ]"#;
    let raw: Vec<RawTask> = serde_json::from_str(json).unwrap();
    let tasks = parse_tasks(&raw, &test_config(false));

    assert_eq!(tasks.active.len(), 1);
    assert_eq!(tasks.active[0].kind, TaskKind::Verify);
    assert_eq!(tasks.recent.len(), 1);
    assert_eq!(tasks.recent[0].kind, TaskKind::Gc);
}

#[test]
fn target_normalization_handles_legacy_sync_and_hex_hostnames() {
    assert_eq!(
        normalize_sync_target("remote1:storeA:storeB:job1"),
        "storeB:job1"
    );
    assert_eq!(normalize_sync_target("storeB"), "storeB");
    assert_eq!(
        strip_snapshot_timestamp("tank:host/deadbeef"),
        "tank:host/deadbeef"
    );
    assert_eq!(
        strip_snapshot_timestamp("tank:vm/100/66DED70D"),
        "tank:vm/100"
    );
    assert_eq!(
        format_target(TaskKind::Gc, "garbage_collection", None, "pbs01"),
        "pbs01"
    );
}
