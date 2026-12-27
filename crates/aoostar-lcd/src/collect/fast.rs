//! Fast local `/proc` counters sampled on the caller's thread once per tick.

use std::fs;
use std::time::Instant;

use crate::config::Config;
use crate::model::Disk;

use super::disks::DiskSampler;
use super::host::{self, CpuTimes, MemInfo};

pub struct Sample {
    pub cpu_percent: Option<f32>,
    pub load1: Option<f32>,
    /// Seconds since boot, from `/proc/uptime`.
    pub uptime_secs: Option<u64>,
    pub mem: MemInfo,
    pub disks: Vec<Disk>,
}

pub struct Fast {
    previous_cpu: Option<CpuTimes>,
    disks: DiskSampler,
}

impl Fast {
    pub fn new() -> Self {
        Self {
            previous_cpu: None,
            disks: DiskSampler::default(),
        }
    }

    /// Samples `/proc` host counters and configured disk stats; rates are
    /// relative to the previous call.
    pub fn sample(&mut self, config: &Config) -> Sample {
        let now = Instant::now();

        let stat = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|text| host::parse_proc_stat(&text));
        let current_cpu = stat.map(|(times, _)| times);
        let cpu_percent = match (self.previous_cpu, current_cpu) {
            (Some(previous), Some(current)) => host::cpu_percent(previous, current),
            _ => None,
        };
        self.previous_cpu = current_cpu;

        let load1 = fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|text| host::parse_loadavg(&text));
        let uptime_secs = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|text| super::systemd::parse_uptime(&text))
            .map(|uptime| uptime as u64);
        let mem = fs::read_to_string("/proc/meminfo")
            .map(|text| host::parse_meminfo(&text))
            .unwrap_or_default();

        let disks = if config.disks.is_empty() {
            Vec::new()
        } else {
            let diskstats = fs::read_to_string("/proc/diskstats").unwrap_or_default();
            self.disks.sample(&config.disks, &diskstats, now)
        };

        Sample {
            cpu_percent,
            load1,
            uptime_secs,
            mem,
            disks,
        }
    }
}
