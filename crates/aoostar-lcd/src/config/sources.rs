//! Per-source scheduling, sensor selection, and external JSON file configuration.

use std::collections::HashSet;
use std::path::{Component, PathBuf};
use std::time::Duration;

use anyhow::bail;
use serde::Deserialize;

use crate::model::DiskKind;

use super::Config;

pub const DEFAULT_GRACE_INTERVALS: u32 = 3;
pub const DEFAULT_SNAPSHOT_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_MAX_EXTERNAL: usize = 8;

/// Built-in collector source identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SourceId {
    Docker,
    Systemd,
    Gpu,
    Alerts,
    Pools,
    Queue,
    Smart,
    Hwmon,
    Volumes,
    Datasets,
    Cgroups,
    Proxmox,
}

impl SourceId {
    pub const ALL: [Self; 12] = [
        Self::Docker,
        Self::Systemd,
        Self::Gpu,
        Self::Alerts,
        Self::Pools,
        Self::Queue,
        Self::Smart,
        Self::Hwmon,
        Self::Volumes,
        Self::Datasets,
        Self::Cgroups,
        Self::Proxmox,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Systemd => "systemd",
            Self::Gpu => "gpu",
            Self::Alerts => "alerts",
            Self::Pools => "pools",
            Self::Queue => "queue",
            Self::Smart => "smart",
            Self::Hwmon => "hwmon",
            Self::Volumes => "volumes",
            Self::Datasets => "datasets",
            Self::Cgroups => "cgroups",
            Self::Proxmox => "proxmox",
        }
    }

    pub const fn default_interval_secs(self) -> u64 {
        match self {
            Self::Docker | Self::Systemd | Self::Gpu => 5,
            Self::Alerts => 15,
            Self::Pools | Self::Queue => 30,
            Self::Smart => 60,
            Self::Hwmon | Self::Volumes | Self::Datasets => 1,
            Self::Cgroups => 2,
            Self::Proxmox => 10,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceToggle {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u64>,
    pub required: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GpuSourceConfig {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u64>,
    pub required: Option<bool>,
    /// Index, GPU UUID, or PCI bus ID passed directly to `nvidia-smi --id=...`.
    pub device: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HwmonConfig {
    pub enabled: Option<bool>,
    pub interval_secs: Option<u64>,
    pub required: Option<bool>,
    /// Explicit hwmon chip names for CPU temperature (empty list disables CPU temp).
    pub cpu_chips: Option<Vec<String>>,
    /// Preferred sensor labels for CPU temperature in priority order.
    pub cpu_labels: Option<Vec<String>>,
    /// Explicit hwmon chip names for RAM temperature (empty list disables RAM temp).
    pub ram_chips: Option<Vec<String>>,
    /// Explicit hwmon chip names for chassis fans (empty list disables fans).
    pub fan_chips: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourcesConfig {
    /// Failed source keeps its last good value for this many refresh intervals.
    pub grace_intervals: u32,
    /// Maximum total seconds `collect_once` waits for slow sources.
    pub snapshot_timeout_secs: u64,
    /// Maximum number of enabled `[[external]]` file sources.
    pub max_external: usize,
    pub docker: SourceToggle,
    pub systemd: SourceToggle,
    pub gpu: GpuSourceConfig,
    pub alerts: SourceToggle,
    pub pools: SourceToggle,
    pub queue: SourceToggle,
    pub smart: SourceToggle,
    pub hwmon: HwmonConfig,
    pub volumes: SourceToggle,
    pub datasets: SourceToggle,
    pub cgroups: SourceToggle,
    pub proxmox: SourceToggle,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            grace_intervals: DEFAULT_GRACE_INTERVALS,
            snapshot_timeout_secs: DEFAULT_SNAPSHOT_TIMEOUT_SECS,
            max_external: DEFAULT_MAX_EXTERNAL,
            docker: SourceToggle::default(),
            systemd: SourceToggle::default(),
            gpu: GpuSourceConfig::default(),
            alerts: SourceToggle::default(),
            pools: SourceToggle::default(),
            queue: SourceToggle::default(),
            smart: SourceToggle::default(),
            hwmon: HwmonConfig::default(),
            volumes: SourceToggle::default(),
            datasets: SourceToggle::default(),
            cgroups: SourceToggle::default(),
            proxmox: SourceToggle::default(),
        }
    }
}

impl SourcesConfig {
    fn schedule(&self, id: SourceId) -> SourceToggle {
        match id {
            SourceId::Docker => self.docker,
            SourceId::Systemd => self.systemd,
            SourceId::Gpu => SourceToggle {
                enabled: self.gpu.enabled,
                required: self.gpu.required,
                interval_secs: self.gpu.interval_secs,
            },
            SourceId::Alerts => self.alerts,
            SourceId::Pools => self.pools,
            SourceId::Queue => self.queue,
            SourceId::Smart => self.smart,
            SourceId::Hwmon => SourceToggle {
                enabled: self.hwmon.enabled,
                required: self.hwmon.required,
                interval_secs: self.hwmon.interval_secs,
            },
            SourceId::Volumes => self.volumes,
            SourceId::Datasets => self.datasets,
            SourceId::Cgroups => self.cgroups,
            SourceId::Proxmox => self.proxmox,
        }
    }

    pub fn interval(&self, id: SourceId) -> Duration {
        Duration::from_secs(
            self.schedule(id)
                .interval_secs
                .unwrap_or_else(|| id.default_interval_secs()),
        )
    }

    pub fn is_enabled(&self, id: SourceId, config: &Config) -> bool {
        if let Some(enabled) = self.schedule(id).enabled {
            return enabled;
        }
        match id {
            SourceId::Docker
            | SourceId::Systemd
            | SourceId::Gpu
            | SourceId::Hwmon
            | SourceId::Cgroups => true,
            SourceId::Proxmox => config.proxmox.is_some(),
            SourceId::Alerts => config.alerts.is_some(),
            SourceId::Pools | SourceId::Datasets => config.zfs.is_some(),
            SourceId::Queue => config.ci.prometheus_url.is_some() && config.ci.has_queue_query(),
            SourceId::Smart => config.disks.iter().any(|disk| disk.kind == DiskKind::Hdd),
            SourceId::Volumes => !config.volumes.is_empty(),
        }
    }

    pub fn is_required(&self, id: SourceId, config: &Config) -> bool {
        let schedule = self.schedule(id);
        if let Some(required) = schedule.required {
            return required;
        }
        if schedule.enabled == Some(true) {
            return true;
        }
        match id {
            SourceId::Systemd => {
                !config.services.units.is_empty() || !config.services.templates.is_empty()
            }
            SourceId::Alerts => config.alerts.is_some(),
            SourceId::Pools | SourceId::Datasets => config.zfs.is_some(),
            SourceId::Smart => config.disks.iter().any(|disk| disk.kind == DiskKind::Hdd),
            SourceId::Queue => config.ci.prometheus_url.is_some() && config.ci.has_queue_query(),
            SourceId::Volumes => !config.volumes.is_empty(),
            SourceId::Gpu => self.gpu.device.is_some(),
            SourceId::Hwmon => {
                self.hwmon.cpu_chips.is_some()
                    || self.hwmon.ram_chips.is_some()
                    || self.hwmon.fan_chips.is_some()
            }
            SourceId::Docker | SourceId::Cgroups => false,
            SourceId::Proxmox => config.proxmox.is_some(),
        }
    }

    pub fn validate(&self, config: &Config) -> anyhow::Result<()> {
        if self.grace_intervals == 0 {
            bail!("sources.grace_intervals must be positive");
        }
        if self.snapshot_timeout_secs == 0 {
            bail!("sources.snapshot_timeout_secs must be positive");
        }
        if self.max_external == 0 {
            bail!("sources.max_external must be positive");
        }
        for id in SourceId::ALL {
            let secs = self.interval(id).as_secs();
            if secs == 0 {
                bail!("sources.{}.interval_secs must be positive", id.as_str());
            }
            if Duration::from_secs(secs)
                .checked_mul(self.grace_intervals)
                .is_none()
            {
                bail!(
                    "sources.{}.interval_secs * sources.grace_intervals overflows",
                    id.as_str()
                );
            }
        }
        if self.proxmox.enabled == Some(true) && config.proxmox.is_none() {
            bail!("sources.proxmox.enabled = true requires a [proxmox] section");
        }
        if self.alerts.enabled == Some(true) && config.alerts.is_none() {
            bail!("sources.alerts.enabled = true requires an [alerts] section");
        }
        if self.pools.enabled == Some(true) && config.zfs.is_none() {
            bail!("sources.pools.enabled = true requires a [zfs] section");
        }
        if self.datasets.enabled == Some(true) && config.zfs.is_none() {
            bail!("sources.datasets.enabled = true requires a [zfs] section");
        }
        if self.smart.enabled == Some(true)
            && !config.disks.iter().any(|disk| disk.kind == DiskKind::Hdd)
        {
            bail!(
                "sources.smart.enabled = true requires at least one [[disk]] with kind = \"hdd\""
            );
        }
        if self.volumes.enabled == Some(true) && config.volumes.is_empty() {
            bail!("sources.volumes.enabled = true requires at least one [[volume]]");
        }
        if self.queue.enabled == Some(true) {
            if config.ci.prometheus_url.is_none() {
                bail!("sources.queue.enabled = true requires ci.prometheus_url");
            }
            if !config.ci.has_queue_query() {
                bail!("sources.queue.enabled = true requires ci.queue_query");
            }
        }
        if let Some(device) = &self.gpu.device
            && (device.trim().is_empty() || device.chars().any(char::is_control))
        {
            bail!("sources.gpu.device must be a non-empty GPU index, UUID, or PCI ID");
        }
        for (field, list) in [
            ("sources.hwmon.cpu_chips", &self.hwmon.cpu_chips),
            ("sources.hwmon.cpu_labels", &self.hwmon.cpu_labels),
            ("sources.hwmon.ram_chips", &self.hwmon.ram_chips),
            ("sources.hwmon.fan_chips", &self.hwmon.fan_chips),
        ] {
            if let Some(items) = list {
                for item in items {
                    if item.trim().is_empty() {
                        bail!("{field} must not contain empty strings");
                    }
                }
            }
        }
        Ok(())
    }
}

/// Optional user-defined local JSON metric/alert file (`[[external]]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalSourceConfig {
    pub id: String,
    pub path: PathBuf,
    pub interval_secs: u64,
    pub max_age_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_outage: bool,
}

const fn default_true() -> bool {
    true
}

pub fn validate_externals(
    externals: &[ExternalSourceConfig],
    sources: &SourcesConfig,
) -> anyhow::Result<()> {
    let mut ids = HashSet::new();
    let mut enabled_count = 0usize;
    for (idx, ext) in externals.iter().enumerate() {
        let prefix = format!("external[{idx}]");
        if ext.id.trim().is_empty()
            || ext.id.trim() != ext.id
            || ext.id.chars().count() > 64
            || ext.id.chars().any(char::is_control)
        {
            bail!("{prefix}.id must be 1-64 printable characters without surrounding whitespace");
        }
        if !ids.insert(ext.id.as_str()) {
            bail!("{prefix}.id: duplicate external source id {:?}", ext.id);
        }
        if !ext.path.is_absolute() {
            bail!("{prefix}.path must be an absolute local file path");
        }
        if ext
            .path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
        {
            bail!("{prefix}.path must not contain '..'");
        }
        for forbidden in ["/proc", "/sys", "/dev"] {
            if ext.path.starts_with(forbidden) {
                bail!("{prefix}.path must not point inside {forbidden}");
            }
        }
        if ext.interval_secs == 0 {
            bail!("{prefix}.interval_secs must be positive");
        }
        if ext.max_age_secs < ext.interval_secs {
            bail!("{prefix}.max_age_secs must be >= interval_secs");
        }
        if Duration::from_secs(ext.interval_secs)
            .checked_mul(sources.grace_intervals)
            .is_none()
        {
            bail!("{prefix}.interval_secs * sources.grace_intervals overflows");
        }
        if ext.enabled {
            enabled_count += 1;
        }
    }
    if enabled_count > sources.max_external {
        bail!(
            "enabled [[external]] count ({enabled_count}) exceeds sources.max_external ({})",
            sources.max_external
        );
    }
    Ok(())
}
