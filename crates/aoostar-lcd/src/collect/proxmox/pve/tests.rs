use super::*;
use std::collections::HashMap;

fn test_config() -> ProxmoxConfig {
    toml::from_str(
        "kind='pve'\nnode='pve01'\nurl='https://pve.example:8006'\ntoken_file='/run/token'",
    )
    .unwrap()
}

#[test]
fn resources_preserves_all_nodes_filters_templates_and_handles_states() {
    let payload = r#"[
        {"type":"node","node":"pve01","status":"online","cpu":0.2,"mem":1024,"maxmem":4096},
        {"type":"pool","id":"/pool/prod","pool":"prod"},
        {"type":"qemu","id":"qemu/100","vmid":100,"name":"web-01","node":"pve01","status":"running","template":0,"cpu":0.425,"mem":2147483648,"maxmem":4294967296},
        {"type":"lxc","id":"lxc/101","vmid":101,"name":"dns","node":"pve02","status":"stopped","template":0,"cpu":0,"mem":0,"maxmem":536870912},
        {"type":"qemu","id":"qemu/102","vmid":102,"name":"live-mig","node":"pve01","status":"running","lock":"migrate","cpu":0.8,"mem":1000,"maxmem":2000},
        {"type":"qemu","id":"qemu/103","vmid":103,"name":"offline-mig","node":"pve01","status":"stopped","lock":"migrate","cpu":0,"mem":0,"maxmem":2000},
        {"type":"qemu","id":"qemu/104","vmid":104,"name":"paused-vm","node":"pve01","status":"prelaunch","cpu":0.0,"mem":500,"maxmem":1000},
        {"type":"qemu","id":"qemu/900","vmid":900,"name":"ubuntu-tmpl","node":"pve01","status":"stopped","template":1,"cpu":0,"mem":0,"maxmem":2048},
        {"type":"storage","id":"storage/pve01/local-zfs","storage":"local-zfs","node":"pve01","plugintype":"zfspool","status":"available","disk":250.0,"maxdisk":1000.0},
        {"type":"storage","id":"storage/pve02/nas","storage":"nas","node":"pve02","plugintype":"nfs","status":"unknown"}
    ]"#;

    let raw: Vec<RawResource> = serde_json::from_str(payload).unwrap();
    let res = parse_resources(&raw, &test_config());

    assert_eq!(res.guests.len(), 5);
    assert_eq!(res.guests[0].id, 100);
    assert_eq!(res.guests[0].kind, GuestKind::Vm);
    assert_eq!(res.guests[0].state, GuestState::Running);
    assert_eq!(res.guests[0].cpu_percent, Some(42.5));
    assert_eq!(res.guests[0].mem_used, Some(2_147_483_648));
    assert_eq!(res.guests[0].mem_total, Some(4_294_967_296));

    // Remote node guest preserved for parent scope/migration policy; stopped drops synthetic 0 usage.
    assert_eq!(res.guests[1].id, 101);
    assert_eq!(res.guests[1].kind, GuestKind::Lxc);
    assert_eq!(res.guests[1].node, "pve02");
    assert_eq!(res.guests[1].state, GuestState::Stopped);
    assert_eq!(res.guests[1].cpu_percent, None);
    assert_eq!(res.guests[1].mem_used, None);
    assert_eq!(res.guests[1].mem_total, Some(536_870_912));

    assert_eq!(res.guests[2].state, GuestState::Migrating);
    assert_eq!(res.guests[2].cpu_percent, Some(80.0));
    assert_eq!(res.guests[2].mem_used, Some(1_000));

    assert_eq!(res.guests[3].state, GuestState::Migrating);
    assert_eq!(res.guests[3].cpu_percent, None);
    assert_eq!(res.guests[3].mem_used, None);

    assert_eq!(res.guests[4].state, GuestState::Paused);
    assert_eq!(res.guests[4].mem_used, Some(500));

    assert_eq!(res.storage.len(), 2);
    assert_eq!(res.storage[0].name, "local-zfs");
    assert_eq!(res.storage[0].backend, "zfspool");
    assert_eq!(res.storage[0].available, Some(true));
    assert_eq!(res.storage[0].used_percent(), Some(25.0));

    assert_eq!(res.storage[1].name, "nas");
    assert_eq!(res.storage[1].node, "pve02");
    assert_eq!(res.storage[1].available, Some(false));
    assert_eq!(res.storage[1].used_percent(), None);

    let mut with_templates = test_config();
    with_templates.show_templates = true;
    assert!(
        parse_resources(&raw, &with_templates)
            .guests
            .iter()
            .any(|g| g.id == 900)
    );
}

