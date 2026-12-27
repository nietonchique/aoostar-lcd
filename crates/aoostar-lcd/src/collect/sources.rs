//! Metric sources as independent adapters.
//!
//! Each enabled source runs on its own worker thread (no shared stall point):
//! [`SlowSource::fetch`] runs with no locks held, and [`SlowSource::commit`]
//! writes the staged outcome into shared [`Slots`] under a short lock.

use std::collections::HashMap;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::{Duration, Instant};

use super::alerts::{self, Alert, FetchError, NO_TOKEN};
use super::cgroups::{CgroupSampler, Workload};
use super::docker::{Docker, DockerState};
use super::external::{self, ExternalData, ExternalSlot};
use super::gpu;
use super::host::{self, Hwmon};
use super::prometheus::{self, Queue};
use super::proxmox;
use super::smart::{self, SmartInfo};
use super::systemd::{self, SystemdState};
use super::volumes;
use super::zfs::{self, DatasetSampler};
use crate::config::{Config, ExternalSourceConfig, SourceId};
use crate::model::{DatasetIo, DiskKind, Gpu, Pool, Volume};

#[allow(clippy::needless_pass_by_value)] // Passed directly to `Result::map_err`.
fn describe(error: anyhow::Error) -> String {
    format!("{error:#}")
}

/// Last good value of a source plus its scheduling/freshness metadata.
pub struct Cached<T> {
    enabled: bool,
    required: bool,
    interval: Duration,
    started_at: Option<Instant>,
    value: Option<(T, Instant)>,
    error: Option<String>,
}

impl<T> Default for Cached<T> {
    fn default() -> Self {
        Self {
            enabled: false,
            required: false,
            interval: Duration::from_secs(1),
            started_at: None,
            value: None,
            error: None,
        }
    }
}

impl<T> Cached<T> {
    pub fn configure(&mut self, interval: Duration, required: bool, now: Instant) {
        self.enabled = true;
        self.required = required;
        self.interval = interval;
        self.started_at = Some(now);
    }

    pub fn record(&mut self, result: Result<T, String>) {
        self.record_at(result, Instant::now());
    }

    pub fn record_at(&mut self, result: Result<T, String>, now: Instant) {
        match result {
            Ok(value) => {
                self.value = Some((value, now));
                self.error = None;
            }
            Err(reason) => self.error = Some(reason),
        }
    }

    /// Failure that invalidates the previous value immediately.
    pub fn record_hard_failure(&mut self, reason: String) {
        self.value = None;
        self.error = Some(reason);
    }

    /// The value, unless it is older than `interval * grace_intervals`.
    pub fn fresh(&self, now: Instant, grace_intervals: u32) -> Option<&T> {
        let (value, at) = self.value.as_ref()?;
        let ttl = self.interval.saturating_mul(grace_intervals);
        (now.saturating_duration_since(*at) <= ttl).then_some(value)
    }

