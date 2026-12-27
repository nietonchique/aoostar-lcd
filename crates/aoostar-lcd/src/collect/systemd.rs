//! systemd: compose stack instances, required units, failed units and
//! maintenance flags. Read-only `systemctl` queries.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::config::{FailedUnitsMode, ServicesConfig, TemplateScope};

use super::proc;

const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(4);
const SHOW_PROPERTIES: &str = "Id,Names,LoadState,ActiveState,UnitFileState,StateChangeTimestampMonotonic,Type,RemainAfterExit,TriggeredBy,Options";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitState {
    /// Name used for problems: stack name for template instances, otherwise
    /// the unit name without its type suffix.
    pub subject: String,
    /// `loaded`, `not-found`, ...
    pub load: String,
    /// `active`, `inactive`, `failed`, `activating`, ...
    pub active: String,
    /// Unix seconds of the last state change, when known.
    pub since: Option<i64>,
    /// A run-to-completion job (`Type=oneshot`), an optional/automount
    /// `.mount` (`TriggeredBy=*.automount` or `nofail`), or a disabled
    /// non-required failed template instance. Its failure is grouped as an
    /// alert, not a service outage.
    pub job: bool,
}

impl UnitState {
    pub fn is_active(&self) -> bool {
        self.active == "active"
    }
}

#[derive(Debug, Clone, Default)]
pub struct SystemdState {
    /// Watched instances of the configured template units.
    pub stacks: Vec<UnitState>,
    /// Configured individual units.
    pub units: Vec<UnitState>,
    /// Units in the `failed` state (excluding ones already covered by stacks/units).
    pub failed: Vec<UnitState>,
    /// Names from the maintenance directory (`ALL` included).
    pub maintenance: HashSet<String>,
    /// Non-fatal collection warnings (e.g. unrecognized `UnitFileState` on an inactive template).
    pub warnings: Vec<String>,
}

impl SystemdState {
    pub fn in_maintenance(&self, subject: &str) -> bool {
        self.maintenance.contains("ALL") || self.maintenance.contains(subject)
    }
}

/// One row of `systemctl list-units --plain --no-legend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub unit: String,
    pub load: String,
    pub active: String,
}

pub fn parse_list_units(text: &str) -> Vec<Listed> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line
                .split_whitespace()
                // Defensive: a status bullet may precede the unit name.
                .skip_while(|field| matches!(*field, "●" | "*" | "○" | "×"));
            let unit = fields.next()?.to_owned();
            let load = fields.next()?.to_owned();
            let active = fields.next()?.to_owned();
            // The sub-state column must exist for the row to be well-formed.
            fields.next()?;
            Some(Listed { unit, load, active })
        })
        .collect()
}

/// Parses unit names from `systemctl list-unit-files --no-legend --no-pager`.
pub fn parse_list_unit_files(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let unit = fields.next()?.to_owned();
            let state = fields.next()?.to_owned();
            Some((unit, state))
        })
        .collect()
}

/// Normalizes a short unit name without a systemd type suffix by appending `.service`.
pub fn normalize_unit_name(name: &str) -> String {
    if name.contains('.') {
        name.to_owned()
    } else {
        format!("{name}.service")
    }
}

/// One block of `systemctl show` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub unit: String,
    pub names: Vec<String>,
    pub load: String,
    pub active: String,
    pub unit_file_state: Option<String>,
    /// Microseconds on `CLOCK_MONOTONIC`; 0 = never changed.
    pub changed_monotonic_us: u64,
    /// Run-to-completion oneshot or optional/automount `.mount` unit.
    pub job: bool,
}

