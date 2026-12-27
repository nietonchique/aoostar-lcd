//! Whole-host fast sources: /proc/stat, /proc/loadavg, /proc/meminfo, hwmon.

use std::fs;
use std::path::{Path, PathBuf};

use crate::config::HwmonConfig;
use crate::model::Fan;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
}

/// Aggregate CPU times and the number of logical CPUs from /proc/stat.
pub fn parse_proc_stat(text: &str) -> Option<(CpuTimes, usize)> {
    let mut aggregate = None;
    let mut cpus = 0usize;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("cpu") else {
            continue;
        };
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            cpus += 1;
            continue;
        }
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let mut values = [0u64; 8];
        let mut count = 0usize;
        for field in rest.split_whitespace().take(8) {
            values[count] = field.parse().unwrap_or(0);
            count += 1;
        }
        if count < 4 {
            return None;
        }
        // user nice system idle iowait irq softirq steal; guest time is
        // already part of user/nice.
        let total: u64 = values[..count].iter().sum();
        let idle = values[3] + values[4];
        aggregate = Some(CpuTimes { total, idle });
    }
    aggregate.map(|times| (times, cpus.max(1)))
}

/// Utilisation between two samples, 0..=100; `None` when no time elapsed.
pub fn cpu_percent(previous: CpuTimes, current: CpuTimes) -> Option<f32> {
    let total = current.total.saturating_sub(previous.total);
    if total == 0 {
        return None;
    }
    let idle = current.idle.saturating_sub(previous.idle).min(total);
    Some(((total - idle) as f64 / total as f64 * 100.0) as f32)
}