    /// True when an enabled required source has no fresh sample past its TTL
    /// (or failed to spawn its worker thread).
    pub fn is_unavailable(&self, now: Instant, grace_intervals: u32) -> bool {
        if !self.enabled || !self.required {
            return false;
        }
        if self.fresh(now, grace_intervals).is_some() {
            return false;
        }
        if self.error.as_deref() == Some("spawn failed") {
            return true;
        }
        if self.value.is_some() {
            return true;
        }
        let ttl = self.interval.saturating_mul(grace_intervals);
        self.started_at
            .is_some_and(|started| now.saturating_duration_since(started) > ttl)
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn check_sample(&self, id: &str) -> anyhow::Result<()> {
        if self.enabled && !self.has_value() {
            anyhow::bail!("{id}: {}", self.error().unwrap_or("snapshot timeout"));
        }
        Ok(())
    }

    pub const fn has_value(&self) -> bool {
        self.value.is_some()
    }
}

/// Shared per-source results the snapshot merge reads.
#[derive(Default)]
pub struct Slots {
    pub proxmox: proxmox::Samples,
    pub docker: Cached<DockerState>,
    pub systemd: Cached<SystemdState>,
    pub gpu: Cached<Gpu>,
    pub alerts: Cached<Vec<Alert>>,
    pub queue: Cached<Queue>,
    pub pools: Cached<Vec<Pool>>,
    pub hwmon: Cached<Hwmon>,
    pub volumes: Cached<Vec<Volume>>,
    pub datasets: Cached<Vec<DatasetIo>>,
    pub cgroups: Cached<Vec<Workload>>,
    /// Keyed by the configured by-id path.
    pub smart: HashMap<String, Cached<SmartInfo>>,
    smart_meta: Cached<()>,
    /// Keyed by `[[external]].id`.
    pub external: HashMap<String, ExternalSlot>,
}

impl Slots {
    /// Marks every enabled source (and its interval, required flag, and start
    /// timestamp) BEFORE spawning worker threads.
    pub fn prepare(config: &Config, now: Instant) -> Self {
        let mut slots = Self::default();
        for id in SourceId::ALL {
            if !config.source_enabled(id) {
                continue;
            }
            let interval = config.sources.interval(id);
            let required = config.source_required(id);
            match id {
                SourceId::Proxmox => slots.proxmox.configure(config, interval, required, now),
                SourceId::Docker => slots.docker.configure(interval, required, now),
                SourceId::Systemd => slots.systemd.configure(interval, required, now),
                SourceId::Gpu => slots.gpu.configure(interval, required, now),
                SourceId::Alerts => slots.alerts.configure(interval, required, now),
                SourceId::Pools => slots.pools.configure(interval, required, now),
                SourceId::Queue => slots.queue.configure(interval, required, now),
                SourceId::Hwmon => slots.hwmon.configure(interval, required, now),
                SourceId::Volumes => slots.volumes.configure(interval, required, now),
                SourceId::Datasets => slots.datasets.configure(interval, required, now),
                SourceId::Cgroups => slots.cgroups.configure(interval, required, now),
                SourceId::Smart => {
                    slots.smart_meta.configure(interval, required, now);
                    for disk in config.disks.iter().filter(|d| d.kind == DiskKind::Hdd) {
                        let key = disk.by_id.to_string_lossy().into_owned();
                        let mut cached = Cached::default();
                        cached.configure(interval, required, now);
                        slots.smart.insert(key, cached);
                    }
                }
            }
        }
        for ext in config.external.iter().filter(|e| e.enabled) {
            slots
                .external
                .insert(ext.id.clone(), ExternalSlot::new(ext));
        }
        slots
    }

    pub fn record_worker_error(&mut self, source_id: &str, reason: String) {
        match source_id {
            "docker" => self.docker.record(Err(reason)),
            "systemd" => self.systemd.record(Err(reason)),
            "gpu" => self.gpu.record(Err(reason)),
            "alerts" => self.alerts.record(Err(reason)),
            "pools" => self.pools.record(Err(reason)),
            "queue" => self.queue.record(Err(reason)),
            "smart" => self.smart_meta.record(Err(reason)),
            "hwmon" => self.hwmon.record(Err(reason)),
            "volumes" => self.volumes.record(Err(reason)),
            "datasets" => self.datasets.record(Err(reason)),
            "cgroups" => self.cgroups.record(Err(reason)),
            other if other.starts_with("proxmox.") => self.proxmox.record_error(other, reason),
            other => {
                if let Some(ext_id) = other.strip_prefix("external.")
                    && let Some(slot) = self.external.get_mut(ext_id)
                {
                    slot.record(Err(reason));
                }
            }
        }
    }

    pub fn docker(&self, now: Instant, grace: u32) -> Option<&DockerState> {
        self.docker.fresh(now, grace)
    }

    pub fn systemd(&self, now: Instant, grace: u32) -> Option<&SystemdState> {
        self.systemd.fresh(now, grace)
    }

    pub fn gpu(&self, now: Instant, grace: u32) -> Option<&Gpu> {
        self.gpu.fresh(now, grace)
    }

    pub fn alerts(&self, now: Instant, grace: u32) -> Option<&Vec<Alert>> {
        self.alerts.fresh(now, grace)
    }

    pub fn alerts_error(&self) -> Option<&str> {
        self.alerts.error()
    }

    pub const fn alerts_ever_fetched(&self) -> bool {
        self.alerts.has_value()
    }

    pub fn queue(&self, now: Instant, grace: u32) -> Option<&Queue> {
        self.queue.fresh(now, grace)
    }

    pub fn pools(&self, now: Instant, grace: u32) -> Option<&Vec<Pool>> {
        self.pools.fresh(now, grace)
    }