/// Units whose failure is an alert rather than a host service outage:
/// `oneshot` jobs (with or without `RemainAfterExit`) and optional/automount
/// `.mount` units.
fn is_non_outage_unit(unit: &str, properties: &HashMap<&str, &str>) -> bool {
    if properties.get("Type") == Some(&"oneshot") {
        return true;
    }
    if unit.strip_suffix(".mount").is_none() {
        return false;
    }
    let automounted = properties.get("TriggeredBy").is_some_and(|list| {
        list.split_whitespace()
            .any(|trigger| trigger.ends_with(".automount"))
    });
    let nofail = properties
        .get("Options")
        .is_some_and(|opts| opts.split(',').any(|opt| opt == "nofail"));
    automounted || nofail
}

pub fn parse_show(text: &str) -> Vec<Shown> {
    let mut shown = Vec::new();
    for block in text.split("\n\n") {
        let mut properties: HashMap<&str, &str> = HashMap::new();
        for line in block.lines() {
            if let Some((key, value)) = line.split_once('=') {
                properties.insert(key.trim(), value.trim());
            }
        }
        let Some(unit) = properties.get("Id").filter(|id| !id.is_empty()) else {
            continue;
        };
        let names = properties
            .get("Names")
            .map(|list| {
                list.split_whitespace()
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let unit_file_state = properties
            .get("UnitFileState")
            .copied()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        shown.push(Shown {
            unit: (*unit).to_owned(),
            names,
            load: properties
                .get("LoadState")
                .copied()
                .unwrap_or_default()
                .to_owned(),
            active: properties
                .get("ActiveState")
                .copied()
                .unwrap_or_default()
                .to_owned(),
            unit_file_state,
            changed_monotonic_us: properties
                .get("StateChangeTimestampMonotonic")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            job: is_non_outage_unit(unit, &properties),
        });
    }
    shown
}

fn is_masked(shown: Option<&Shown>, load: &str) -> bool {
    load == "masked"
        || shown.is_some_and(|s| {
            s.load == "masked"
                || matches!(
                    s.unit_file_state.as_deref(),
                    Some("masked" | "masked-runtime")
                )
        })
}

fn is_enabled_file_state(state: Option<&str>) -> bool {
    matches!(state, Some("enabled" | "enabled-runtime"))
}

fn is_known_file_state(state: Option<&str>) -> bool {
    matches!(
        state,
        None | Some(
            "" | "enabled"
                | "enabled-runtime"
                | "disabled"
                | "static"
                | "masked"
                | "masked-runtime"
                | "indirect"
                | "generated"
                | "transient"
                | "linked"
                | "linked-runtime"
                | "alias"
                | "not-found"
        )
    )
}

fn is_template_instance(unit: &str, templates: &[String]) -> bool {
    let stem = unit.rsplit_once('.').map_or(unit, |(stem, _)| stem);
    templates.iter().any(|template| {
        stem.strip_prefix(template.as_str())
            .is_some_and(|inst| !inst.is_empty())
    })
}

/// Subject for a unit: the stack name for instances of a configured template
/// (`my-stack@shop.service` -> `shop`), else the unit name without its
/// type suffix (`docker.service` -> `docker`).
pub fn subject_of(unit: &str, templates: &[String]) -> String {
    let stem = unit.rsplit_once('.').map_or(unit, |(stem, _)| stem);
    for template in templates {
        if let Some(instance) = stem.strip_prefix(template.as_str())
            && !instance.is_empty()
        {
            return instance.to_owned();
        }
    }
    stem.to_owned()
}

/// Wall-clock time of a monotonic timestamp given the boot time.
pub fn since_from_monotonic(boot_unix: i64, monotonic_us: u64) -> Option<i64> {
    (monotonic_us > 0).then(|| boot_unix + (monotonic_us / 1_000_000) as i64)
}

/// `/proc/uptime` first field in seconds.
pub fn parse_uptime(text: &str) -> Option<f64> {
    text.split_whitespace().next()?.parse().ok()
}

fn systemctl_raw(args: &[&str], deadline: Option<Instant>) -> anyhow::Result<proc::Captured> {
    let timeout = match deadline {
        Some(limit) => {
            let remaining = limit.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                bail!("systemctl deadline expired");
            }
            remaining.min(SYSTEMCTL_TIMEOUT)
        }
        None => SYSTEMCTL_TIMEOUT,
    };
    proc::run("systemctl", args, timeout).context("systemctl")
}

fn systemctl(args: &[&str], deadline: Option<Instant>) -> anyhow::Result<String> {
    let output = systemctl_raw(args, deadline)?;
    if !output.success {
        bail!("systemctl {} failed", args.first().unwrap_or(&""));
    }
    Ok(output.stdout)
}

/// Runs `systemctl list-unit-files ...`: systemd exits 1 with empty stdout when
/// no unit files match a pattern filter, which is a normal empty result (the
/// caller already proved D-Bus/systemd reachable via `list-units`).
fn systemctl_list_unit_files(args: &[&str], deadline: Option<Instant>) -> anyhow::Result<String> {
    let output = systemctl_raw(args, deadline)?;
    if !output.success && !output.stdout.trim().is_empty() {
        bail!("systemctl {} failed", args.first().unwrap_or(&""));
    }
    Ok(output.stdout)
}

/// Pure assembly from raw `systemctl` outputs, shared by live `read` and unit tests.
pub fn assemble_state(
    config: &ServicesConfig,
    loaded_templates: &[Listed],
    enabled_template_files: &[(String, String)],
    failed_units: &[Listed],
    shown_blocks: &[Shown],
    boot_unix: i64,
    maintenance: HashSet<String>,
) -> SystemdState {
    // Index Shown by canonical Id AND every entry in Names (no duplicate entries).
    let mut details: HashMap<String, &Shown> = HashMap::new();
    for block in shown_blocks {
        details.insert(block.unit.clone(), block);
        for alias in &block.names {
            details.entry(alias.clone()).or_insert(block);
        }
    }

    let templates = &config.templates;

    // 1. Explicit required units (monitored even if disabled, masked, or not-found).
    let mut covered_ids: HashSet<String> = HashSet::new();
    let mut units: Vec<UnitState> = Vec::with_capacity(config.units.len());
    for raw_unit in &config.units {
        let normalized = normalize_unit_name(raw_unit);
        let shown = details
            .get(&normalized)
            .or_else(|| details.get(raw_unit.as_str()))
            .copied();
        let canonical = shown.map_or_else(|| normalized.clone(), |s| s.unit.clone());
        if !covered_ids.insert(canonical.clone()) {
            continue;
        }
        units.push(UnitState {
            subject: subject_of(&normalized, templates),
            load: shown.map_or_else(|| "not-found".to_owned(), |s| s.load.clone()),
            active: shown.map_or_else(|| "inactive".to_owned(), |s| s.active.clone()),
            since: shown.and_then(|s| since_from_monotonic(boot_unix, s.changed_monotonic_us)),
            job: shown.is_some_and(|s| s.job),
        });
    }

    // 2. Auto-discovered template instances (union of loaded + enabled unit files).
    let mut stack_candidates: Vec<(String, String, String, bool)> = Vec::new();
    let mut seen_candidates: HashSet<String> = HashSet::new();
    for listed in loaded_templates {
        if !is_template_instance(&listed.unit, templates) {
            continue;
        }
        if seen_candidates.insert(listed.unit.clone()) {
            stack_candidates.push((
                listed.unit.clone(),
                listed.load.clone(),
                listed.active.clone(),
                false,
            ));
        }
    }
    if config.template_scope == TemplateScope::Enabled {
        for (unit, state) in enabled_template_files {
            if !is_template_instance(unit, templates) {
                continue;
            }
            if !is_enabled_file_state(Some(state.as_str())) {
                continue;
            }
            if seen_candidates.insert(unit.clone()) {
                stack_candidates.push((
                    unit.clone(),
                    "loaded".to_owned(),
                    "inactive".to_owned(),
                    true,
                ));
            }
        }
    }

    let mut stacks: Vec<UnitState> = Vec::new();
    let mut excluded_template_ids: HashSet<String> = HashSet::new();
    let mut warnings: Vec<String> = Vec::new();

    for (unit, listed_load, listed_active, from_enabled_list) in stack_candidates {
        let shown = details.get(&unit).copied();
        let canonical = shown.map_or_else(|| unit.clone(), |s| s.unit.clone());
        let load = shown.map_or(listed_load, |s| s.load.clone());
        let active = shown.map_or(listed_active, |s| s.active.clone());
        let file_state = shown.and_then(|s| s.unit_file_state.as_deref());

        // Masked instances are always excluded from auto-discovery.
        if is_masked(shown, &load) {
            excluded_template_ids.insert(canonical);
            continue;
        }

        let include = match config.template_scope {
            TemplateScope::Loaded => load == "loaded",
            TemplateScope::Enabled => {
                if active == "active" || from_enabled_list || is_enabled_file_state(file_state) {
                    true
                } else {
                    if !is_known_file_state(file_state) {
                        warnings.push(format!(
                            "unknown UnitFileState for {}: {}",
                            subject_of(&unit, templates),
                            file_state.unwrap_or("?")
                        ));
                    }
                    false
                }
            }
        };

        if !include {
            excluded_template_ids.insert(canonical);
            continue;
        }

        if !covered_ids.insert(canonical) {
            continue;
        }
        stacks.push(UnitState {
            subject: subject_of(&unit, templates),
            load,
            active,
            since: shown.and_then(|s| since_from_monotonic(boot_unix, s.changed_monotonic_us)),
            job: shown.is_some_and(|s| s.job),
        });
    }

    // 3. Implicit failed units list (when enabled), deduplicated against stacks/units.
    let mut failed: Vec<UnitState> = Vec::new();
    let mut seen_failed: HashSet<String> = HashSet::new();
    for listed in failed_units {
        let shown = details.get(&listed.unit).copied();
        let canonical = shown.map_or_else(|| listed.unit.clone(), |s| s.unit.clone());
        if covered_ids.contains(&canonical) || !seen_failed.insert(canonical.clone()) {
            continue;
        }
        // A failed disabled/static template excluded from stacks stays a job alert,
        // never promoted to a service outage via the failed list.
        let excluded_template = excluded_template_ids.contains(&canonical)
            || (config.template_scope == TemplateScope::Enabled
                && is_template_instance(&listed.unit, templates)
                && !is_enabled_file_state(shown.and_then(|s| s.unit_file_state.as_deref())));
        if is_masked(shown, &listed.load) && is_template_instance(&listed.unit, templates) {
            continue;
        }
        failed.push(UnitState {
            subject: subject_of(&listed.unit, templates),
            load: shown.map_or_else(|| listed.load.clone(), |s| s.load.clone()),
            active: shown.map_or_else(|| listed.active.clone(), |s| s.active.clone()),
            since: shown.and_then(|s| since_from_monotonic(boot_unix, s.changed_monotonic_us)),
            job: excluded_template || shown.is_some_and(|s| s.job),
        });
    }

    SystemdState {
        stacks,
        units,
        failed,
        maintenance,
        warnings,
    }
}

pub fn read(config: &ServicesConfig, deadline: Option<Instant>) -> anyhow::Result<SystemdState> {
    let now = crate::unix_now();
    let boot_unix = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| parse_uptime(&text))
        .map_or(0, |uptime| now - uptime as i64);

    let patterns: Vec<String> = config
        .templates
        .iter()
        .map(|template| format!("{template}*"))
        .collect();

    let mut loaded_templates = Vec::new();
    let mut enabled_template_files = Vec::new();
    if !patterns.is_empty() {
        let mut list_args = vec![
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
        ];
        list_args.extend(patterns.iter().map(String::as_str));
        loaded_templates = parse_list_units(&systemctl(&list_args, deadline)?);
        loaded_templates.retain(|listed| is_template_instance(&listed.unit, &config.templates));

        if config.template_scope == TemplateScope::Enabled {
            let mut file_args = vec![
                "list-unit-files",
                "--state=enabled,enabled-runtime",
                "--no-legend",
                "--no-pager",
            ];
            file_args.extend(patterns.iter().map(String::as_str));
            enabled_template_files =
                parse_list_unit_files(&systemctl_list_unit_files(&file_args, deadline)?);
            enabled_template_files
                .retain(|(unit, _)| is_template_instance(unit, &config.templates));
        }
    }

    let failed_units = match config.failed_units {
        FailedUnitsMode::All => parse_list_units(&systemctl(
            &[
                "list-units",
                "--state=failed",
                "--plain",
                "--no-legend",
                "--no-pager",
            ],
            deadline,
        )?),
        FailedUnitsMode::Off => Vec::new(),
    };

    // Single `show` call for the deduplicated union of exact units, discovered
    // template instances, and failed units.
    let mut wanted: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |name: String| {
        if seen.insert(name.clone()) {
            wanted.push(name);
        }
    };
    for unit in &config.units {
        push(normalize_unit_name(unit));
    }
    for listed in &loaded_templates {
        push(listed.unit.clone());
    }
    for (unit, _) in &enabled_template_files {
        push(unit.clone());
    }
    for listed in &failed_units {
        push(listed.unit.clone());
    }

    let shown_blocks = if wanted.is_empty() {
        Vec::new()
    } else {
        let mut show_args = vec!["show", "--no-pager", "-p", SHOW_PROPERTIES];
        show_args.extend(wanted.iter().map(String::as_str));
        parse_show(&systemctl(&show_args, deadline)?)
    };

    Ok(assemble_state(
        config,
        &loaded_templates,
        &enabled_template_files,
        &failed_units,
        &shown_blocks,
        boot_unix,
        read_maintenance(config),
    ))
}