pub fn parse_loadavg(text: &str) -> Option<f32> {
    text.split_whitespace().next()?.parse().ok()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub total: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

/// Values in bytes.
pub fn parse_meminfo(text: &str) -> MemInfo {
    let mut info = MemInfo::default();
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let target = match key {
            "MemTotal" => &mut info.total,
            "MemAvailable" => &mut info.available,
            "SwapTotal" => &mut info.swap_total,
            "SwapFree" => &mut info.swap_free,
            _ => continue,
        };
        let mut parts = rest.split_whitespace();
        let Some(value) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let multiplier = match parts.next() {
            Some("kB") => 1024,
            _ => 1,
        };
        *target = value.saturating_mul(multiplier);
    }
    info
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Hwmon {
    pub cpu_temp_c: Option<f32>,
    pub ram_temp_c: Option<f32>,
    pub fans: Vec<Fan>,
}

/// CPU, DIMM and fan sensors from `/sys/class/hwmon`.
///
/// Explicit chip/label lists in `config` replace auto-detection; an empty list
/// disables that sensor category. A broken sensor never drops the rest.
pub fn read_hwmon(root: &Path, config: &HwmonConfig) -> Hwmon {
    let mut result = Hwmon::default();
    let Ok(entries) = fs::read_dir(root) else {
        return result;
    };
    let mut chips: Vec<(String, PathBuf)> = Vec::new();
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    for dir in dirs {
        if let Ok(name) = fs::read_to_string(dir.join("name")) {
            let trimmed = name.trim();
            if !trimmed.is_empty() {
                chips.push((trimmed.to_owned(), dir));
            }
        }
    }

    result.cpu_temp_c = read_cpu_temp(&chips, config);
    result.ram_temp_c = read_ram_temp(&chips, config);
    result.fans = read_fans(&chips, config);
    result
}

fn read_cpu_temp(chips: &[(String, PathBuf)], config: &HwmonConfig) -> Option<f32> {
    if let Some(chip_names) = &config.cpu_chips {
        if chip_names.is_empty() {
            return None;
        }
        for wanted in chip_names {
            for (name, dir) in chips {
                if name != wanted {
                    continue;
                }
                if let Some(temp) = read_cpu_from_dir(dir, config.cpu_labels.as_deref()) {
                    return Some(temp);
                }
            }
        }
        return None;
    }

    // Auto-detection: k10temp (Tctl) or coretemp (Package id 0).
    let default_chips: &[(&str, &[&str])] =
        &[("k10temp", &["Tctl"]), ("coretemp", &["Package id 0"])];
    for &(chip_name, default_labels) in default_chips {
        for (name, dir) in chips {
            if name != chip_name {
                continue;
            }
            let temp = match &config.cpu_labels {
                Some(labels) => read_cpu_from_dir(dir, Some(labels.as_slice())),
                None => read_cpu_from_dir_slices(dir, Some(default_labels)),
            };
            if temp.is_some() {
                return temp;
            }
        }
    }
    None
}

fn read_cpu_from_dir(dir: &Path, preferred_labels: Option<&[String]>) -> Option<f32> {
    match preferred_labels {
        Some(labels) => {
            if labels.is_empty() {
                return None;
            }
            let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            read_cpu_from_dir_slices(dir, Some(&refs))
        }
        None => read_cpu_from_dir_slices(dir, None),
    }
}

fn read_cpu_from_dir_slices(dir: &Path, preferred_labels: Option<&[&str]>) -> Option<f32> {
    let inputs = numbered_inputs(dir, "temp");
    if let Some(labels) = preferred_labels {
        for wanted in labels {
            for &(index, ref input_path) in &inputs {
                let label_path = dir.join(format!("temp{index}_label"));
                if let Ok(label) = fs::read_to_string(&label_path)
                    && label.trim() == *wanted
                    && let Some(temp) = read_temp(input_path)
                {
                    return Some(temp);
                }
            }
        }
        return None;
    }
    for (_, input_path) in inputs {
        if let Some(temp) = read_temp(&input_path) {
            return Some(temp);
        }
    }
    None
}

fn read_ram_temp(chips: &[(String, PathBuf)], config: &HwmonConfig) -> Option<f32> {
    let mut hottest: Option<f32> = None;
    let matches_chip = |name: &str| match &config.ram_chips {
        Some(list) => list.iter().any(|wanted| wanted == name),
        None => name == "spd5118",
    };
    if config.ram_chips.as_ref().is_some_and(Vec::is_empty) {
        return None;
    }
    for (name, dir) in chips {
        if !matches_chip(name) {
            continue;
        }
        for (_, input_path) in numbered_inputs(dir, "temp") {
            if let Some(temp) = read_temp(&input_path) {
                hottest = Some(hottest.map_or(temp, |old| old.max(temp)));
            }
        }
    }
    hottest
}

fn read_fans(chips: &[(String, PathBuf)], config: &HwmonConfig) -> Vec<Fan> {
    if config.fan_chips.as_ref().is_some_and(Vec::is_empty) {
        return Vec::new();
    }
    let matches_chip = |name: &str| match &config.fan_chips {
        Some(list) => list.iter().any(|wanted| wanted == name),
        None => is_super_io(name),
    };
    let mut fans = Vec::new();
    for (name, dir) in chips {
        if !matches_chip(name) {
            continue;
        }
        for (index, input_path) in numbered_inputs(dir, "fan") {
            let rpm = fs::read_to_string(&input_path)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
                .unwrap_or(0);
            if rpm > 0 {
                fans.push(Fan {
                    label: fan_label(index),
                    rpm,
                });
            }
        }
    }
    fans
}

/// Discovers `<prefix><N>_input` files in `dir`, sorted numerically by `N`.
fn numbered_inputs(dir: &Path, prefix: &str) -> Vec<(u32, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            let rest = text.strip_prefix(prefix)?.strip_suffix("_input")?;
            let index: u32 = rest.parse().ok()?;
            Some((index, entry.path()))
        })
        .collect();
    found.sort_by_key(|&(index, _)| index);
    found
}