    pub fn hwmon(&self, now: Instant, grace: u32) -> Option<&Hwmon> {
        self.hwmon.fresh(now, grace)
    }

    pub fn volumes(&self, now: Instant, grace: u32) -> Option<&Vec<Volume>> {
        self.volumes.fresh(now, grace)
    }

    pub fn datasets(&self, now: Instant, grace: u32) -> Option<&Vec<DatasetIo>> {
        self.datasets.fresh(now, grace)
    }

    pub fn cgroups(&self, now: Instant, grace: u32) -> Option<&Vec<Workload>> {
        self.cgroups.fresh(now, grace)
    }

    pub fn smart(&self, key: &str, now: Instant, grace: u32) -> Option<&SmartInfo> {
        let cached = self.smart.get(key)?;
        cached.fresh(now, grace)
    }

    /// Names of enabled required non-alert built-in sources that are past TTL
    /// without a fresh sample.
    pub fn unavailable_required(&self, now: Instant, grace: u32) -> Vec<&'static str> {
        let mut out = Vec::new();
        let checks = [
            ("docker", self.docker.is_unavailable(now, grace)),
            ("systemd", self.systemd.is_unavailable(now, grace)),
            ("gpu", self.gpu.is_unavailable(now, grace)),
            ("pools", self.pools.is_unavailable(now, grace)),
            ("queue", self.queue.is_unavailable(now, grace)),
            ("smart", self.smart_meta.is_unavailable(now, grace)),
            ("hwmon", self.hwmon.is_unavailable(now, grace)),
            ("volumes", self.volumes.is_unavailable(now, grace)),
            ("datasets", self.datasets.is_unavailable(now, grace)),
            ("cgroups", self.cgroups.is_unavailable(now, grace)),
        ];
        self.proxmox.unavailable(now, grace, &mut out);
        for (name, down) in checks {
            if down {
                out.push(name);
            }
        }
        out
    }
}

/// One independent source: fetches on its own worker thread, commits into [`Slots`].
pub trait SlowSource: Send {
    /// Stable source identifier (matches `[sources.<id>]` or `external.<id>`).
    fn id(&self) -> &str;

    /// Refresh cadence.
    fn interval(&self) -> Duration;

    /// Rate-based adapters that need a second sample >= 1 s later in `collect_once`.
    fn needs_rate_second_pass(&self) -> bool {
        false
    }

    /// Fetch and stage the outcome; runs with no locks held.
    fn fetch(&mut self, config: &Config);

    /// Move the staged outcome into the shared slots; short lock only.
    fn commit(&mut self, slots: &mut Slots);
}

// ------------------------------------------------------------ generic polling

pub(super) struct PollingSource<T, F> {
    id: &'static str,
    interval: Duration,
    fetch: F,
    commit: fn(&mut Slots, Result<T, String>),
    staged: Option<Result<T, String>>,
}

impl<T, F: FnMut(&Config) -> anyhow::Result<T>> PollingSource<T, F> {
    pub(super) const fn new(
        id: &'static str,
        interval: Duration,
        fetch: F,
        commit: fn(&mut Slots, Result<T, String>),
    ) -> Self {
        Self {
            id,
            interval,
            fetch,
            commit,
            staged: None,
        }
    }
}

impl<T: Send, F: FnMut(&Config) -> anyhow::Result<T> + Send> SlowSource for PollingSource<T, F> {
    fn id(&self) -> &str {
        self.id
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn fetch(&mut self, config: &Config) {
        self.staged = Some((self.fetch)(config).map_err(describe));
    }

    fn commit(&mut self, slots: &mut Slots) {
        if let Some(result) = self.staged.take() {
            (self.commit)(slots, result);
        }
    }
}

fn fetch_pools(config: &Config) -> anyhow::Result<Vec<Pool>> {
    let Some(zfs_config) = &config.zfs else {
        return Ok(Vec::new());
    };
    let labels = disk_labels(config);
    let label =
        |path: &str| block_device_of(Path::new(path)).and_then(|disk| labels.get(&disk).cloned());
    zfs_config
        .pools
        .iter()
        .map(|pool| zfs::read_pool(pool, &label))
        .collect()
}

fn fetch_queue(config: &Config) -> anyhow::Result<Queue> {
    prometheus::fetch(&config.ci)
}

#[allow(clippy::unnecessary_wraps)] // Matches `PollingSource` fetcher signature.
fn fetch_hwmon(config: &Config) -> anyhow::Result<Hwmon> {
    Ok(host::read_hwmon(
        Path::new("/sys/class/hwmon"),
        &config.sources.hwmon,
    ))
}

fn fetch_volumes(config: &Config) -> anyhow::Result<Vec<Volume>> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo")?;
    Ok(volumes::sample(&config.volumes, &mountinfo))
}

