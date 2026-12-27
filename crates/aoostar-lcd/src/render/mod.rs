//! Page selection (rotation) and rendering.

pub mod canvas;
pub mod i18n;
mod pages;
pub mod theme;

use image::RgbImage;
use std::time::{Duration, Instant};

use crate::config::proxmox::ClusterMode;
use crate::config::{Config, SourceId};
use crate::model::proxmox::{Guest, GuestState, Kind, Resources};
use crate::model::{Severity, Snapshot};

use i18n::I18n;

pub use pages::{render, render_canvas, shutdown_page};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// Full-screen alarm takeover: a disk failed or a critical service is
    /// down without a maintenance flag. Replaces every other page.
    Alarm,
    /// Boot window: watched services that are not up yet. Replaces every
    /// other page until they are or the window ends; hardware alarms win.
    Startup,
    /// CPU / memory / GPU / HDD summary; always shown, twice as long by default.
    Home,
    /// Outages and firing alerts; only while there are any.
    Problems,
    /// Proxmox VE overview: running/total VM & LXC, host CPU and RAM.
    Pve,
    /// Proxmox VE top 4 guests.
    PveGuests,
    /// Shared Proxmox VE storage / Proxmox Backup Server datastores (PBS main).
    ProxmoxStorage,
    /// Shared Proxmox VE / PBS active and recent tasks.
    ProxmoxTasks,
    /// Proxmox VE cluster quorum and nodes; only while non-empty.
    PveCluster,
    /// External JSON metrics (3 per group, 0-based group index); only while non-empty.
    External(usize),
    /// Running and queued pipelines; only while CI is active.
    Ci,
    /// Per-HDD table: busy %, read, write, temperature; only while disks work.
    Hdd,
    /// Pools (health, scan) and the busiest datasets; shown with the HDD page.
    Zfs,
    Temps,
    Load,
    Space,
}

impl Page {
    pub const ALL: [Self; 16] = [
        Self::Alarm,
        Self::Startup,
        Self::Home,
        Self::Problems,
        Self::Pve,
        Self::PveGuests,
        Self::ProxmoxStorage,
        Self::ProxmoxTasks,
        Self::PveCluster,
        Self::External(0),
        Self::Ci,
        Self::Hdd,
        Self::Zfs,
        Self::Temps,
        Self::Load,
        Self::Space,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            Self::Alarm => "alarm",
            Self::Startup => "startup",
            Self::Home => "home",
            Self::Problems => "problems",
            Self::Pve => "pve",
            Self::PveGuests => "pve_guests",
            Self::ProxmoxStorage => "proxmox_storage",
            Self::ProxmoxTasks => "proxmox_tasks",
            Self::PveCluster => "pve_cluster",
            Self::External(_) => "external",
            Self::Ci => "ci",
            Self::Hdd => "hdd",
            Self::Zfs => "zfs",
            Self::Temps => "temps",
            Self::Load => "load",
            Self::Space => "space",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|page| page.slug() == slug)
    }
}

/// One line of the alarm screen: what is broken and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmItem {
    pub what: String,
    pub why: String,
}

/// One line per broken thing; several reasons for the same thing are joined.
fn push_alarm(items: &mut Vec<AlarmItem>, what: &str, why: String) {
    match items.iter_mut().find(|item| item.what == what) {
        Some(item) => {
            if !item.why.split(", ").any(|known| known == why) {
                item.why.push_str(", ");
                item.why.push_str(&why);
            }
        }
        None => items.push(AlarmItem {
            what: what.to_owned(),
            why,
        }),
    }
}

