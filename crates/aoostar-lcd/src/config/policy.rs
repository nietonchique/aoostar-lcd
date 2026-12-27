//! Service monitoring, alerts, alarm takeover, and CI configuration.

use std::path::PathBuf;

use anyhow::{Context, bail};
use serde::Deserialize;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TemplateScope {
    /// Monitor active instances plus enabled/enabled-runtime template instances.
    #[default]
    Enabled,
    /// Monitor every loaded template instance (legacy behaviour).
    Loaded,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailedUnitsMode {
    /// Query `systemctl list-units --state=failed` in addition to explicit units.
    #[default]
    All,
    /// Do not query the implicit failed-units list.
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServicesConfig {
    /// Template unit prefixes (must end with `@`), e.g. `my-compose@`.
    pub templates: Vec<String>,
    /// How template instances are discovered (`enabled` or `loaded`).
    pub template_scope: TemplateScope,
    /// Whether to also collect the implicit `systemctl --state=failed` list.
    pub failed_units: FailedUnitsMode,
    /// Individual units that must be active.
    pub units: Vec<String>,
    /// `<dir>/<name>` or `<dir>/ALL` marks a stopped unit as intentional.
    pub maintenance_dir: PathBuf,
    pub docker_socket: PathBuf,
    /// Boot window: the startup page replaces the rotation until every
    /// watched service is active or this many seconds have passed since boot.
    #[serde(default = "default_startup_window_secs")]
    pub startup_window_secs: u64,
}

const fn default_startup_window_secs() -> u64 {
    600
}

impl Default for ServicesConfig {
    fn default() -> Self {
        Self {
            templates: Vec::new(),
            template_scope: TemplateScope::Enabled,
            failed_units: FailedUnitsMode::All,
            units: Vec::new(),
            maintenance_dir: PathBuf::from("/run/homelab/maintenance"),
            docker_socket: PathBuf::from("/run/docker.sock"),
            startup_window_secs: default_startup_window_secs(),
        }
    }
}

impl ServicesConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        for template in &self.templates {
            if template.len() <= 1 || !template.ends_with('@') {
                bail!("services.templates: {template:?} must be a template prefix ending with '@'");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AlertLabels {
    pub service: String,
    pub node: String,
    pub alert_family: String,
    pub severity: String,
}

impl Default for AlertLabels {
    fn default() -> Self {
        Self {
            service: "service".to_owned(),
            node: "node".to_owned(),
            alert_family: "alert_family".to_owned(),
            severity: "severity".to_owned(),
        }
    }
}

impl AlertLabels {
    pub fn validate(&self) -> anyhow::Result<()> {
        for (field, value) in [
            ("alerts.labels.service", self.service.as_str()),
            ("alerts.labels.node", self.node.as_str()),
            ("alerts.labels.alert_family", self.alert_family.as_str()),
            ("alerts.labels.severity", self.severity.as_str()),
        ] {
            if value.trim().is_empty() {
                bail!("{field} must not be empty");
            }
        }
        Ok(())
    }
}

fn default_critical_values() -> Vec<String> {
    vec!["critical".to_owned()]
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertsConfig {
    /// Grafana base URL reachable from the host, e.g. `https://grafana.example`.
    pub grafana_url: String,
    /// Host header Grafana expects (it redirects other hosts to its root URL).
    #[serde(default)]
    pub grafana_host: Option<String>,
    /// Root-only file with a Viewer service-account token.
    pub token_file: PathBuf,
    /// `alert_family` labels that mean "something is unavailable".
    #[serde(default)]
    pub outage_families: Vec<String>,
    /// Alerts whose `node` label differs are prefixed with their node name.
    #[serde(default)]
    pub local_node: Option<String>,
    /// Optional prefix stripped from foreign node names before display.
    #[serde(default)]
    pub node_prefix: Option<String>,
    /// Label names extracted from Alertmanager v2 JSON.
    #[serde(default)]
    pub labels: AlertLabels,
    /// Label values of `severity` treated as critical.
    #[serde(default = "default_critical_values")]
    pub critical_values: Vec<String>,
}

impl AlertsConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.grafana_url.trim().is_empty() {
            bail!("alerts.grafana_url must not be empty");
        }
        if let Some(prefix) = &self.node_prefix
            && prefix.is_empty()
        {
            bail!("alerts.node_prefix must not be empty when set");
        }
        self.labels.validate()?;
        for val in &self.critical_values {
            if val.trim().is_empty() {
                bail!("alerts.critical_values must not contain empty strings");
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlarmFlash {
    /// Invert full screen background/foreground every frame.
    Full,
    /// Keep dark background and blink only the headline between text and red.
    #[default]
    Title,
    /// Static dark background and red headline; no blinking.
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AlarmsConfig {
    /// Allow critical service outages to trigger the full-screen alarm.
    pub services: bool,
    /// Allow a missing configured disk to trigger the full-screen alarm.
    pub missing_disk: bool,
    /// Allow a SMART failure to trigger the full-screen alarm.
    pub smart_failed: bool,
    /// Allow a non-ONLINE ZFS pool or bad leaf vdev to trigger the full-screen alarm.
    pub pool_unhealthy: bool,
    /// Allow non-zero ZFS pool errors on an ONLINE pool to trigger the full-screen alarm.
    pub pool_errors: bool,
    /// Visual blinking style of the full-screen alarm.
    pub flash: AlarmFlash,
}

impl Default for AlarmsConfig {
    fn default() -> Self {
        Self {
            services: true,
            missing_disk: true,
            smart_failed: true,
            pool_unhealthy: true,
            pool_errors: true,
            flash: AlarmFlash::Title,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CiProvider {
    Woodpecker,
    Gitea,
}

fn default_ci_providers() -> Vec<CiProvider> {
    vec![CiProvider::Woodpecker]
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WoodpeckerConfig {
    pub id_label: String,
    pub step_label: String,
}

impl Default for WoodpeckerConfig {
    fn default() -> Self {
        Self {
            id_label: "wp_uuid".to_owned(),
            step_label: "wp_step".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GiteaConfig {
    /// Optional regex with named capture groups `task`, `workflow`, `job`.
    pub name_pattern: Option<String>,
    pub id_label: Option<String>,
    pub repo_label: Option<String>,
    pub step_label: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CiConfig {
    /// Prometheus base URL for CI queue metrics; omitted = queue unknown.
    pub prometheus_url: Option<String>,
    /// `PromQL` expression returning queued task count (required for queue polling).
    pub queue_query: Option<String>,
    /// Optional `PromQL` expression returning oldest queued task age in seconds.
    pub oldest_query: Option<String>,
    /// Enabled Docker CI container classifiers, tried in order.
    #[serde(default = "default_ci_providers")]
    pub providers: Vec<CiProvider>,
    pub woodpecker: WoodpeckerConfig,
    pub gitea: GiteaConfig,
}

impl Default for CiConfig {
    fn default() -> Self {
        Self {
            prometheus_url: None,
            queue_query: None,
            oldest_query: None,
            providers: default_ci_providers(),
            woodpecker: WoodpeckerConfig::default(),
            gitea: GiteaConfig::default(),
        }
    }
}

impl CiConfig {
    pub fn has_queue_query(&self) -> bool {
        self.queue_query
            .as_deref()
            .is_some_and(|q| !q.trim().is_empty())
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(url) = &self.prometheus_url
            && url.trim().is_empty()
        {
            bail!("ci.prometheus_url must not be empty when set");
        }
        if let Some(q) = &self.queue_query
            && q.trim().is_empty()
        {
            bail!("ci.queue_query must not be empty when set");
        }
        if let Some(q) = &self.oldest_query
            && q.trim().is_empty()
        {
            bail!("ci.oldest_query must not be empty when set");
        }
        if self.woodpecker.id_label.trim().is_empty() {
            bail!("ci.woodpecker.id_label must not be empty");
        }
        if self.woodpecker.step_label.trim().is_empty() {
            bail!("ci.woodpecker.step_label must not be empty");
        }
        for (field, value) in [
            ("ci.gitea.id_label", &self.gitea.id_label),
            ("ci.gitea.repo_label", &self.gitea.repo_label),
            ("ci.gitea.step_label", &self.gitea.step_label),
        ] {
            if let Some(v) = value
                && v.trim().is_empty()
            {
                bail!("{field} must not be empty when set");
            }
        }
        if let Some(pattern) = &self.gitea.name_pattern {
            if pattern.trim().is_empty() {
                bail!("ci.gitea.name_pattern must not be empty when set");
            }
            regex::Regex::new(pattern).with_context(|| "ci.gitea.name_pattern is invalid regex")?;
        }
        Ok(())
    }
}