#[test]
fn resources_handles_offline_node_missing_fields_and_disabled_storage() {
    let payload = r#"[
        {"type":"node","node":"pve02","status":"offline"},
        {"type":"qemu","id":"qemu/200","vmid":200,"node":"pve02","status":"unknown"},
        {"type":"qemu","id":"qemu/201","vmid":201,"name":"stale-rrd","node":"pve02","status":"running","cpu":0.9,"mem":4096,"maxmem":8192},
        {"type":"storage","id":"storage/pve02/local","storage":"local","node":"pve02","plugintype":"dir","status":"available","disk":500,"maxdisk":1000},
        {"type":"storage","id":"storage/pve01/disabled-nfs","node":"pve01","plugintype":"nfs","status":"available","enabled":0,"disk":10,"maxdisk":100},
        {"type":"storage","id":"storage/pve01/no-status","storage":"no-status","node":"pve01","plugintype":"dir"},
        {"type":"storage","id":"storage/pve01/zero-cap","storage":"zero-cap","node":"pve01","plugintype":"pbs","status":"available","disk":0,"maxdisk":0}
    ]"#;

    let raw: Vec<RawResource> = serde_json::from_str(payload).unwrap();
    let res = parse_resources(&raw, &test_config());

    assert_eq!(res.guests.len(), 2);
    assert_eq!(res.guests[0].id, 200);
    assert_eq!(res.guests[0].name, "");
    assert_eq!(res.guests[0].state, GuestState::Unknown);
    assert_eq!(res.guests[0].cpu_percent, None);
    assert_eq!(res.guests[0].mem_total, None);

    assert_eq!(res.guests[1].id, 201);
    assert_eq!(res.guests[1].state, GuestState::Unknown);
    assert_eq!(res.guests[1].cpu_percent, None);
    assert_eq!(res.guests[1].mem_used, None);
    assert_eq!(res.guests[1].mem_total, Some(8_192));

    let by_name: HashMap<&str, &Storage> = res
        .storage
        .iter()
        .map(|store| (store.name.as_str(), store))
        .collect();
    assert_eq!(by_name["local"].available, Some(false));
    assert_eq!(by_name["local"].used_percent(), None);
    assert_eq!(by_name["disabled-nfs"].available, Some(false));
    assert_eq!(by_name["disabled-nfs"].used, None);
    assert_eq!(by_name["no-status"].available, None);
    assert_eq!(by_name["zero-cap"].available, Some(true));
    assert_eq!(by_name["zero-cap"].total, None);
    assert_eq!(by_name["zero-cap"].used_percent(), None);
}

#[test]
fn tasks_recognizes_migrations_and_avoids_stale_success_while_keeping_sla_ok() {
    let active_json = r#"[
        {"upid":"UPID:pve01:00001000:00001000:676E1000:qmigrate:105:root@pam:","node":"pve01","type":"qmigrate","id":"105","starttime":1735266304,"status":"RUNNING"},
        {"upid":"UPID:pve01:00001001:00001001:676E1005:hamigrate:vm:106:root@pam:","node":"pve01","type":"hamigrate","id":"vm:106","starttime":1735266309},
        {"upid":"UPID:pve01:00001002:00001002:676E1010:vzdump::root@pam:","node":"pve01","type":"vzdump","id":"","starttime":1735266320,"endtime":1735266400,"status":"TASK ERROR: storage offline"}
    ]"#;
    let archive_json = r#"[
        {"upid":"UPID:pve01:00000900:00000900:676D0000:vzdump::root@pam:","node":"pve01","type":"vzdump","id":"","starttime":1735196672,"endtime":1735197000,"status":"OK"},
        {"upid":"UPID:pve01:00000800:00000800:676C0000:vzdump:100:root@pam:","node":"pve01","type":"vzdump","id":"100","starttime":1735131136,"endtime":1735131500,"status":"WARNINGS: 2"},
        {"upid":"UPID:pve01:00000700:00000700:676B0000:vzdump:100:root@pam:","node":"pve01","type":"vzdump","id":"100","starttime":1735065600,"endtime":1735066000,"status":"OK"}
    ]"#;

    let active_raw: Vec<RawTask> = serde_json::from_str(active_json).unwrap();
    let archive_raw: Vec<RawTask> = serde_json::from_str(archive_json).unwrap();
    let tasks = parse_tasks(&active_raw, &archive_raw, &test_config());

    assert_eq!(tasks.active.len(), 2);
    assert_eq!(tasks.active[0].kind, TaskKind::Migration);
    assert_eq!(tasks.active[0].target, "vm:106");
    assert_eq!(tasks.active[0].guest_id, Some(106));
    assert_eq!(tasks.active[1].kind, TaskKind::Migration);
    assert_eq!(tasks.active[1].target, "105");
    assert_eq!(tasks.active[1].guest_id, Some(105));

    assert_eq!(tasks.recent.len(), 3);
    assert_eq!(tasks.recent[0].target, "pve01");
    assert_eq!(tasks.recent[0].guest_id, None);
    assert_eq!(tasks.recent[0].ended_at, Some(1_735_266_400));
    assert_eq!(tasks.recent[0].result, Some(TaskResult::Error));

    assert_eq!(tasks.recent[1].target, "pve01");
    assert_eq!(tasks.recent[1].ended_at, Some(1_735_197_000));
    assert_eq!(tasks.recent[1].result, Some(TaskResult::Ok));

    assert_eq!(tasks.recent[2].target, "100");
    assert_eq!(tasks.recent[2].guest_id, Some(100));
    assert_eq!(tasks.recent[2].ended_at, Some(1_735_131_500));
    assert_eq!(tasks.recent[2].result, Some(TaskResult::Warning));
}