/// Hardware alarms: a configured disk missing or SMART-failed, a pool leaf
/// device not `ONLINE`, a pool not `ONLINE`, or non-zero pool errors. True in
/// every phase, including the boot window, subject to `[alarms]` policy.
pub fn hardware_alarms(snapshot: &Snapshot, strings: &I18n, config: &Config) -> Vec<AlarmItem> {
    let policy = &config.alarms;
    let mut items: Vec<AlarmItem> = Vec::new();
    for disk in &snapshot.disks {
        if !disk.present {
            if policy.missing_disk {
                push_alarm(
                    &mut items,
                    &disk.label,
                    strings.t("alarm.missing").to_owned(),
                );
            }
        } else if disk.smart_failed && policy.smart_failed {
            push_alarm(
                &mut items,
                &disk.label,
                strings.t("alarm.smart_failed").to_owned(),
            );
        }
    }
    for pool in &snapshot.pools {
        if policy.pool_unhealthy {
            for device in &pool.bad_devices {
                push_alarm(&mut items, &device.name, device.state.clone());
            }
            if pool.health != "ONLINE" {
                push_alarm(&mut items, &pool.name, pool.health.clone());
            }
        }
        if policy.pool_errors && pool.health == "ONLINE" && pool.errors > 0 {
            push_alarm(
                &mut items,
                &pool.name,
                strings.t("alarm.pool_errors").to_owned(),
            );
        }
    }
    items
}

/// Critical services down without a maintenance flag. Expected while the
/// system is booting, so the startup page suppresses them until it ends.
pub fn service_alarms(snapshot: &Snapshot, strings: &I18n, config: &Config) -> Vec<AlarmItem> {
    if !config.alarms.services {
        return Vec::new();
    }
    let mut items: Vec<AlarmItem> = Vec::new();
    for problem in snapshot.health.active_outages() {
        if problem.severity != Severity::Critical {
            continue;
        }
        if problem.hardware || is_legacy_pool_problem(snapshot, problem) {
            continue;
        }
        push_alarm(
            &mut items,
            strings.subject(&problem.subject),
            match problem.detail.as_str() {
                "guest stopped" | "guest missing" | "storage offline" | "quorum lost" => {
                    strings.detail(&problem.detail)
                }
                _ => strings.t("alarm.service_down").to_owned(),
            },
        );
    }
    items
}

/// Recognizes pre-`hardware`-field snapshot fixtures where a pool problem had
/// `hardware: false` by default.
fn is_legacy_pool_problem(snapshot: &Snapshot, problem: &crate::model::Problem) -> bool {
    snapshot.pools.iter().any(|pool| {
        pool.name == problem.subject
            && (problem.detail == "pool errors"
                || problem.detail == format!("pool {}", pool.health))
    })
}

/// Every alarm line: hardware first, then services.
pub fn alarms(snapshot: &Snapshot, strings: &I18n, config: &Config) -> Vec<AlarmItem> {
    let mut items = hardware_alarms(snapshot, strings, config);
    items.extend(service_alarms(snapshot, strings, config));
    items
}

/// Watched services systemd does not report active.
pub fn startup_pending(snapshot: &Snapshot) -> Vec<&str> {
    snapshot
        .services
        .iter()
        .filter(|service| !service.active)
        .map(|service| service.subject.as_str())
        .collect()
}

/// The boot window: recently booted and watched services still coming up.
pub fn startup_relevant(snapshot: &Snapshot, config: &Config) -> bool {
    matches!(
        snapshot.host.uptime_secs,
        Some(uptime) if uptime < config.services.startup_window_secs
    ) && !startup_pending(snapshot).is_empty()
}

pub fn hdd_relevant(snapshot: &Snapshot, config: &Config) -> bool {
    snapshot.hdd_busy_max() >= config.thresholds.hdd_busy_percent.0
        || snapshot
            .pools
            .iter()
            .any(|pool| pool.scan.as_ref().is_some_and(|scan| !scan.paused))
        || snapshot.hdd_self_test_running()
}

pub fn ci_relevant(snapshot: &Snapshot) -> bool {
    !snapshot.ci.running.is_empty() || snapshot.ci.queued.unwrap_or(0) > 0
}