/// Kernel block-device name (`sdb`) -> configured disk label (`H2`).
fn disk_labels(config: &Config) -> HashMap<String, String> {
    config
        .disks
        .iter()
        .filter_map(|disk| {
            let name = block_device_of(&disk.by_id)?;
            Some((name, disk.label.clone()))
        })
        .collect()
}

/// Whole-disk kernel name for a device or partition path
/// (`/dev/disk/by-partuuid/…` -> `sdb`).
fn block_device_of(path: &Path) -> Option<String> {
    let device = fs::canonicalize(path).ok()?;
    let name = device.file_name()?.to_string_lossy().into_owned();
    let sys = Path::new("/sys/class/block").join(&name);
    if sys.join("partition").exists() {
        let parent = fs::canonicalize(&sys).ok()?;
        return Some(parent.parent()?.file_name()?.to_string_lossy().into_owned());
    }
    Some(name)
}

// ----------------------------------------------------- stateful / custom ones

struct DockerSource {
    interval: Duration,
    docker: Docker,
    staged: Option<Result<DockerState, String>>,
}

impl DockerSource {
    fn new(config: &Config) -> Self {
        Self {
            interval: config.sources.interval(SourceId::Docker),
            docker: Docker::new(&config.services.docker_socket, &config.ci),
            staged: None,
        }
    }
}

impl SlowSource for DockerSource {
    fn id(&self) -> &'static str {
        "docker"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn fetch(&mut self, _config: &Config) {
        self.staged = Some(self.docker.refresh().map_err(describe));
    }

    fn commit(&mut self, slots: &mut Slots) {
        if let Some(result) = self.staged.take() {
            slots.docker.record(result);
        }
    }
}

struct AlertsSource {
    interval: Duration,
    staged: Option<Result<Vec<Alert>, FetchError>>,
}

impl AlertsSource {
    fn new(config: &Config) -> Self {
        Self {
            interval: config.sources.interval(SourceId::Alerts),
            staged: None,
        }
    }
}

impl SlowSource for AlertsSource {
    fn id(&self) -> &'static str {
        "alerts"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn fetch(&mut self, config: &Config) {
        let Some(alerts_config) = &config.alerts else {
            return;
        };
        self.staged = Some(alerts::fetch(alerts_config));
    }

    fn commit(&mut self, slots: &mut Slots) {
        let Some(result) = self.staged.take() else {
            return;
        };
        match result {
            Ok(list) => slots.alerts.record(Ok(list)),
            Err(FetchError::NoToken) => {
                slots.alerts.record_hard_failure(NO_TOKEN.to_owned());
            }
            Err(error @ FetchError::Failed(_)) => slots.alerts.record(Err(error.reason())),
        }
    }
}

struct SmartSource {
    interval: Duration,
    staged: Vec<(String, Result<SmartInfo, String>)>,
}

impl SmartSource {
    fn new(config: &Config) -> Self {
        Self {
            interval: config.sources.interval(SourceId::Smart),
            staged: Vec::new(),
        }
    }
}

impl SlowSource for SmartSource {
    fn id(&self) -> &'static str {
        "smart"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn fetch(&mut self, config: &Config) {
        self.staged = config
            .disks
            .iter()
            .filter(|disk| disk.kind == DiskKind::Hdd)
            .map(|disk| {
                (
                    disk.by_id.to_string_lossy().into_owned(),
                    smart::read(&disk.by_id).map_err(describe),
                )
            })
            .collect();
    }

    fn commit(&mut self, slots: &mut Slots) {
        let mut any_ok = false;
        let mut last_err = None;
        for (key, result) in self.staged.drain(..) {
            match &result {
                Ok(_) => any_ok = true,
                Err(err) => last_err = Some(err.clone()),
            }
            slots.smart.entry(key).or_default().record(result);
        }
        if any_ok {
            slots.smart_meta.record(Ok(()));
        } else if let Some(err) = last_err {
            slots.smart_meta.record(Err(err));
        }
    }
}