#[test]
fn tasks_respects_backups_disabled_and_handles_missing_status_and_upid_fallback() {
    let active_json = r#"[
        {"upid":"UPID:pve01:00001000:00001000:676E1000:vzmigrate:202:root@pam:","type":"vzmigrate","id":"202"},
        {"upid":"UPID:pve01:00001001:00001001:676E1002:qmrestore:300:root@pam:","type":"qmrestore","id":"300","starttime":1735266306},
        {"upid":"UPID:pve01:00001002:00001002:676E1003:vzsnapshot:301:root@pam:","type":"vzsnapshot","id":"301","starttime":1735266307}
    ]"#;
    let archive_json = r#"[
        {"upid":"UPID:pve01:00000900:00000900:676D0000:vzdump:100:root@pam:","type":"vzdump","id":"100","starttime":1735196672,"endtime":1735197000},
        {"upid":"UPID:pve01:00000800:00000800:676C0000:vzdump:100:root@pam:","type":"vzdump","id":"100","starttime":1735131136,"endtime":1735131500,"status":"unexpected status"}
    ]"#;

    let active_raw: Vec<RawTask> = serde_json::from_str(active_json).unwrap();
    let archive_raw: Vec<RawTask> = serde_json::from_str(archive_json).unwrap();
    let tasks = parse_tasks(&active_raw, &archive_raw, &test_config());

    assert_eq!(tasks.active.len(), 3);
    assert_eq!(tasks.active[0].kind, TaskKind::Snapshot);
    assert_eq!(tasks.active[0].guest_id, Some(301));
    assert_eq!(tasks.active[1].kind, TaskKind::Restore);
    assert_eq!(tasks.active[1].guest_id, Some(300));
    assert_eq!(tasks.active[2].kind, TaskKind::Migration);
    assert_eq!(tasks.active[2].started_at, 0x676E_1000);
    assert_eq!(tasks.active[2].guest_id, Some(202));
    assert_eq!(tasks.recent.len(), 1);
    assert_eq!(tasks.recent[0].result, Some(TaskResult::Error));

    let mut disabled = test_config();
    disabled.backups.enabled = false;
    let tasks_disabled = parse_tasks(&active_raw, &archive_raw, &disabled);
    assert_eq!(tasks_disabled.active.len(), 3);
    assert!(tasks_disabled.recent.is_empty());
}

#[test]
fn tasks_paths_target_local_node() {
    assert_eq!(
        active_tasks_path("pve01"),
        "/nodes/pve01/tasks?source=active&limit=100"
    );
    assert_eq!(
        backup_archive_path("pve01"),
        "/nodes/pve01/tasks?source=archive&typefilter=vzdump&limit=200"
    );
}

#[test]
fn cluster_distinguishes_clustered_and_standalone_nodes() {
    let clustered_json = r#"[
        {"type":"cluster","id":"cluster","name":"homelab","nodes":3,"quorate":1,"version":5},
        {"type":"node","id":"node/pve03","name":"pve03","online":0,"local":0},
        {"type":"node","id":"node/pve01","name":"pve01","online":1,"local":1},
        {"type":"node","id":"node/pve02","name":"pve02","online":true}
    ]"#;
    let clustered_raw: Vec<RawClusterEntry> = serde_json::from_str(clustered_json).unwrap();
    let clustered = parse_cluster(&clustered_raw);
    assert_eq!(clustered.name, "homelab");
    assert_eq!(clustered.quorate, Some(true));
    assert_eq!(clustered.nodes.len(), 3);
    assert_eq!(clustered.nodes[0].name, "pve01");
    assert_eq!(clustered.nodes[0].online, Some(true));
    assert_eq!(clustered.nodes[1].name, "pve02");
    assert_eq!(clustered.nodes[1].online, Some(true));
    assert_eq!(clustered.nodes[2].name, "pve03");
    assert_eq!(clustered.nodes[2].online, Some(false));

    let standalone_json = r#"[
        {"type":"node","id":"node/pve01","name":"pve01","nodeid":0,"local":1,"online":1}
    ]"#;
    let standalone_raw: Vec<RawClusterEntry> = serde_json::from_str(standalone_json).unwrap();
    let standalone = parse_cluster(&standalone_raw);
    assert_eq!(standalone.name, "");
    assert_eq!(standalone.quorate, None);
    assert!(standalone.nodes.is_empty());

    // Reject invalid PVE boolean integers.
    assert!(
        serde_json::from_str::<Vec<RawClusterEntry>>(
            r#"[{"type":"cluster","name":"bad","quorate":2}]"#
        )
        .is_err()
    );
}