/// Guests shown on `pve_guests`: stopped guests stay in `resources.guests` for
/// overview totals, and are filtered from the top list unless `show_stopped` is set.
pub(crate) fn visible_guests<'a>(
    resources: &'a Resources,
    config: &Config,
) -> impl Iterator<Item = &'a Guest> {
    let show_stopped = config.proxmox.as_ref().is_some_and(|p| p.show_stopped);
    resources
        .guests
        .iter()
        .filter(move |guest| show_stopped || guest.state != GuestState::Stopped)
}

fn proxmox_allowed(config: &Config) -> bool {
    config.sources.proxmox.enabled != Some(false)
}

fn page_visible(page: Page, snapshot: &Snapshot, config: &Config) -> bool {
    match page {
        Page::Home | Page::Temps | Page::Load | Page::Space => true,
        Page::Problems => !snapshot.health.problems.is_empty(),
        Page::Pve => {
            proxmox_allowed(config)
                && snapshot
                    .proxmox
                    .as_ref()
                    .is_some_and(|proxmox| proxmox.kind == Kind::Pve)
        }
        Page::PveGuests => {
            proxmox_allowed(config)
                && snapshot.proxmox.as_ref().is_some_and(|proxmox| {
                    proxmox.kind == Kind::Pve
                        && proxmox
                            .resources
                            .as_ref()
                            .is_some_and(|res| visible_guests(res, config).next().is_some())
                })
        }
        Page::ProxmoxStorage => {
            proxmox_allowed(config)
                && snapshot.proxmox.as_ref().is_some_and(|proxmox| {
                    proxmox.kind == Kind::Pbs
                        || proxmox
                            .resources
                            .as_ref()
                            .is_some_and(|res| !res.storage.is_empty())
                })
        }
        Page::ProxmoxTasks => {
            proxmox_allowed(config)
                && snapshot.proxmox.as_ref().is_some_and(|proxmox| {
                    proxmox
                        .tasks
                        .as_ref()
                        .is_some_and(|tasks| !tasks.active.is_empty() || !tasks.recent.is_empty())
                })
        }
        Page::PveCluster => {
            proxmox_allowed(config)
                && config
                    .proxmox
                    .as_ref()
                    .is_none_or(|cfg| cfg.cluster != ClusterMode::Off)
                && snapshot.proxmox.as_ref().is_some_and(|proxmox| {
                    proxmox.kind == Kind::Pve
                        && proxmox
                            .cluster
                            .as_ref()
                            .is_some_and(|cluster| !cluster.nodes.is_empty())
                })
        }
        Page::External(_) => !snapshot.external.is_empty(),
        Page::Ci => {
            (config.source_enabled(SourceId::Docker) || config.source_enabled(SourceId::Queue))
                && ci_relevant(snapshot)
        }
        Page::Hdd => hdd_relevant(snapshot, config),
        Page::Zfs => config.source_enabled(SourceId::Pools) && hdd_relevant(snapshot, config),
        Page::Alarm | Page::Startup => false,
    }
}

/// Pages for the current state. An alarm replaces everything; otherwise
/// configured (or default) rotating pages filtered by relevance and enabled modules.
pub fn plan(snapshot: &Snapshot, config: &Config, strings: &I18n) -> Vec<Page> {
    if !hardware_alarms(snapshot, strings, config).is_empty() {
        return vec![Page::Alarm];
    }
    if startup_relevant(snapshot, config) {
        return vec![Page::Startup];
    }
    if !service_alarms(snapshot, strings, config).is_empty() {
        return vec![Page::Alarm];
    }

    let visible = |page: &Page| page_visible(*page, snapshot, config);
    // Validation guarantees at least one permanent page for custom orders.
    match &config.display.pages {
        Some(slugs) => slugs
            .iter()
            .filter_map(|slug| Page::from_slug(slug))
            .filter(visible)
            .collect(),
        None => Page::ALL.into_iter().filter(visible).collect(),
    }
}

pub const EXTERNAL_PAGE_SIZE: usize = 3;