struct DatasetsSource {
    interval: Duration,
    sampler: DatasetSampler,
    staged: Option<Vec<DatasetIo>>,
}

impl DatasetsSource {
    fn new(config: &Config) -> Self {
        Self {
            interval: config.sources.interval(SourceId::Datasets),
            sampler: DatasetSampler::default(),
            staged: None,
        }
    }
}

impl SlowSource for DatasetsSource {
    fn id(&self) -> &'static str {
        "datasets"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn needs_rate_second_pass(&self) -> bool {
        true
    }

    fn fetch(&mut self, config: &Config) {
        let pools = config.zfs.as_ref().map_or(&[][..], |z| z.pools.as_slice());
        self.staged = Some(self.sampler.sample(pools, Instant::now()));
    }

    fn commit(&mut self, slots: &mut Slots) {
        if let Some(datasets) = self.staged.take() {
            slots.datasets.record(Ok(datasets));
        }
    }
}

struct CgroupsSource {
    interval: Duration,
    cpus: usize,
    sampler: CgroupSampler,
    staged: Option<Vec<Workload>>,
}

impl CgroupsSource {
    fn new(config: &Config) -> Self {
        let cpus = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        Self {
            interval: config.sources.interval(SourceId::Cgroups),
            cpus,
            sampler: CgroupSampler::new(),
            staged: None,
        }
    }
}

impl SlowSource for CgroupsSource {
    fn id(&self) -> &'static str {
        "cgroups"
    }

    fn interval(&self) -> Duration {
        self.interval
    }

    fn needs_rate_second_pass(&self) -> bool {
        true
    }

    fn fetch(&mut self, _config: &Config) {
        self.sampler.refresh(self.cpus, Instant::now());
        self.staged = Some(self.sampler.latest().to_vec());
    }

    fn commit(&mut self, slots: &mut Slots) {
        if let Some(workloads) = self.staged.take() {
            slots.cgroups.record(Ok(workloads));
        }
    }
}

struct ExternalSource {
    id: String,
    ext: ExternalSourceConfig,
    staged: Option<Result<ExternalData, String>>,
}

impl ExternalSource {
    fn new(ext: ExternalSourceConfig) -> Self {
        let id = format!("external.{}", ext.id);
        Self {
            id,
            ext,
            staged: None,
        }
    }
}

impl SlowSource for ExternalSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(self.ext.interval_secs)
    }

    fn fetch(&mut self, _config: &Config) {
        self.staged = Some(external::read_file(&self.ext, crate::unix_now()));
    }

    fn commit(&mut self, slots: &mut Slots) {
        if let Some(result) = self.staged.take() {
            slots
                .external
                .entry(self.ext.id.clone())
                .or_insert_with(|| ExternalSlot::new(&self.ext))
                .record(result);
        }
    }
}

// ----------------------------------------------------------------- registry

