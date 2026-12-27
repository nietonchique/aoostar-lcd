//! Read-only collectors.
//!
//! * Minimal `/proc` counters (CPU, loadavg, uptime, memory, diskstats) are
//!   sampled on the caller's thread inside [`Collector::snapshot`].
//! * Every other enabled source runs on its own dedicated worker thread with
//!   no shared stall point, committing into shared [`Slots`] under a short
//!   lock. A failing required source keeps its last good value for
//!   `sources.grace_intervals` intervals and then surfaces `source unavailable`.

mod alerts;
mod cgroups;
mod disks;
mod external;
mod fast;
mod file;
mod gpu;
mod health;
mod host;
mod proc;
mod prometheus;
mod proxmox;
mod smart;
mod sources;
mod volumes;
mod zfs;

// Crate-visible: the shutdown page reuses these collectors directly.
pub mod docker;
pub mod systemd;

use std::borrow::Cow;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{Config, SourceId};
use crate::model::{
    Ci, DiskKind, ExternalMetric, Host, Problem, ProblemClass, ServiceStatus, Severity, Snapshot,
};

use alerts::NO_TOKEN;
use fast::{Fast, Sample};
use health::{AlertsInput, Inputs};
use sources::{Slots, SlowSource, enabled_sources};

const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
const HTTP_BODY_LIMIT: u64 = 10 * 1024 * 1024;

fn build_agent(tls: ureq::tls::TlsConfig) -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(true)
        .build()
        .new_agent()
}

static HTTP_AGENT: LazyLock<ureq::Agent> =
    LazyLock::new(|| build_agent(ureq::tls::TlsConfig::default()));

fn http_agent() -> &'static ureq::Agent {
    &HTTP_AGENT
}

fn read_http_body(response: ureq::http::Response<ureq::Body>) -> Result<String, ureq::Error> {
    response
        .into_body()
        .into_with_config()
        .limit(HTTP_BODY_LIMIT)
        .read_to_string()
}

/// Returns a short, redacted description of an HTTP error safe for logs and
/// the display (no URLs, headers, tokens, or raw response fragments).
fn describe_http_error(error: &ureq::Error) -> Cow<'static, str> {
    match error {
        ureq::Error::StatusCode(code) => Cow::Owned(format!("HTTP {code}")),
        ureq::Error::Timeout(_) => Cow::Borrowed("timeout"),
        ureq::Error::HostNotFound => Cow::Borrowed("dns failed"),
        ureq::Error::ConnectionFailed => Cow::Borrowed("connection failed"),
        ureq::Error::Io(io_err) => Cow::Owned(io_err.kind().to_string()),
        ureq::Error::Tls(_) | ureq::Error::Pem(_) | ureq::Error::Rustls(_) => {
            Cow::Borrowed("tls error")
        }
        ureq::Error::Protocol(_) => Cow::Borrowed("protocol error"),
        ureq::Error::Http(_) => Cow::Borrowed("invalid request"),
        ureq::Error::BadUri(_) => Cow::Borrowed("invalid url"),
        ureq::Error::BodyExceedsLimit(_) => Cow::Borrowed("response too large"),
        ureq::Error::LargeResponseHeader(_, _) => Cow::Borrowed("response header too large"),
        ureq::Error::TooManyRedirects => Cow::Borrowed("too many redirects"),
        ureq::Error::RedirectFailed => Cow::Borrowed("redirect failed"),
        ureq::Error::InvalidProxyUrl | ureq::Error::ConnectProxyFailed(_) => {
            Cow::Borrowed("proxy error")
        }
        ureq::Error::RequireHttpsOnly(_) | ureq::Error::TlsRequired => {
            Cow::Borrowed("https required")
        }
        _ => Cow::Borrowed("transport error"),
    }
}

fn lock(slots: &Mutex<Slots>) -> MutexGuard<'_, Slots> {
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shared stop signal with immediate wakeup for sleeping worker threads.
struct StopSignal {
    stopped: Mutex<bool>,
    cvar: Condvar,
}