pub struct Rotation {
    plan: Vec<Page>,
    index: usize,
    shown_at: Instant,
    /// Group index currently displayed when on `Page::External`.
    external_group: usize,
    /// Next group index to display the next time `Page::External` is entered.
    external_next: usize,
}

impl Rotation {
    pub fn new(now: Instant) -> Self {
        Self {
            plan: vec![Page::Home],
            index: 0,
            shown_at: now,
            external_group: 0,
            external_next: 0,
        }
    }

    fn external_groups(snapshot: &Snapshot) -> usize {
        snapshot.external.len().div_ceil(EXTERNAL_PAGE_SIZE).max(1)
    }

    fn enter_external(&mut self, groups: usize) {
        self.external_group = self.external_next % groups;
        self.external_next = (self.external_group + 1) % groups;
    }

    /// Current page plus its 0-based position and the plan length.
    pub fn tick(
        &mut self,
        snapshot: &Snapshot,
        config: &Config,
        strings: &I18n,
        now: Instant,
    ) -> (Page, usize, usize) {
        let groups = Self::external_groups(snapshot);
        let current = self.plan[self.index];
        let next_plan = plan(snapshot, config, strings);
        if next_plan != self.plan {
            self.index = next_plan
                .iter()
                .position(|page| *page == current)
                .unwrap_or(0);
            if next_plan[self.index] != current {
                self.shown_at = now;
                if matches!(next_plan[self.index], Page::External(_)) {
                    self.enter_external(groups);
                }
            }
            self.plan = next_plan;
        }
        let page = self.plan[self.index];
        if now.duration_since(self.shown_at) >= dwell(page, config) {
            self.index = (self.index + 1) % self.plan.len();
            self.shown_at = now;
            if matches!(self.plan[self.index], Page::External(_)) {
                self.enter_external(groups);
            }
        }
        let resolved = match self.plan[self.index] {
            Page::External(_) => {
                if self.external_group >= groups {
                    self.external_group = groups - 1;
                }
                Page::External(self.external_group)
            }
            other => other,
        };
        (resolved, self.index, self.plan.len())
    }
}

fn dwell(page: Page, config: &Config) -> Duration {
    if let Some(&override_secs) = config.display.durations.get(page.slug()) {
        return Duration::from_secs(override_secs);
    }
    let base = Duration::from_secs(config.display.page_seconds);
    if page == Page::Home { base * 2 } else { base }
}

