//! Connection and reporting policy shared by VE and Backup Server.
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::ensure;
use serde::Deserialize;
use ureq::http::Uri;

use crate::model::proxmox::Kind;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxmoxConfig {
    pub kind: Kind,
    pub node: String,
    pub url: String,
    pub token_file: PathBuf,
    pub ca_file: Option<PathBuf>,
    #[serde(default)]
    pub scope: Scope,
    #[serde(default)]
    pub show_stopped: bool,
    #[serde(default)]
    pub show_templates: bool,
    #[serde(default)]
    pub cluster: ClusterMode,
    #[serde(default = "default_tasks_interval")]
    pub tasks_interval_secs: u64,
    #[serde(default = "default_cluster_interval")]
    pub cluster_interval_secs: u64,
    #[serde(default)]
    pub guests: Guests,
    #[serde(default)]
    pub storage: StoragePolicy,
    #[serde(default)]
    pub backups: Backups,
}

const fn default_tasks_interval() -> u64 {
    10
}
const fn default_cluster_interval() -> u64 {
    15
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Local,
    Cluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClusterMode {
    #[default]
    Auto,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Cpu,
    Memory,
    Id,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Guests {
    pub sort: Sort,
    pub required: Vec<u32>,
    pub ignore: Vec<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StoragePolicy {
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backups {
    pub enabled: bool,
    pub max_age_hours: Option<u32>,
}

impl Default for Backups {
    fn default() -> Self {
        Self {
            enabled: true,
            max_age_hours: None,
        }
    }
}

impl ProxmoxConfig {
    pub fn monitors_cluster(&self) -> bool {
        self.kind == Kind::Pve && self.cluster == ClusterMode::Auto
    }

    pub fn validate(&self, grace: u32) -> anyhow::Result<()> {
        let origin = self.url.parse::<Uri>().ok();
        ensure!(
            origin.as_ref().is_some_and(|url| {
                url.scheme_str() == Some("https")
                    && url.host().is_some_and(|s| !s.is_empty())
                    && url.authority().is_some_and(|a| {
                        !a.as_str().contains('@')
                            && (a.as_str() == a.host() || a.port_u16().is_some_and(|p| p > 0))
                    })
                    && url.path() == "/"
                    && url.query().is_none()
            }) && !self.url.contains('#'),
            "proxmox.url must be an HTTPS origin without credentials or path"
        );
        ensure!(
            self.node.starts_with(|c: char| c.is_ascii_alphanumeric())
                && self
                    .node
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')),
            "proxmox.node must be a node name"
        );
        ensure!(
            self.token_file.is_absolute(),
            "proxmox.token_file must be absolute"
        );
        ensure!(
            self.ca_file.as_ref().is_none_or(|p| p.is_absolute()),
            "proxmox.ca_file must be absolute"
        );
        for (field, secs) in [
            ("tasks_interval_secs", self.tasks_interval_secs),
            ("cluster_interval_secs", self.cluster_interval_secs),
        ] {
            ensure!(
                secs > 0 && Duration::from_secs(secs).checked_mul(grace).is_some(),
                "invalid proxmox.{field}"
            );
        }
        if self.kind == Kind::Pbs {
            ensure!(
                self.scope == Scope::Local
                    && !self.show_templates
                    && !self.show_stopped
                    && self.guests == Guests::default(),
                "proxmox guest and cluster scope options require PVE"
            );
        }
        let mut ids = HashSet::new();
        ensure!(
            self.guests
                .required
                .iter()
                .chain(&self.guests.ignore)
                .all(|&id| id > 0 && ids.insert(id)),
            "proxmox.guests.required and ignore must contain distinct positive IDs"
        );
        let mut names = HashSet::new();
        ensure!(
            self.storage
                .required
                .iter()
                .all(|name| !name.trim().is_empty()
                    && !name.chars().any(char::is_control)
                    && names.insert(name)),
            "proxmox.storage.required must contain distinct storage names"
        );
        ensure!(
            self.backups
                .max_age_hours
                .is_none_or(|hours| self.backups.enabled && hours > 0),
            "proxmox.backups.max_age_hours requires enabled backups and a positive age"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{Config, SourceId};

    const PROFILE: &str = r#"[display]
device = "/dev/ttyS0"
[proxmox]
kind = "pve"
node = "pve01"
url = "https://pve.example:8006"
token_file = "/run/token"
"#;

    #[test]
    fn only_enabled_profiles_activate_polling() {
        let cfg = Config::parse(PROFILE).unwrap();
        assert!(cfg.source_required(SourceId::Proxmox));
        assert!(cfg.source_enabled(SourceId::Proxmox));
        let off = Config::parse(&format!("{PROFILE}[sources.proxmox]\nenabled=false")).unwrap();
        assert!(!off.source_enabled(SourceId::Proxmox));
        assert!(
            Config::parse("[display]\ndevice='/dev/ttyS0'\n[sources.proxmox]\nenabled=true")
                .is_err()
        );
    }

    #[test]
    fn reject_unsafe_origin_or_conflicting_policy() {
        for bad in [
            "http://node",
            "https://user@node",
            "https://node:99999",
            "https://node:abc",
            "https://node:0",
            "https://node/path",
            "https://node?a=b",
            "https://node#fragment",
        ] {
            assert!(
                Config::parse(&PROFILE.replace("https://pve.example:8006", bad)).is_err(),
                "{bad}"
            );
        }
        for extra in [
            "tasks_interval_secs=0",
            "guests.required=[123]\nguests.ignore=[123]",
            "backups.max_age_hours=0",
            "storage.required=['','pool']",
        ] {
            assert!(Config::parse(&format!("{PROFILE}{extra}")).is_err());
        }
        assert!(Config::parse(&PROFILE.replace("pve01", "../nodes")).is_err());
    }
}
