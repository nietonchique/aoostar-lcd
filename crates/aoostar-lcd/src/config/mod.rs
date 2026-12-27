//! Runtime configuration (`/etc/aoostar-lcd.toml`).

pub mod display;
pub mod policy;
pub mod proxmox;
pub mod sources;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::model::DiskKind;

pub use display::DisplayConfig;
pub use policy::{
    AlarmFlash, AlarmsConfig, AlertLabels, AlertsConfig, CiConfig, CiProvider, FailedUnitsMode,
    GiteaConfig, ServicesConfig, TemplateScope, WoodpeckerConfig,
};
pub use sources::{ExternalSourceConfig, HwmonConfig, SourceId, SourcesConfig};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub display: DisplayConfig,
    #[serde(default)]
    pub thresholds: Thresholds,
    /// Physical disks; by-id is the only accepted identity.
    #[serde(default, rename = "disk")]
    pub disks: Vec<DiskConfig>,
    /// Filesystems whose free space is shown.
    #[serde(default, rename = "volume")]
    pub volumes: Vec<VolumeConfig>,
    #[serde(default)]
    pub zfs: Option<ZfsConfig>,
    #[serde(default)]
    pub services: ServicesConfig,
    #[serde(default)]
    pub alerts: Option<AlertsConfig>,
    #[serde(default)]
    pub alarms: AlarmsConfig,
    #[serde(default)]
    pub ci: CiConfig,
    pub proxmox: Option<proxmox::ProxmoxConfig>,
    #[serde(default)]
    pub sources: SourcesConfig,
    /// Optional local JSON files providing extra metrics and alerts.
    #[serde(default, rename = "external")]
    pub external: Vec<ExternalSourceConfig>,
}

/// `[warn, critical]` boundaries. Values at or above a boundary take its colour.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Level(pub f32, pub f32);

impl Level {
    pub const fn classify(self, value: f32) -> Tone {
        if value >= self.1 {
            Tone::Critical
        } else if value >= self.0 {
            Tone::Warning
        } else {
            Tone::Normal
        }
    }