/// Renders every page of a snapshot (offline preview).
pub fn render_all(
    snapshot: &Snapshot,
    config: &Config,
    now_unix: i64,
    strings: &I18n,
) -> Vec<(Page, RgbImage)> {
    Page::ALL
        .iter()
        .enumerate()
        .map(|(index, page)| {
            (
                *page,
                render(
                    *page,
                    snapshot,
                    config,
                    now_unix,
                    (index, Page::ALL.len()),
                    true,
                    strings,
                ),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        BadDevice, Disk, ExternalMetric, Pipeline, Pool, Problem, ProblemClass, ServiceStatus,
    };

    fn config() -> Config {
        Config::parse(
            "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
             [zfs]\npools = [\"tank\"]\n\
             [sources.docker]\nenabled = true\n",
        )
        .unwrap()
    }

    fn test_strings() -> I18n {
        I18n::russian()
    }

    fn outage(subject: &str, severity: Severity) -> Problem {
        Problem {
            class: ProblemClass::Outage,
            severity,
            subject: subject.to_owned(),
            ..Problem::default()
        }
    }

    #[test]
    fn calm_state_shows_only_summary_and_detail_pages() {
        let pages = plan(&Snapshot::default(), &config(), &I18n::english());
        assert_eq!(pages, [Page::Home, Page::Temps, Page::Load, Page::Space]);
    }

    #[test]
    fn running_ci_and_alerts_add_contextual_pages_after_home() {
        let mut snapshot = Snapshot::default();
        snapshot.ci.running.push(Pipeline::default());
        snapshot.health.problems.push(Problem::default());
        let pages = plan(&snapshot, &config(), &I18n::english());
        assert_eq!(&pages[..3], [Page::Home, Page::Problems, Page::Ci]);
    }

    #[test]
    fn custom_pages_and_durations_are_honored() {
        let cfg = Config::parse(
            "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
             page_seconds = 10\n\
             pages = [\"home\", \"external\"]\n\
             [display.durations]\nhome = 5\nexternal = 7\n",
        )
        .unwrap();
        let mut snap = Snapshot::default();
        for i in 0..4 {
            snap.external.push(ExternalMetric {
                source: "ups".into(),
                label: format!("M{i}"),
                value: format!("{i}"),
            });
        }
        assert_eq!(
            plan(&snap, &cfg, &I18n::english()),
            [Page::Home, Page::External(0)]
        );
        let t0 = Instant::now();
        let mut rot = Rotation::new(t0);
        assert_eq!(rot.tick(&snap, &cfg, &I18n::english(), t0).0, Page::Home);
        // After 5s (custom home duration) advances to External(0).
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(
            rot.tick(&snap, &cfg, &I18n::english(), t1).0,
            Page::External(0)
        );
        // Staying on External(0) during its dwell does NOT reset or advance group.
        assert_eq!(
            rot.tick(&snap, &cfg, &I18n::english(), t1 + Duration::from_secs(3))
                .0,
            Page::External(0)
        );
        // After 7s returns to Home, then next visit shows External(1).
        let t2 = t1 + Duration::from_secs(7);
        assert_eq!(rot.tick(&snap, &cfg, &I18n::english(), t2).0, Page::Home);
        let t3 = t2 + Duration::from_secs(5);
        assert_eq!(
            rot.tick(&snap, &cfg, &I18n::english(), t3).0,
            Page::External(1)
        );
    }

    #[test]
    fn only_unplanned_critical_outage_raises_the_alarm() {
        let cfg = config();
        let mut snapshot = Snapshot::default();
        snapshot
            .health
            .problems
            .push(outage("backup", Severity::Maintenance));
        snapshot
            .health
            .problems
            .push(outage("cars", Severity::Warning));
        assert_eq!(alarms(&snapshot, &test_strings(), &cfg), Vec::new());
        assert_ne!(plan(&snapshot, &cfg, &I18n::english()), [Page::Alarm]);

        snapshot
            .health
            .problems
            .push(outage("immich", Severity::Critical));
        assert_eq!(
            alarms(&snapshot, &test_strings(), &cfg),
            [AlarmItem {
                what: "immich".into(),
                why: "лежит".into()
            }]
        );
        assert_eq!(plan(&snapshot, &cfg, &I18n::english()), [Page::Alarm]);
    }

    #[test]
    fn alarm_policy_flags_gate_takeover_without_dropping_problems() {
        let cfg = Config::parse(
            "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
             [alarms]\nservices = false\npool_errors = true\n",
        )
        .unwrap();
        let mut snap = Snapshot::default();
        snap.health.problems.push(outage("web", Severity::Critical));
        // Services alarm disabled -> stays on Problems, no takeover.
        assert_eq!(alarms(&snap, &I18n::english(), &cfg), Vec::new());
        assert_ne!(plan(&snap, &cfg, &I18n::english()), [Page::Alarm]);

        // ONLINE pool with errors > 0 triggers hardware alarm even during boot.
        snap.host.uptime_secs = Some(30);
        snap.services.push(ServiceStatus {
            subject: "web".into(),
            active: false,
        });
        snap.pools.push(Pool {
            name: "tank".into(),
            health: "ONLINE".into(),
            errors: 2,
            ..Pool::default()
        });
        assert_eq!(plan(&snap, &cfg, &I18n::english()), [Page::Alarm]);
        assert_eq!(
            hardware_alarms(&snap, &I18n::english(), &cfg),
            [AlarmItem {
                what: "tank".into(),
                why: "pool errors".into()
            }]
        );
    }

    #[test]
    fn boot_window_shows_startup_page_not_service_alarm() {
        let mut snapshot = Snapshot::default();
        snapshot.host.uptime_secs = Some(90);
        snapshot.services = vec![
            ServiceStatus {
                subject: "gitea".into(),
                active: true,
            },
            ServiceStatus {
                subject: "immich".into(),
                active: false,
            },
        ];
        assert_eq!(startup_pending(&snapshot), ["immich"]);
        assert!(startup_relevant(&snapshot, &config()));
        assert_eq!(
            plan(&snapshot, &config(), &I18n::english()),
            [Page::Startup]
        );
    }

    #[test]
    fn boot_window_suppresses_service_alarm_but_not_hardware() {
        let cfg = config();
        let mut snapshot = Snapshot::default();
        snapshot.host.uptime_secs = Some(90);
        snapshot.services = vec![ServiceStatus {
            subject: "immich".into(),
            active: false,
        }];
        snapshot
            .health
            .problems
            .push(outage("immich", Severity::Critical));
        assert_eq!(plan(&snapshot, &cfg, &I18n::english()), [Page::Startup]);

        snapshot.host.uptime_secs = Some(1200);
        assert!(!startup_relevant(&snapshot, &cfg));
        assert_eq!(plan(&snapshot, &cfg, &I18n::english()), [Page::Alarm]);

        snapshot.host.uptime_secs = Some(90);
        snapshot.disks.push(Disk::default());
        assert_eq!(plan(&snapshot, &cfg, &I18n::english()), [Page::Alarm]);
    }

    #[test]
    fn startup_page_ends_when_every_watched_service_is_active() {
        let mut snapshot = Snapshot::default();
        snapshot.host.uptime_secs = Some(60);
        snapshot.services = vec![ServiceStatus {
            subject: "docker".into(),
            active: true,
        }];
        assert_eq!(
            plan(&snapshot, &config(), &I18n::english()),
            [Page::Home, Page::Temps, Page::Load, Page::Space]
        );
    }

    #[test]
    fn failed_disks_and_degraded_pool_each_get_a_line() {
        let cfg = config();
        let mut snapshot = Snapshot {
            disks: vec![
                Disk {
                    label: "H1".into(),
                    present: true,
                    ..Disk::default()
                },
                Disk {
                    label: "H2".into(),
                    present: false,
                    ..Disk::default()
                },
                Disk {
                    label: "H3".into(),
                    present: true,
                    smart_failed: true,
                    ..Disk::default()
                },
            ],
            pools: vec![Pool {
                name: "tank".into(),
                health: "DEGRADED".into(),
                bad_devices: vec![BadDevice {
                    name: "H2".into(),
                    state: "UNAVAIL".into(),
                }],
                ..Pool::default()
            }],
            ..Snapshot::default()
        };
        snapshot.health.problems.push(Problem {
            hardware: true,
            ..outage("tank", Severity::Critical)
        });
        let lines: Vec<String> = alarms(&snapshot, &test_strings(), &cfg)
            .into_iter()
            .map(|item| format!("{}: {}", item.what, item.why))
            .collect();
        assert_eq!(
            lines,
            ["H2: пропал, UNAVAIL", "H3: SMART отказ", "tank: DEGRADED",]
        );
    }

    #[test]
    fn rotation_keeps_current_page_when_plan_changes() {
        let cfg = config();
        let start = Instant::now();
        let mut rotation = Rotation::new(start);
        let mut snapshot = Snapshot::default();
        let en = I18n::english();

        assert_eq!(rotation.tick(&snapshot, &cfg, &en, start).0, Page::Home);
        let at_temps = start + Duration::from_secs(20);
        assert_eq!(rotation.tick(&snapshot, &cfg, &en, at_temps).0, Page::Temps);

        snapshot.ci.running.push(Pipeline::default());
        assert_eq!(
            rotation
                .tick(&snapshot, &cfg, &en, at_temps + Duration::from_secs(1))
                .0,
            Page::Temps
        );
    }

    #[test]
    fn proxmox_pve_pages_are_visible_from_fixture_with_default_config() {
        use crate::model::proxmox::{
            Cluster, GuestKind, Node, Proxmox, Storage, Task, TaskKind, TaskResult, Tasks,
        };

        let cfg = Config::parse(include_str!("../../../../config.example.toml")).unwrap();
        let mut snap = Snapshot {
            proxmox: Some(Proxmox {
                kind: Kind::Pve,
                node: "pve1".into(),
                resources: Some(Resources {
                    guests: vec![
                        Guest {
                            id: 101,
                            kind: GuestKind::Vm,
                            name: "app".into(),
                            node: "pve1".into(),
                            state: GuestState::Running,
                            cpu_percent: Some(12.0),
                            mem_used: Some(2 << 30),
                            mem_total: Some(4 << 30),
                        },
                        Guest {
                            id: 102,
                            kind: GuestKind::Lxc,
                            name: "idle".into(),
                            node: "pve1".into(),
                            state: GuestState::Stopped,
                            ..Guest::default()
                        },
                    ],
                    storage: vec![Storage {
                        name: "local-zfs".into(),
                        node: "pve1".into(),
                        backend: "zfspool".into(),
                        available: Some(true),
                        used: Some(400 << 30),
                        total: Some(1000 << 30),
                    }],
                }),
                tasks: Some(Tasks {
                    active: Vec::new(),
                    recent: vec![Task {
                        kind: TaskKind::Backup,
                        target: "vm/101".into(),
                        started_at: 100,
                        ended_at: Some(200),
                        result: Some(TaskResult::Ok),
                        ..Task::default()
                    }],
                }),
                cluster: Some(Cluster {
                    name: "lab".into(),
                    quorate: Some(true),
                    nodes: vec![
                        Node {
                            name: "pve1".into(),
                            online: Some(true),
                        },
                        Node {
                            name: "pve2".into(),
                            online: Some(true),
                        },
                    ],
                }),
            }),
            ..Snapshot::default()
        };

        assert_eq!(
            plan(&snap, &cfg, &I18n::english()),
            [
                Page::Home,
                Page::Pve,
                Page::PveGuests,
                Page::ProxmoxStorage,
                Page::ProxmoxTasks,
                Page::PveCluster,
                Page::Temps,
                Page::Load,
                Page::Space,
            ]
        );

        // Standalone cluster with empty nodes skips pve_cluster.
        snap.proxmox.as_mut().unwrap().cluster = Some(Cluster::default());
        assert!(!plan(&snap, &cfg, &I18n::english()).contains(&Page::PveCluster));

        // Only stopped guests: pve overview stays, pve_guests skipped unless show_stopped=true.
        snap.proxmox
            .as_mut()
            .unwrap()
            .resources
            .as_mut()
            .unwrap()
            .guests
            .retain(|g| g.state == GuestState::Stopped);
        let without_stopped = plan(&snap, &cfg, &I18n::english());
        assert!(without_stopped.contains(&Page::Pve));
        assert!(!without_stopped.contains(&Page::PveGuests));

        let show_stopped_cfg = Config::parse(
            "[display]\ndevice = \"/dev/ttyS0\"\n\
             [proxmox]\nkind = \"pve\"\nnode = \"pve1\"\n\
             url = \"https://pve.example:8006\"\ntoken_file = \"/run/token\"\n\
             show_stopped = true\n",
        )
        .unwrap();
        assert!(plan(&snap, &show_stopped_cfg, &I18n::english()).contains(&Page::PveGuests));

        // Explicit [sources.proxmox] enabled = false hides all Proxmox pages.
        let disabled_cfg = Config::parse(
            "[display]\ndevice = \"/dev/ttyS0\"\n\
             [sources.proxmox]\nenabled = false\n",
        )
        .unwrap();
        assert_eq!(
            plan(&snap, &disabled_cfg, &I18n::english()),
            [Page::Home, Page::Temps, Page::Load, Page::Space]
        );
    }

    #[test]
    fn proxmox_pbs_uses_storage_as_main_and_skips_pve_pages() {
        use crate::model::proxmox::{Proxmox, Storage, Task, TaskKind, TaskResult, Tasks};

        let cfg = Config::parse(include_str!("../../../../config.example.toml")).unwrap();
        let mut snap = Snapshot {
            proxmox: Some(Proxmox {
                kind: Kind::Pbs,
                node: "localhost".into(),
                resources: Some(Resources {
                    guests: Vec::new(),
                    storage: vec![Storage {
                        name: "backups".into(),
                        node: "localhost".into(),
                        backend: "pbs".into(),
                        available: Some(true),
                        used: Some(3 << 40),
                        total: Some(10 << 40),
                    }],
                }),
                tasks: Some(Tasks {
                    active: vec![Task {
                        kind: TaskKind::Verify,
                        target: "backups".into(),
                        started_at: 500,
                        ..Task::default()
                    }],
                    recent: vec![Task {
                        kind: TaskKind::Gc,
                        target: "backups".into(),
                        started_at: 100,
                        ended_at: Some(150),
                        result: Some(TaskResult::Ok),
                        ..Task::default()
                    }],
                }),
                cluster: None,
            }),
            ..Snapshot::default()
        };

        assert_eq!(
            plan(&snap, &cfg, &I18n::english()),
            [
                Page::Home,
                Page::ProxmoxStorage,
                Page::ProxmoxTasks,
                Page::Temps,
                Page::Load,
                Page::Space,
            ]
        );

        // Even with no tasks and no fresh resources, PBS storage stays as the PBS main page.
        snap.proxmox.as_mut().unwrap().resources = None;
        snap.proxmox.as_mut().unwrap().tasks = None;
        assert_eq!(
            plan(&snap, &cfg, &I18n::english()),
            [
                Page::Home,
                Page::ProxmoxStorage,
                Page::Temps,
                Page::Load,
                Page::Space,
            ]
        );
    }

    #[test]
    fn proxmox_slugs_roundtrip_and_rotate_with_custom_durations() {
        use crate::model::proxmox::{Proxmox, Storage};

        for (slug, expected) in [
            ("pve", Page::Pve),
            ("pve_guests", Page::PveGuests),
            ("pve_cluster", Page::PveCluster),
            ("proxmox_storage", Page::ProxmoxStorage),
            ("proxmox_tasks", Page::ProxmoxTasks),
        ] {
            assert_eq!(Page::from_slug(slug), Some(expected));
            assert_eq!(expected.slug(), slug);
        }

        let cfg = Config::parse(
            "[display]\ndevice = \"/dev/ttyS0\"\n\
             page_seconds = 10\n\
             pages = [\"home\", \"proxmox_storage\"]\n\
             [display.durations]\nhome = 4\nproxmox_storage = 6\n",
        )
        .unwrap();
        let snap = Snapshot {
            proxmox: Some(Proxmox {
                kind: Kind::Pbs,
                node: "localhost".into(),
                resources: Some(Resources {
                    guests: Vec::new(),
                    storage: vec![Storage {
                        name: "main".into(),
                        available: Some(true),
                        used: Some(1 << 30),
                        total: Some(10 << 30),
                        ..Storage::default()
                    }],
                }),
                tasks: None,
                cluster: None,
            }),
            ..Snapshot::default()
        };

        let en = I18n::english();
        let t0 = Instant::now();
        let mut rot = Rotation::new(t0);
        assert_eq!(rot.tick(&snap, &cfg, &en, t0).0, Page::Home);
        let t1 = t0 + Duration::from_secs(4);
        assert_eq!(rot.tick(&snap, &cfg, &en, t1).0, Page::ProxmoxStorage);
        let t2 = t1 + Duration::from_secs(6);
        assert_eq!(rot.tick(&snap, &cfg, &en, t2).0, Page::Home);
    }
}