fn is_super_io(chip: &str) -> bool {
    let digits_after = |prefix: &str| {
        chip.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    digits_after("it") || chip.starts_with("nct")
}

pub fn fan_label(index: u32) -> String {
    format!("F{index}")
}

/// Reads a hwmon `tempN_input` file (millidegrees Celsius).
pub fn read_temp(path: &Path) -> Option<f32> {
    let milli: i64 = fs::read_to_string(path).ok()?.trim().parse().ok()?;
    Some(milli as f32 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const STAT: &str = "cpu  4705 150 3034 362409 140 10 25 5 0 0\n\
cpu0 1393 75 1019 90601 42 5 12 2 0 0\n\
cpu1 1260 25 800 90600 30 2 6 1 0 0\n\
intr 12345 0 0\n\
ctxt 99999\n";

    #[test]
    fn proc_stat_totals_and_cpu_count() {
        let (times, cpus) = parse_proc_stat(STAT).unwrap();
        assert_eq!(cpus, 2);
        assert_eq!(times.total, 4705 + 150 + 3034 + 362_409 + 140 + 10 + 25 + 5);
        assert_eq!(times.idle, 362_409 + 140);
    }

    #[test]
    fn proc_stat_without_aggregate_line_is_none() {
        assert!(parse_proc_stat("cpu0 1 2 3 4\nintr 1\n").is_none());
        assert!(parse_proc_stat("").is_none());
    }

    #[test]
    fn cpu_percent_from_deltas() {
        let a = CpuTimes {
            total: 1000,
            idle: 900,
        };
        let b = CpuTimes {
            total: 1200,
            idle: 950,
        };
        let percent = cpu_percent(a, b).unwrap();
        assert!((percent - 75.0).abs() < 0.01);
        assert!(cpu_percent(b, b).is_none());
        // Counters going backwards must not underflow.
        assert!(cpu_percent(b, a).is_none());
    }

    #[test]
    fn loadavg_first_field() {
        assert_eq!(parse_loadavg("0.52 0.58 0.59 1/1234 56789\n"), Some(0.52));
        assert_eq!(parse_loadavg(""), None);
    }

    #[test]
    fn meminfo_values_in_bytes() {
        let text = "MemTotal:       98765432 kB\n\
MemFree:         1000 kB\n\
MemAvailable:   50000000 kB\n\
SwapTotal:       2097148 kB\n\
SwapFree:        2000000 kB\n\
HugePages_Total:       0\n";
        let info = parse_meminfo(text);
        assert_eq!(info.total, 98_765_432 * 1024);
        assert_eq!(info.available, 50_000_000 * 1024);
        assert_eq!(info.swap_total, 2_097_148 * 1024);
        assert_eq!(info.swap_free, 2_000_000 * 1024);
    }

    #[test]
    fn fan_labels_and_chip_matching() {
        assert_eq!(fan_label(2), "F2");
        assert!(is_super_io("it8620"));
        assert!(is_super_io("nct6798"));
        assert!(!is_super_io("nvme"));
        assert!(!is_super_io("item"));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("aoostar-lcd-hwmon-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hwmon_auto_and_custom_selectors() {
        let root = temp_dir("selectors");
        let cpu = root.join("hwmon0");
        let ram1 = root.join("hwmon1");
        let ram2 = root.join("hwmon2");
        let fan = root.join("hwmon3");
        for d in [&cpu, &ram1, &ram2, &fan] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(cpu.join("name"), "coretemp\n").unwrap();
        fs::write(cpu.join("temp1_label"), "Package id 0\n").unwrap();
        fs::write(cpu.join("temp1_input"), "62000\n").unwrap();
        fs::write(cpu.join("temp2_label"), "Core 0\n").unwrap();
        fs::write(cpu.join("temp2_input"), "55000\n").unwrap();

        fs::write(ram1.join("name"), "spd5118\n").unwrap();
        fs::write(ram1.join("temp1_input"), "41000\n").unwrap();
        fs::write(ram2.join("name"), "spd5118\n").unwrap();
        fs::write(ram2.join("temp1_input"), "46500\n").unwrap();

        fs::write(fan.join("name"), "nct6798\n").unwrap();
        fs::write(fan.join("fan10_input"), "1100\n").unwrap();
        fs::write(fan.join("fan2_input"), "900\n").unwrap();
        fs::write(fan.join("fan3_input"), "bad\n").unwrap();

        let auto = read_hwmon(&root, &HwmonConfig::default());
        assert_eq!(auto.cpu_temp_c, Some(62.0));
        assert_eq!(auto.ram_temp_c, Some(46.5));
        assert_eq!(auto.fans.len(), 2);
        assert_eq!(auto.fans[0].label, "F2");
        assert_eq!(auto.fans[1].label, "F10");

        let custom = read_hwmon(
            &root,
            &HwmonConfig {
                cpu_chips: Some(vec!["coretemp".into()]),
                cpu_labels: Some(vec!["Missing".into(), "Core 0".into()]),
                ram_chips: Some(vec![]),
                fan_chips: Some(vec![]),
                ..HwmonConfig::default()
            },
        );
        assert_eq!(custom.cpu_temp_c, Some(55.0));
        assert_eq!(custom.ram_temp_c, None);
        assert_eq!(custom.fans, Vec::new());

        let unmatched = read_hwmon(
            &root,
            &HwmonConfig {
                cpu_chips: Some(vec!["coretemp".into()]),
                cpu_labels: Some(vec!["NoSuchLabel".into()]),
                ..HwmonConfig::default()
            },
        );
        assert_eq!(unmatched.cpu_temp_c, None);

        let _ = fs::remove_dir_all(&root);
    }
}