/// Construct only adapters enabled by this profile. Each owns its poll state.
pub fn enabled_sources(config: &Config) -> Vec<Box<dyn SlowSource>> {
    let mut out: Vec<Box<dyn SlowSource>> = Vec::new();
    if config.source_enabled(SourceId::Proxmox) {
        proxmox::register(config, &mut out);
    }
    if config.source_enabled(SourceId::Docker) {
        out.push(Box::new(DockerSource::new(config)));
    }
    if config.source_enabled(SourceId::Systemd) {
        out.push(Box::new(PollingSource::new(
            "systemd",
            config.sources.interval(SourceId::Systemd),
            |c| systemd::read(&c.services, None),
            |s, r| s.systemd.record(r),
        )));
    }
    if config.source_enabled(SourceId::Gpu) {
        out.push(Box::new(PollingSource::new(
            "gpu",
            config.sources.interval(SourceId::Gpu),
            gpu::read,
            |s, r| s.gpu.record(r),
        )));
    }
    if config.source_enabled(SourceId::Alerts) {
        out.push(Box::new(AlertsSource::new(config)));
    }
    if config.source_enabled(SourceId::Pools) {
        out.push(Box::new(PollingSource::new(
            "pools",
            config.sources.interval(SourceId::Pools),
            fetch_pools,
            |s, r| s.pools.record(r),
        )));
    }
    if config.source_enabled(SourceId::Queue) {
        out.push(Box::new(PollingSource::new(
            "queue",
            config.sources.interval(SourceId::Queue),
            fetch_queue,
            |s, r| s.queue.record(r),
        )));
    }
    if config.source_enabled(SourceId::Smart) {
        out.push(Box::new(SmartSource::new(config)));
    }
    if config.source_enabled(SourceId::Hwmon) {
        out.push(Box::new(PollingSource::new(
            "hwmon",
            config.sources.interval(SourceId::Hwmon),
            fetch_hwmon,
            |s, r| s.hwmon.record(r),
        )));
    }
    if config.source_enabled(SourceId::Volumes) {
        out.push(Box::new(PollingSource::new(
            "volumes",
            config.sources.interval(SourceId::Volumes),
            fetch_volumes,
            |s, r| s.volumes.record(r),
        )));
    }
    if config.source_enabled(SourceId::Datasets) {
        out.push(Box::new(DatasetsSource::new(config)));
    }
    if config.source_enabled(SourceId::Cgroups) {
        out.push(Box::new(CgroupsSource::new(config)));
    }

    for ext in config.external.iter().filter(|e| e.enabled) {
        out.push(Box::new(ExternalSource::new(ext.clone())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        Config::parse(text).unwrap()
    }

    #[test]
    fn custom_intervals_and_enables_apply_per_source() {
        let cfg = config(
            "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
             [sources.systemd]\ninterval_secs = 12\n\
             [sources.docker]\nenabled = false\n\
             [sources.gpu]\nenabled = false\n\
             [sources.cgroups]\ninterval_secs = 7\n",
        );
        let adapters = enabled_sources(&cfg);
        let map: HashMap<&str, Duration> =
            adapters.iter().map(|a| (a.id(), a.interval())).collect();
        assert!(!map.contains_key("docker"));
        assert!(!map.contains_key("gpu"));
        assert_eq!(map.get("systemd"), Some(&Duration::from_secs(12)));
        assert_eq!(map.get("cgroups"), Some(&Duration::from_secs(7)));
        assert_eq!(map.get("hwmon"), Some(&Duration::from_secs(1)));
    }

    #[test]
    fn configured_sources_are_enabled() {
        let full = config(
            "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
             [alerts]\ngrafana_url = \"http://grafana\"\n\
             token_file = \"/etc/aoostar-lcd/grafana.token\"\noutage_families = []\n\
             [[disk]]\nlabel = \"H1\"\nkind = \"hdd\"\nby_id = \"/dev/disk/by-id/ata-x\"\n\
             [[volume]]\nlabel = \"ROOT\"\npath = \"/\"\n\
             [zfs]\npools = [\"tank\"]\n\
             [ci]\nprometheus_url = \"http://prom\"\nqueue_query = \"sum(queued)\"\n",
        );
        let adapters = enabled_sources(&full);
        let ids: Vec<&str> = adapters.iter().map(|a| a.id()).collect();
        for expected in [
            "docker", "systemd", "gpu", "alerts", "pools", "queue", "smart", "hwmon", "volumes",
            "datasets", "cgroups",
        ] {
            assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
        }
    }

    #[test]
    fn cached_values_age_out_after_configured_intervals() {
        let now = Instant::now();
        let mut cached: Cached<u32> = Cached::default();
        cached.configure(Duration::from_secs(10), true, now);
        cached.record_at(Ok(7), now);
        assert_eq!(cached.fresh(now, 3), Some(&7));
        assert!(!cached.is_unavailable(now + Duration::from_secs(30), 3));
        assert_eq!(cached.fresh(now + Duration::from_secs(31), 3), None);
        assert!(cached.is_unavailable(now + Duration::from_secs(31), 3));

        // Custom grace_intervals = 2 expires at 21s.
        assert_eq!(cached.fresh(now + Duration::from_secs(21), 2), None);
        assert!(cached.is_unavailable(now + Duration::from_secs(21), 2));

        cached.record_hard_failure("gone".to_owned());
        assert_eq!(cached.fresh(now, 3), None);
        assert_eq!(cached.error(), Some("gone"));
        assert!(!cached.has_value());
    }
}