fn read_maintenance(config: &ServicesConfig) -> HashSet<String> {
    fs::read_dir(&config.maintenance_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// System power state the stop jobs in `systemctl list-jobs` belong to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Poweroff,
    Reboot,
}

/// Target of the shutdown in progress: the `start` job of `reboot.target`,
/// `kexec.target`, `poweroff.target` or `halt.target`. `None` while the system
/// is not shutting down — a manual unit stop or a deploy restart.
pub fn parse_jobs(text: &str) -> Option<Target> {
    text.lines().find_map(|line| {
        // `JOB UNIT TYPE STATE`, e.g. `412 reboot.target start running`.
        let mut fields = line.split_whitespace();
        let _job = fields.next()?;
        match (fields.next()?, fields.next()?) {
            ("reboot.target" | "kexec.target", "start") => Some(Target::Reboot),
            ("poweroff.target" | "halt.target", "start") => Some(Target::Poweroff),
            _ => None,
        }
    })
}

/// Which power transition is running, if any.
pub fn shutdown_target() -> Option<Target> {
    let jobs = systemctl(&["list-jobs", "--plain", "--no-legend", "--no-pager"], None).ok()?;
    parse_jobs(&jobs)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "\
app-stack@alpha.service    loaded active   exited Compose stack alpha
app-stack@beta.service     loaded inactive dead   Compose stack beta
app-stack@ghost.service    not-found inactive dead app-stack@ghost.service
";

    #[test]
    fn list_units_rows() {
        let rows = parse_list_units(LIST);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].unit, "app-stack@alpha.service");
        assert_eq!(rows[0].load, "loaded");
        assert_eq!(rows[0].active, "active");
        assert_eq!(rows[1].active, "inactive");
        assert_eq!(rows[2].load, "not-found");
        assert_eq!(parse_list_units(""), Vec::new());
        assert_eq!(parse_list_units("short line\n"), Vec::new());
    }

    #[test]
    fn list_units_tolerates_status_bullet() {
        let rows = parse_list_units("● smb.service loaded failed failed Samba\n");
        assert_eq!(rows[0].unit, "smb.service");
        assert_eq!(rows[0].active, "failed");
    }

    #[test]
    fn list_jobs_names_the_power_target() {
        let jobs = "412 docker.service stop done\n413 reboot.target start running\n";
        assert_eq!(parse_jobs(jobs), Some(Target::Reboot));
        let jobs = "412 docker.service stop done\n413 kexec.target start running\n";
        assert_eq!(parse_jobs(jobs), Some(Target::Reboot));
        let jobs = "1 app-stack@web.service stop running\n2 poweroff.target start waiting\n";
        assert_eq!(parse_jobs(jobs), Some(Target::Poweroff));
        assert_eq!(
            parse_jobs("1 poweroff.target start waiting\n2 reboot.target start running\n"),
            Some(Target::Poweroff)
        );
        assert_eq!(parse_jobs("412 docker.service stop running\n"), None);
        assert_eq!(parse_jobs(""), None);
    }

    #[test]
    fn show_blocks() {
        let text = "\
Id=docker.service
Names=docker.service
LoadState=loaded
ActiveState=active
UnitFileState=enabled
StateChangeTimestampMonotonic=142685242939
Type=notify
RemainAfterExit=no

Id=nosuch.service
LoadState=not-found
ActiveState=inactive
StateChangeTimestampMonotonic=0

Id=backup-job.service
LoadState=loaded
ActiveState=failed
UnitFileState=static
StateChangeTimestampMonotonic=1
Type=oneshot
RemainAfterExit=no

Id=app-stack@shop.service
LoadState=loaded
ActiveState=failed
UnitFileState=disabled
StateChangeTimestampMonotonic=1
Type=oneshot
RemainAfterExit=yes
";
        let shown = parse_show(text);
        assert_eq!(shown.len(), 4);
        assert_eq!(shown[0].unit, "docker.service");
        assert_eq!(shown[0].active, "active");
        assert_eq!(shown[0].unit_file_state.as_deref(), Some("enabled"));
        assert_eq!(shown[0].changed_monotonic_us, 142_685_242_939);
        assert_eq!(shown[1].load, "not-found");
        assert_eq!(shown[1].changed_monotonic_us, 0);
        assert_eq!(
            shown.iter().map(|s| s.job).collect::<Vec<_>>(),
            [false, false, true, true]
        );
    }

    #[test]
    fn optional_and_automount_mounts_are_classified_as_jobs() {
        let text = "\
Id=mnt-share.mount
LoadState=loaded
ActiveState=failed
StateChangeTimestampMonotonic=100
Type=cifs
TriggeredBy=mnt-share.automount
Options=ro,guest,vers=3.0,soft,nofail,_netdev

Id=mnt-backup.mount
LoadState=loaded
ActiveState=failed
StateChangeTimestampMonotonic=200
Type=ext4
TriggeredBy=
Options=rw,nofail,noatime

Id=mnt-volumes-data.mount
LoadState=loaded
ActiveState=failed
StateChangeTimestampMonotonic=300
Type=ext4
TriggeredBy=
Options=rw,noatime,x-nofail
";
        let shown = parse_show(text);
        assert_eq!(shown.len(), 3);
        assert_eq!(
            shown.iter().map(|s| s.job).collect::<Vec<_>>(),
            [true, true, false]
        );
    }

    #[test]
    fn template_scope_enabled_handles_disabled_masked_alias_and_unloaded() {
        let config = ServicesConfig {
            templates: vec!["app-stack@".to_owned()],
            template_scope: TemplateScope::Enabled,
            failed_units: FailedUnitsMode::All,
            units: vec![
                "edge-proxy".to_owned(), // short name -> edge-proxy.service
                "my-alias.service".to_owned(),
                "req-disabled.service".to_owned(),
                "missing-unit.service".to_owned(),
            ],
            ..ServicesConfig::default()
        };
        let loaded = parse_list_units(
            "\
app-stack@legacy-proxy.service loaded failed failed Legacy proxy
app-stack@masked-old.service   masked inactive dead Masked old
app-stack@running.service      loaded active exited Running stack
",
        );
        let enabled_files =
            parse_list_unit_files("app-stack@unloaded-down.service enabled disabled\n");
        let failed =
            parse_list_units("app-stack@legacy-proxy.service loaded failed failed Legacy proxy\n");
        let shown = parse_show(
            "\
Id=edge-proxy.service
Names=edge-proxy.service
LoadState=loaded
ActiveState=active
UnitFileState=enabled
Type=simple

Id=real-service.service
Names=real-service.service my-alias.service
LoadState=loaded
ActiveState=active
UnitFileState=enabled
Type=simple

Id=req-disabled.service
Names=req-disabled.service
LoadState=loaded
ActiveState=inactive
UnitFileState=disabled
Type=simple

Id=missing-unit.service
Names=missing-unit.service
LoadState=not-found
ActiveState=inactive
Type=simple

Id=app-stack@legacy-proxy.service
Names=app-stack@legacy-proxy.service
LoadState=loaded
ActiveState=failed
UnitFileState=disabled
Type=oneshot
RemainAfterExit=yes

Id=app-stack@masked-old.service
Names=app-stack@masked-old.service
LoadState=masked
ActiveState=inactive
UnitFileState=masked

Id=app-stack@running.service
Names=app-stack@running.service
LoadState=loaded
ActiveState=active
UnitFileState=enabled
Type=oneshot

Id=app-stack@unloaded-down.service
Names=app-stack@unloaded-down.service
LoadState=loaded
ActiveState=inactive
UnitFileState=enabled
Type=oneshot
",
        );

        let state = assemble_state(
            &config,
            &loaded,
            &enabled_files,
            &failed,
            &shown,
            1000,
            HashSet::new(),
        );
        // Running + unloaded-down are in stacks; legacy-proxy (disabled) and masked-old are NOT.
        let stack_names: Vec<&str> = state.stacks.iter().map(|s| s.subject.as_str()).collect();
        assert_eq!(stack_names, ["running", "unloaded-down"]);
        assert!(state.stacks[0].is_active());
        assert!(!state.stacks[1].is_active());

        // Alias resolved active; explicit disabled & missing stay inactive/not-found.
        let by_unit: HashMap<&str, &UnitState> = state
            .units
            .iter()
            .map(|u| (u.subject.as_str(), u))
            .collect();
        assert!(by_unit["edge-proxy"].is_active());
        assert!(by_unit["my-alias"].is_active());
        assert!(!by_unit["req-disabled"].is_active());
        assert_eq!(by_unit["missing-unit"].load, "not-found");

        // Disabled failed template appears ONLY as a job in failed, not as a stack outage.
        assert_eq!(state.failed.len(), 1);
        assert_eq!(state.failed[0].subject, "legacy-proxy");
        assert!(state.failed[0].job);
    }

    #[test]
    fn subjects() {
        let templates = vec!["app-stack@".to_owned()];
        assert_eq!(subject_of("app-stack@shop.service", &templates), "shop");
        assert_eq!(subject_of("docker.service", &templates), "docker");
        assert_eq!(subject_of("plain", &templates), "plain");
    }

    #[test]
    fn monotonic_to_wall_clock() {
        assert_eq!(since_from_monotonic(1000, 5_500_000), Some(1005));
        assert_eq!(since_from_monotonic(1000, 0), None);
    }

    #[test]
    fn maintenance_flags() {
        let mut state = SystemdState::default();
        state.maintenance.insert("shop".to_owned());
        assert!(state.in_maintenance("shop"));
        assert!(!state.in_maintenance("db"));
        state.maintenance.insert("ALL".to_owned());
        assert!(state.in_maintenance("db"));
    }
}
