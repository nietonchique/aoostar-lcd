//! One independent cache and worker for each API surface. Losing task history
//! must not erase a fresh storage sample, or vice versa.
mod client;
mod history;
mod pbs;
mod policy;
mod pve;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use super::sources::{Cached, PollingSource, Slots, SlowSource};
use super::systemd::SystemdState;
use crate::config::{Config, SourceId, proxmox::ProxmoxConfig};
use crate::model::{
    Problem,
    proxmox::{Cluster, Kind, Proxmox, Tasks},
};
use client::Client;
use policy::{Inventory, Observation};

const RESOURCES: &str = "proxmox.resources";
const TASKS: &str = "proxmox.tasks";
const CLUSTER: &str = "proxmox.cluster";

#[derive(Default)]
pub(super) struct Samples {
    resources: Cached<Inventory>,
    tasks: Cached<Tasks>,
    cluster: Cached<Cluster>,
}

impl Samples {
    pub(super) fn configure(
        &mut self,
        config: &Config,
        interval: Duration,
        required: bool,
        now: Instant,
    ) {
        let Some(api) = &config.proxmox else { return };
        self.resources.configure(interval, required, now);
        self.tasks
            .configure(Duration::from_secs(api.tasks_interval_secs), required, now);
        if api.monitors_cluster() {
            self.cluster.configure(
                Duration::from_secs(api.cluster_interval_secs),
                required,
                now,
            );
        }
    }

    pub(super) fn record_error(&mut self, name: &str, reason: String) {
        match name {
            RESOURCES => self.resources.record(Err(reason)),
            TASKS => self.tasks.record(Err(reason)),
            CLUSTER => self.cluster.record(Err(reason)),
            _ => (),
        }
    }

    pub(super) fn readiness(&self) -> anyhow::Result<()> {
        self.resources.check_sample(RESOURCES)?;
        self.tasks.check_sample(TASKS)?;
        self.cluster.check_sample(CLUSTER)
    }

    pub(super) fn unavailable(&self, now: Instant, grace: u32, out: &mut Vec<&'static str>) {
        for (name, down) in [
            (RESOURCES, self.resources.is_unavailable(now, grace)),
            (TASKS, self.tasks.is_unavailable(now, grace)),
            (CLUSTER, self.cluster.is_unavailable(now, grace)),
        ] {
            if down {
                out.push(name);
            }
        }
    }

    pub(super) fn snapshot(
        &self,
        config: &Config,
        now: Instant,
        unix: i64,
        systemd: Option<&SystemdState>,
        problems: &mut Vec<Problem>,
    ) -> Option<Proxmox> {
        let api = config
            .proxmox
            .as_ref()
            .filter(|_| config.source_enabled(SourceId::Proxmox))?;
        let grace = config.sources.grace_intervals;
        let inventory = self.resources.fresh(now, grace);
        let tasks = self.tasks.fresh(now, grace);
        let cluster = self.cluster.fresh(now, grace);
        policy::problems(api, inventory, tasks, cluster, unix, systemd, problems);
        Some(Proxmox {
            kind: api.kind,
            node: api.node.clone(),
            resources: inventory.map(|i| i.visible.clone()),
            tasks: tasks.cloned(),
            cluster: cluster.cloned(),
        })
    }
}

fn poll<T: Send + 'static>(
    id: &'static str,
    interval: Duration,
    mut request: impl FnMut(&Client, &ProxmoxConfig) -> anyhow::Result<T> + Send + 'static,
    commit: fn(&mut Slots, Result<T, String>),
) -> Box<dyn SlowSource> {
    // Open the CA on the worker, never on the display thread. Retry after a
    // failed initialization so a late-mounted certificate can recover.
    let mut client = None;
    Box::new(PollingSource::new(
        id,
        interval,
        move |config| {
            let api = config
                .proxmox
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("missing [proxmox]"))?;
            let client = match &client {
                Some(ready) => ready,
                None => client.insert(Client::new(api)?),
            };
            request(client, api)
        },
        commit,
    ))
}

pub(super) fn register(config: &Config, out: &mut Vec<Box<dyn SlowSource>>) {
    let Some(api) = &config.proxmox else { return };
    let interval = config.sources.interval(SourceId::Proxmox);
    let thresholds = config.thresholds.space_used_percent;
    let mut observation = Observation::default();
    let ttl = interval.saturating_mul(config.sources.grace_intervals);
    out.push(poll(
        RESOURCES,
        interval,
        move |client, api| {
            let resources = match api.kind {
                Kind::Pve => pve::resources(client, api),
                Kind::Pbs => pbs::resources(client, api),
            }?;
            Ok(observation.update(resources, api, thresholds, Instant::now(), ttl))
        },
        |s, r| s.proxmox.resources.record(r),
    ));
    out.push(poll(
        TASKS,
        Duration::from_secs(api.tasks_interval_secs),
        |client, api| match api.kind {
            Kind::Pve => pve::tasks(client, api),
            Kind::Pbs => pbs::tasks(client, api),
        },
        |s, r| s.proxmox.tasks.record(r),
    ));
    if api.monitors_cluster() {
        out.push(poll(
            CLUSTER,
            Duration::from_secs(api.cluster_interval_secs),
            pve::cluster,
            |s, r| s.proxmox.cluster.record(r),
        ));
    }
}