impl StopSignal {
    fn new() -> Self {
        Self {
            stopped: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        let mut flag = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        *flag = true;
        self.cvar.notify_all();
    }

    /// Sleeps up to `duration`, returning early if [`Self::stop`] is called.
    fn wait_timeout(&self, duration: Duration) -> bool {
        let guard = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        if *guard {
            return true;
        }
        let (guard, _) = self
            .cvar
            .wait_timeout_while(guard, duration, |stopped| !*stopped)
            .unwrap_or_else(PoisonError::into_inner);
        *guard
    }
}

fn run_source_worker(
    mut adapter: Box<dyn SlowSource>,
    config: &Config,
    slots: &Mutex<Slots>,
    stop: &StopSignal,
) {
    let source_id = adapter.id().to_owned();
    let interval = adapter.interval();
    proc::with_source_id(&source_id, || {
        while !stop.is_stopped() {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                adapter.fetch(config);
                adapter.commit(&mut lock(slots));
            }));
            if outcome.is_err() {
                eprintln!("aoostar-lcd: source {source_id:?} panicked during refresh");
                lock(slots).record_worker_error(&source_id, "source panicked".to_owned());
            }
            if stop.wait_timeout(interval) {
                return;
            }
        }
    });
}

/// Long-running collector: `/proc` counters sampled on the caller's thread,
/// every enabled adapter refreshed by its own dedicated background thread.
pub struct Collector {
    config: Arc<Config>,
    fast: Fast,
    slots: Arc<Mutex<Slots>>,
    stop: Arc<StopSignal>,
}

impl Collector {
    /// Spawns one background thread per enabled source adapter.
    pub fn start(config: &Config) -> Self {
        let config = Arc::new(config.clone());
        let adapters = enabled_sources(&config);
        Self::start_with_adapters(config, adapters)
    }

    fn start_with_adapters(config: Arc<Config>, adapters: Vec<Box<dyn SlowSource>>) -> Self {
        let slots = Arc::new(Mutex::new(Slots::prepare(&config, Instant::now())));
        let stop = Arc::new(StopSignal::new());

        for adapter in adapters {
            let source_id = adapter.id().to_owned();
            let thread_name = format!("lcd-{source_id}");
            let thread_slots = Arc::clone(&slots);
            let thread_config = Arc::clone(&config);
            let thread_stop = Arc::clone(&stop);
            if let Err(error) = thread::Builder::new().name(thread_name).spawn(move || {
                run_source_worker(adapter, &thread_config, &thread_slots, &thread_stop);
            }) {
                eprintln!("aoostar-lcd: cannot start worker for {source_id}: {error}");
                lock(&slots).record_worker_error(&source_id, "spawn failed".to_owned());
            }
        }

        Self {
            config,
            fast: Fast::new(),
            slots,
            stop,
        }
    }

    /// Samples fast `/proc` counters and merges the latest source slots.
    pub fn snapshot(&mut self) -> Snapshot {
        let sample = self.fast.sample(&self.config);
        let slots = lock(&self.slots);
        assemble(&self.config, sample, &slots)
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        // Wake all workers and return immediately; never block on wedged hardware.
        self.stop.stop();
    }
}

/// One complete synchronous pass: two fast samples one second apart and every
/// enabled adapter run concurrently up to `sources.snapshot_timeout_secs`.
pub fn collect_once(config: &Config) -> Snapshot {
    sample_once(config).0
}

/// The daemon tolerates transient failures. An explicit installation check
/// additionally verifies the configured Proxmox credentials and permissions.
pub fn check_once(config: &Config) -> anyhow::Result<Snapshot> {
    let (snapshot, readiness) = sample_once(config);
    readiness?;
    Ok(snapshot)
}