    pub const fn classify_opt(self, value: Option<f32>) -> Tone {
        match value {
            Some(value) => self.classify(value),
            None => Tone::Normal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Normal,
    Warning,
    Critical,
}

impl Tone {
    /// Activity is never "critical" in the status bar; it is a hint.
    pub const fn max_warning(self) -> Self {
        match self {
            Self::Critical => Self::Warning,
            tone => tone,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    pub cpu_temp_c: Level,
    pub gpu_temp_c: Level,
    pub nvme_temp_c: Level,
    pub hdd_temp_c: Level,
    pub ram_temp_c: Level,
    /// Used-memory percentage.
    pub memory_used_percent: Level,
    /// Used-space percentage of volumes and the pool.
    pub space_used_percent: Level,
    /// HDD busy percentage: above the first value the HDD page joins the rotation.
    pub hdd_busy_percent: Level,
    /// Pipeline age in minutes.
    pub ci_minutes: Level,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            cpu_temp_c: Level(88.0, 95.0),
            gpu_temp_c: Level(80.0, 88.0),
            nvme_temp_c: Level(65.0, 75.0),
            hdd_temp_c: Level(45.0, 50.0),
            ram_temp_c: Level(70.0, 80.0),
            memory_used_percent: Level(85.0, 95.0),
            space_used_percent: Level(85.0, 95.0),
            hdd_busy_percent: Level(10.0, 80.0),
            ci_minutes: Level(15.0, 45.0),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskConfig {
    /// Short label shown on screen, e.g. `H1`.
    pub label: String,
    pub kind: DiskKind,
    pub by_id: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeConfig {
    pub label: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZfsConfig {
    /// Pools to watch; the first one is primary (its dataset names are shown
    /// without the pool prefix).
    pub pools: Vec<String>,
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("parsing {}", path.display()))
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Non-fatal configuration notices printed by `check` and `run`.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.ci.prometheus_url.is_some()
            && !self.ci.has_queue_query()
            && self.sources.queue.enabled != Some(false)
        {
            warnings.push(
                "ci.prometheus_url is set without ci.queue_query; Prometheus queue polling is skipped until ci.queue_query is configured".to_owned(),
            );
        }
        warnings
    }

    pub fn source_enabled(&self, id: SourceId) -> bool {
        self.sources.is_enabled(id, self)
    }

    pub fn source_required(&self, id: SourceId) -> bool {
        self.sources.is_required(id, self)
    }

    fn validate(&self) -> anyhow::Result<()> {
        self.display.validate()?;
        self.services.validate()?;
        if let Some(alerts) = &self.alerts {
            alerts.validate()?;
        }
        self.ci.validate()?;
        if let Some(api) = &self.proxmox {
            api.validate(self.sources.grace_intervals)?;
        }
        if self.zfs.as_ref().is_some_and(|zfs| zfs.pools.is_empty()) {
            bail!("zfs.pools must name at least one pool");
        }
        let mut labels = HashSet::new();
        for disk in &self.disks {
            if !disk.by_id.starts_with("/dev/disk/by-id/") {
                bail!("disk {} must use a /dev/disk/by-id path", disk.label);
            }
            if disk.label.is_empty() || disk.label.chars().count() > 4 {
                bail!("disk label {:?} must be 1-4 characters", disk.label);
            }
            if !labels.insert(disk.label.as_str()) {
                bail!("duplicate disk label {}", disk.label);
            }
        }
        let mut volume_labels = HashSet::new();
        for volume in &self.volumes {
            if volume.label.is_empty() || volume.label.chars().count() > 5 {
                bail!("volume label {:?} must be 1-5 characters", volume.label);
            }
            if !volume_labels.insert(volume.label.as_str()) {
                bail!("duplicate volume label {}", volume.label);
            }
        }
        for (name, level) in [
            ("cpu_temp_c", self.thresholds.cpu_temp_c),
            ("gpu_temp_c", self.thresholds.gpu_temp_c),
            ("nvme_temp_c", self.thresholds.nvme_temp_c),
            ("hdd_temp_c", self.thresholds.hdd_temp_c),
            ("ram_temp_c", self.thresholds.ram_temp_c),
            ("memory_used_percent", self.thresholds.memory_used_percent),
            ("space_used_percent", self.thresholds.space_used_percent),
            ("hdd_busy_percent", self.thresholds.hdd_busy_percent),
            ("ci_minutes", self.thresholds.ci_minutes),
        ] {
            if !level.0.is_finite() || !level.1.is_finite() {
                bail!("thresholds.{name}: values must be finite");
            }
            if level.0 > level.1 {
                bail!("thresholds.{name}: warning must not exceed critical");
            }
        }
        self.sources.validate(self)?;
        sources::validate_externals(&self.external, &self.sources)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_config_is_valid() {
        let text = include_str!("../../../../config.example.toml");
        let config = Config::parse(text).unwrap();
        assert_eq!(config.display.language, "en");
        assert!(!config.source_enabled(SourceId::Docker));
        assert!(!config.source_enabled(SourceId::Gpu));
        assert_eq!(config.services.units, Vec::<String>::new());
        assert_eq!(config.services.templates, Vec::<String>::new());
    }

    #[test]
    fn rejects_kernel_names_instead_of_by_id() {
        let error = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[[disk]]\nlabel = \"H1\"\nkind = \"hdd\"\nby_id = \"/dev/sda\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("by-id"));
    }

    #[test]
    fn level_boundaries_are_inclusive() {
        let level = Level(80.0, 90.0);
        assert_eq!(level.classify(79.9), Tone::Normal);
        assert_eq!(level.classify(80.0), Tone::Warning);
        assert_eq!(level.classify(90.0), Tone::Critical);
        assert_eq!(level.classify_opt(None), Tone::Normal);
        assert_eq!(Tone::Critical.max_warning(), Tone::Warning);
        assert_eq!(Tone::Normal.max_warning(), Tone::Normal);
    }

    #[test]
    fn rejects_duplicate_volume_labels_and_nan_thresholds() {
        let dup = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n\
             [[volume]]\nlabel = \"ROOT\"\npath = \"/\"\n\
             [[volume]]\nlabel = \"ROOT\"\npath = \"/var\"\n",
        )
        .unwrap_err();
        assert!(dup.to_string().contains("duplicate volume label"));

        let nan = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[thresholds]\ncpu_temp_c = [nan, 90]\n",
        )
        .unwrap_err();
        assert!(nan.to_string().contains("finite"));
    }

    #[test]
    fn validates_sources_pages_and_externals() {
        // Unknown source key fails.
        let err = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[sources.bogus]\nenabled = true\n",
        )
        .unwrap_err();
        assert!(err.to_string().contains("bogus"));

        // Zero interval fails.
        let err = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[sources.systemd]\ninterval_secs = 0\n",
        )
        .unwrap_err();
        assert!(err.to_string().contains("interval_secs"));

        // Enabling alerts without [alerts] fails.
        let err = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[sources.alerts]\nenabled = true\n",
        )
        .unwrap_err();
        assert!(err.to_string().contains("[alerts]"));

        // Enabling queue without queue_query fails, while legacy prometheus_url alone warns.
        let err = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[ci]\nprometheus_url = \"http://prom\"\n[sources.queue]\nenabled = true\n",
        )
        .unwrap_err();
        assert!(err.to_string().contains("ci.queue_query"));

        let legacy = Config::parse(
            "[display]\ndevice = \"/dev/ttyACM0\"\n[ci]\nprometheus_url = \"http://prom\"\n",
        )
        .unwrap();
        assert!(!legacy.source_enabled(SourceId::Queue));
        assert_eq!(legacy.warnings().len(), 1);

        // Display pages: reject unknown, takeover, duplicate, no permanent page.
        assert!(
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\npages = [\"alarm\", \"home\"]\n")
                .is_err()
        );
        assert!(
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\npages = [\"ci\", \"problems\"]\n")
                .is_err()
        );
        assert!(
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\npages = [\"home\", \"home\"]\n")
                .is_err()
        );
        assert!(
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\npages = [\"home\", \"bogus\"]\n")
                .is_err()
        );

        // External rejects /proc, relative, .., max_age < interval.
        assert!(
            Config::parse(
                "[display]\ndevice = \"/dev/ttyACM0\"\n[[external]]\nid = \"a\"\npath = \"/proc/uptime\"\ninterval_secs = 5\nmax_age_secs = 15\n"
            )
            .is_err()
        );
        assert!(
            Config::parse(
                "[display]\ndevice = \"/dev/ttyACM0\"\n[[external]]\nid = \"a\"\npath = \"/tmp/../etc/x.json\"\ninterval_secs = 5\nmax_age_secs = 15\n"
            )
            .is_err()
        );
        assert!(
            Config::parse(
                "[display]\ndevice = \"/dev/ttyACM0\"\n[[external]]\nid = \"a\"\npath = \"/tmp/x.json\"\ninterval_secs = 10\nmax_age_secs = 5\n"
            )
            .is_err()
        );

        // Template without trailing @ rejected.
        assert!(
            Config::parse(
                "[display]\ndevice = \"/dev/ttyACM0\"\n[services]\ntemplates = [\"stack\"]\n"
            )
            .is_err()
        );
    }
}