fn sample_once(config: &Config) -> (Snapshot, anyhow::Result<()>) {
    let started = Instant::now();
    let config = Arc::new(config.clone());
    let mut fast = Fast::new();
    fast.sample(&config);

    let adapters = enabled_sources(&config);
    let slots = Arc::new(Mutex::new(Slots::prepare(&config, started)));
    let pending = Arc::new((Mutex::new(adapters.len()), Condvar::new()));

    for mut adapter in adapters {
        let source_id = adapter.id().to_owned();
        let thread_source_id = source_id.clone();
        let thread_name = format!("lcd-once-{source_id}");
        let thread_slots = Arc::clone(&slots);
        let thread_config = Arc::clone(&config);
        let thread_pending = Arc::clone(&pending);
        let needs_second = adapter.needs_rate_second_pass();
        let spawn_result = thread::Builder::new().name(thread_name).spawn(move || {
            proc::with_source_id(&thread_source_id, || {
                let first = catch_unwind(AssertUnwindSafe(|| {
                    adapter.fetch(&thread_config);
                    adapter.commit(&mut lock(&thread_slots));
                }));
                if first.is_err() {
                    lock(&thread_slots)
                        .record_worker_error(&thread_source_id, "source panicked".to_owned());
                } else if needs_second {
                    if let Some(rem) = Duration::from_secs(1).checked_sub(started.elapsed()) {
                        thread::sleep(rem);
                    }
                    let second = catch_unwind(AssertUnwindSafe(|| {
                        adapter.fetch(&thread_config);
                        adapter.commit(&mut lock(&thread_slots));
                    }));
                    if second.is_err() {
                        lock(&thread_slots)
                            .record_worker_error(&thread_source_id, "source panicked".to_owned());
                    }
                }
            });
            let (count_lock, cvar) = &*thread_pending;
            let mut left = count_lock.lock().unwrap_or_else(PoisonError::into_inner);
            *left = left.saturating_sub(1);
            if *left == 0 {
                cvar.notify_all();
            }
        });
        if let Err(error) = spawn_result {
            eprintln!("aoostar-lcd: cannot start snapshot worker for {source_id}: {error}");
            lock(&slots).record_worker_error(&source_id, "spawn failed".to_owned());
            let (count_lock, cvar) = &*pending;
            let mut left = count_lock.lock().unwrap_or_else(PoisonError::into_inner);
            *left = left.saturating_sub(1);
            if *left == 0 {
                cvar.notify_all();
            }
        }
    }

    let timeout = Duration::from_secs(config.sources.snapshot_timeout_secs);
    let (count_lock, cvar) = &*pending;
    let mut left = count_lock.lock().unwrap_or_else(PoisonError::into_inner);
    while *left > 0 {
        let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
            break;
        };
        let (guard, timed_out) = cvar
            .wait_timeout(left, remaining)
            .unwrap_or_else(PoisonError::into_inner);
        left = guard;
        if timed_out.timed_out() {
            break;
        }
    }
    drop(left);

    // Rates need at least a second between the two fast samples.
    if let Some(remaining) = Duration::from_secs(1).checked_sub(started.elapsed()) {
        thread::sleep(remaining);
    }
    let sample = fast.sample(&config);
    let slots = lock(&slots);
    (assemble(&config, sample, &slots), slots.proxmox.readiness())
}

/// Merges a fast sample with the current source slots into a snapshot.
fn assemble(config: &Config, sample: Sample, slots: &Slots) -> Snapshot {
    let now = Instant::now();
    let now_unix = crate::unix_now();
    let grace = config.sources.grace_intervals;

    let docker = slots.docker(now, grace);
    let systemd = slots.systemd(now, grace);
    let pools = slots.pools(now, grace);
    let queue = slots.queue(now, grace);
    let hwmon = slots.hwmon(now, grace).cloned().unwrap_or_default();
    let volumes = slots.volumes(now, grace).cloned().unwrap_or_default();
    let datasets = slots.datasets(now, grace).cloned().unwrap_or_default();
    let workloads = slots.cgroups(now, grace);

    let mut disks = sample.disks;
    if config.source_enabled(SourceId::Smart) {
        for (disk, disk_config) in disks.iter_mut().zip(&config.disks) {
            if disk_config.kind != DiskKind::Hdd || !disk.present {
                continue;
            }
            let key = disk_config.by_id.to_string_lossy();
            if let Some(info) = slots.smart(&key, now, grace) {
                disk.temp_c = info.temp_c;
                disk.self_test = info.self_test;
                disk.smart_failed = info.failed;
            }
        }
    }

    let mut extra_problems: Vec<Problem> = Vec::new();
    for source_name in slots.unavailable_required(now, grace) {
        extra_problems.push(Problem {
            class: ProblemClass::Outage,
            severity: Severity::Warning,
            subject: source_name.to_owned(),
            detail: "source unavailable".to_owned(),
            since: None,
            count: 1,
            hardware: false,
        });
    }

    let proxmox = slots
        .proxmox
        .snapshot(config, now, now_unix, systemd, &mut extra_problems);

    // Collect external metrics & alerts in TOML order.
    let mut external_metrics: Vec<ExternalMetric> = Vec::new();
    for ext in config.external.iter().filter(|e| e.enabled) {
        if let Some(slot) = slots.external.get(&ext.id) {
            let (metrics, problems) = slot.evaluate(now_unix);
            external_metrics.extend(metrics);
            extra_problems.extend(problems);
        }
    }

    let alerts_input = if config.source_enabled(SourceId::Alerts) {
        slots.alerts(now, grace).map_or_else(
            || match slots.alerts_error() {
                Some(NO_TOKEN) => AlertsInput::NoToken,
                Some(reason) => AlertsInput::Unavailable(reason),
                None if slots.alerts_ever_fetched() || slots.alerts.is_unavailable(now, grace) => {
                    AlertsInput::Unavailable("stale")
                }
                None => AlertsInput::Pending,
            },
            |list| AlertsInput::Active(list),
        )
    } else {
        AlertsInput::Disabled
    };

    let no_families: &[String] = &[];
    let (local_node, node_prefix, outage_families) =
        config
            .alerts
            .as_ref()
            .map_or((None, None, no_families), |alerts| {
                (
                    alerts.local_node.as_deref(),
                    alerts.node_prefix.as_deref(),
                    alerts.outage_families.as_slice(),
                )
            });

    let health = health::build(&Inputs {
        alerts: alerts_input,
        local_node,
        outage_families,
        systemd,
        docker,
        pools: pools.map_or(&[], Vec::as_slice),
        disks: &disks,
        node_prefix,
        extra: &extra_problems,
    });

    let no_names = HashMap::new();
    let (top_cpu, top_memory) = workloads.map_or_else(
        || (Vec::new(), Vec::new()),
        |list| cgroups::top(list, docker.map_or(&no_names, |d| &d.names)),
    );

    let services = systemd.map_or_default(|state| {
        let mut services: Vec<ServiceStatus> = state
            .stacks
            .iter()
            .chain(state.units.iter())
            .map(|unit| ServiceStatus {
                subject: unit.subject.clone(),
                active: unit.is_active(),
            })
            .collect();
        // Deterministic order: the rotation compares plans every tick.
        services.sort_by(|a, b| a.subject.cmp(&b.subject));
        services
    });

    Snapshot {
        taken_at: now_unix,
        host: Host {
            cpu_percent: sample.cpu_percent,
            load1: sample.load1,
            cpu_temp_c: hwmon.cpu_temp_c,
            ram_temp_c: hwmon.ram_temp_c,
            mem_total: sample.mem.total,
            mem_available: sample.mem.available,
            swap_total: sample.mem.swap_total,
            swap_used: sample.mem.swap_total.saturating_sub(sample.mem.swap_free),
            gpu: slots.gpu(now, grace).cloned(),
            fans: hwmon.fans,
            uptime_secs: sample.uptime_secs,
        },
        disks,
        volumes,
        pools: pools.cloned().unwrap_or_default(),
        datasets,
        top_cpu,
        top_memory,
        services,
        proxmox,
        ci: Ci {
            available: docker.is_some(),
            running: docker.map_or_default(|d| d.pipelines.clone()),
            queued: queue.and_then(|q| q.queued),
            oldest_queued_secs: queue.and_then(|q| q.oldest_secs),
        },
        health,
        external: external_metrics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    struct BlockingAdapter {
        rx: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl SlowSource for BlockingAdapter {
        fn id(&self) -> &'static str {
            "gpu"
        }
        fn interval(&self) -> Duration {
            Duration::from_secs(60)
        }
        fn fetch(&mut self, _config: &Config) {
            if let Some(rx) = self.rx.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(5));
            }
        }
        fn commit(&mut self, _slots: &mut Slots) {}
    }

    struct FastSystemdAdapter {
        ran: bool,
    }

    impl SlowSource for FastSystemdAdapter {
        fn id(&self) -> &'static str {
            "systemd"
        }
        fn interval(&self) -> Duration {
            Duration::from_secs(60)
        }
        fn fetch(&mut self, _config: &Config) {
            self.ran = true;
        }
        fn commit(&mut self, slots: &mut Slots) {
            if self.ran {
                let mut state = systemd::SystemdState::default();
                state.units.push(systemd::UnitState {
                    subject: "demo".into(),
                    load: "loaded".into(),
                    active: "active".into(),
                    since: None,
                    job: false,
                });
                slots.systemd.record(Ok(state));
            }
        }
    }

    #[test]
    fn slow_blocked_source_never_stalls_systemd_adapter() {
        let cfg = Arc::new(
            Config::parse(
                "[display]\ndevice = \"/dev/serial/by-id/usb-x\"\n\
                 [sources.docker]\nenabled = false\n",
            )
            .unwrap(),
        );
        let (tx, rx) = mpsc::channel();
        let adapters: Vec<Box<dyn SlowSource>> = vec![
            Box::new(BlockingAdapter {
                rx: Mutex::new(Some(rx)),
            }),
            Box::new(FastSystemdAdapter { ran: false }),
        ];
        let mut collector = Collector::start_with_adapters(cfg, adapters);

        // Wait up to 1s for systemd to commit while BlockingAdapter is still blocked.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut saw_demo = false;
        while Instant::now() < deadline {
            let snap = collector.snapshot();
            if snap
                .services
                .iter()
                .any(|s| s.subject == "demo" && s.active)
            {
                saw_demo = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            saw_demo,
            "systemd adapter must update while another adapter is blocked"
        );

        // Drop must return immediately without waiting on the blocked channel.
        let drop_start = Instant::now();
        drop(collector);
        assert!(drop_start.elapsed() < Duration::from_millis(200));
        let _ = tx.send(());
    }

    #[test]
    fn describe_http_error_redacts_urls_and_formats_status() {
        assert_eq!(
            describe_http_error(&ureq::Error::StatusCode(502)),
            "HTTP 502"
        );
        assert_eq!(
            describe_http_error(&ureq::Error::Timeout(ureq::Timeout::Global)),
            "timeout"
        );
        assert_eq!(
            describe_http_error(&ureq::Error::BodyExceedsLimit(HTTP_BODY_LIMIT)),
            "response too large"
        );

        let bad_uri = describe_http_error(&ureq::Error::BadUri(
            "https://user:secret@internal.host/token".to_owned(),
        ));
        assert_eq!(bad_uri, "invalid url");
        assert!(!bad_uri.contains("secret"));

        let https_only = describe_http_error(&ureq::Error::RequireHttpsOnly(
            "http://internal.host/secret".to_owned(),
        ));
        assert_eq!(https_only, "https required");
        assert!(!https_only.contains("secret"));
    }
}
