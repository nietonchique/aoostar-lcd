//! Safe local JSON collector for user-defined `[[external]]` sources.
//!
//! Opens each configured file non-blockingly without following the final
//! symlink, verifies the opened descriptor is a regular file, caps reads at
//! 64 KiB, and validates schema v1 strictly without leaking file contents in
//! error messages.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};
use serde::Deserialize;

use crate::config::ExternalSourceConfig;
use crate::model::{ExternalMetric, Problem, ProblemClass, Severity};

/// Maximum JSON payload size accepted from an external source (64 KiB).
const MAX_EXTERNAL_BYTES: usize = 64 * 1024;
const MAX_FIELD_CHARS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalData {
    pub timestamp: i64,
    pub metrics: Vec<ExternalMetric>,
    pub alerts: Vec<Problem>,
}

#[derive(Debug, Clone, Default)]
pub struct ExternalSlot {
    pub id: String,
    pub max_age_secs: u64,
    pub last_valid: Option<ExternalData>,
    pub error: Option<String>,
}

impl ExternalSlot {
    pub fn new(config: &ExternalSourceConfig) -> Self {
        Self {
            id: config.id.clone(),
            max_age_secs: config.max_age_secs,
            last_valid: None,
            error: None,
        }
    }

    pub fn record(&mut self, result: Result<ExternalData, String>) {
        match result {
            Ok(data) => {
                self.last_valid = Some(data);
                self.error = None;
            }
            Err(category) => {
                self.error = Some(category);
            }
        }
    }

    /// Returns active data while `now_unix <= timestamp + max_age_secs`, else
    /// emits a single non-critical warning problem for the unavailable source.
    pub fn evaluate(&self, now_unix: i64) -> (Vec<ExternalMetric>, Vec<Problem>) {
        if let Some(data) = &self.last_valid {
            let expires_at = data
                .timestamp
                .saturating_add(i64::try_from(self.max_age_secs).unwrap_or(i64::MAX));
            if data.timestamp <= now_unix && now_unix <= expires_at {
                return (data.metrics.clone(), data.alerts.clone());
            }
        }
        (
            Vec::new(),
            vec![Problem {
                class: ProblemClass::Alert,
                severity: Severity::Warning,
                subject: self.id.clone(),
                detail: "source unavailable".to_owned(),
                since: None,
                count: 1,
                hardware: false,
            }],
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExternal {
    version: u32,
    timestamp: i64,
    #[serde(default)]
    metrics: Vec<RawMetric>,
    #[serde(default)]
    alerts: Vec<RawAlert>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMetric {
    label: String,
    value: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAlert {
    subject: String,
    severity: String,
    detail: String,
    class: String,
}

/// Reads and validates an external JSON file at `config.path` against `now_unix`.
/// Error strings contain only the source `id` and an error category.
pub fn read_file(config: &ExternalSourceConfig, now_unix: i64) -> Result<ExternalData, String> {
    let bytes = read_regular_bounded(&config.path, &config.id)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{}: invalid utf8", config.id))?;
    parse_v1(text, config, now_unix)
}

fn read_regular_bounded(path: &Path, id: &str) -> Result<Vec<u8>, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = openat(CWD, path, flags, Mode::empty()).map_err(|err| {
        if err == rustix::io::Errno::NOENT {
            format!("{id}: missing")
        } else if err == rustix::io::Errno::LOOP {
            format!("{id}: symlink rejected")
        } else if err == rustix::io::Errno::ACCESS || err == rustix::io::Errno::PERM {
            format!("{id}: permission denied")
        } else {
            format!("{id}: open failed")
        }
    })?;
    let stat = fstat(&fd).map_err(|_| format!("{id}: stat failed"))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(format!("{id}: not a regular file"));
    }
    let mut file = File::from(fd);
    let mut buf = Vec::new();
    (&mut file)
        .take((MAX_EXTERNAL_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| format!("{id}: read failed"))?;
    if buf.len() > MAX_EXTERNAL_BYTES {
        return Err(format!("{id}: file too large"));
    }
    Ok(buf)
}

pub fn parse_v1(
    json: &str,
    config: &ExternalSourceConfig,
    now_unix: i64,
) -> Result<ExternalData, String> {
    let raw: RawExternal =
        serde_json::from_str(json).map_err(|_| format!("{}: invalid json", config.id))?;
    if raw.version != 1 {
        return Err(format!("{}: unsupported version", config.id));
    }
    if raw.timestamp <= 0 {
        return Err(format!("{}: invalid timestamp", config.id));
    }
    if raw.timestamp > now_unix {
        return Err(format!("{}: future timestamp", config.id));
    }
    let expires_at = raw
        .timestamp
        .saturating_add(i64::try_from(config.max_age_secs).unwrap_or(i64::MAX));
    if now_unix > expires_at {
        return Err(format!("{}: expired", config.id));
    }

    let mut metrics = Vec::with_capacity(raw.metrics.len());
    for item in raw.metrics {
        validate_text(&item.label, &config.id)?;
        validate_text(&item.value, &config.id)?;
        metrics.push(ExternalMetric {
            source: config.id.clone(),
            label: item.label,
            value: item.value,
        });
    }

    let mut alerts = Vec::with_capacity(raw.alerts.len());
    for item in raw.alerts {
        validate_text(&item.subject, &config.id)?;
        validate_text(&item.detail, &config.id)?;
        let severity = match item.severity.as_str() {
            "warning" => Severity::Warning,
            "critical" => Severity::Critical,
            _ => return Err(format!("{}: invalid severity", config.id)),
        };
        let class = match item.class.as_str() {
            "outage" if config.allow_outage => ProblemClass::Outage,
            "alert" | "outage" => ProblemClass::Alert,
            _ => return Err(format!("{}: invalid class", config.id)),
        };
        alerts.push(Problem {
            class,
            severity,
            subject: format!("{} · {}", config.id, item.subject),
            detail: item.detail,
            since: Some(raw.timestamp),
            count: 1,
            hardware: false,
        });
    }

    Ok(ExternalData {
        timestamp: raw.timestamp,
        metrics,
        alerts,
    })
}

fn validate_text(text: &str, id: &str) -> Result<(), String> {
    if text.trim().is_empty()
        || text.chars().count() > MAX_FIELD_CHARS
        || text.chars().any(char::is_control)
    {
        return Err(format!("{id}: invalid field"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("aoostar-lcd-ext-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cfg(id: &str, path: PathBuf, allow_outage: bool) -> ExternalSourceConfig {
        ExternalSourceConfig {
            id: id.into(),
            path,
            interval_secs: 5,
            max_age_secs: 60,
            enabled: true,
            allow_outage,
        }
    }

    #[test]
    fn parses_v1_and_respects_allow_outage_and_ttl() {
        let now = 1_798_371_220;
        let json = r#"{"version":1,"timestamp":1798371213,"metrics":[{"label":"UPS","value":"81 %"}],"alerts":[{"subject":"Battery","severity":"critical","detail":"On battery","class":"outage"}]}"#;

        let downgraded =
            parse_v1(json, &cfg("ups", PathBuf::from("/tmp/x.json"), false), now).unwrap();
        assert_eq!(downgraded.metrics.len(), 1);
        assert_eq!(downgraded.metrics[0].source, "ups");
        assert_eq!(downgraded.alerts[0].class, ProblemClass::Alert);
        assert_eq!(downgraded.alerts[0].subject, "ups · Battery");

        let allowed = parse_v1(json, &cfg("ups", PathBuf::from("/tmp/x.json"), true), now).unwrap();
        assert_eq!(allowed.alerts[0].class, ProblemClass::Outage);

        let mut slot = ExternalSlot::new(&cfg("ups", PathBuf::from("/tmp/x.json"), false));
        slot.record(Ok(downgraded));
        let (m, p) = slot.evaluate(1_798_371_250);
        assert_eq!(m.len(), 1);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].subject, "ups · Battery");

        // After timestamp + max_age_secs (1798371273), metrics drop and warning alert appears.
        let (m2, p2) = slot.evaluate(1_798_371_274);
        assert_eq!(m2, Vec::<ExternalMetric>::new());
        assert_eq!(p2.len(), 1);
        assert_eq!(p2[0].class, ProblemClass::Alert);
        assert_eq!(p2[0].severity, Severity::Warning);
        assert_eq!(p2[0].subject, "ups");
        assert_eq!(p2[0].detail, "source unavailable");
    }

    #[test]
    fn rejects_future_unknown_version_unknown_fields_and_control_chars() {
        let now = 1_798_371_200;
        let c = cfg("ext", PathBuf::from("/tmp/x.json"), false);
        assert!(parse_v1(r#"{"version":1,"timestamp":1798371300}"#, &c, now).is_err());
        assert!(parse_v1(r#"{"version":2,"timestamp":1798371190}"#, &c, now).is_err());
        assert!(parse_v1(r#"{"version":1,"timestamp":1798371190,"extra":1}"#, &c, now).is_err());
        assert!(
            parse_v1(
                r#"{"version":1,"timestamp":1798371190,"metrics":[{"label":"A\nB","value":"1"}]}"#,
                &c,
                now
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_symlink_fifo_and_oversized_file() {
        let dir = tmp_dir("safety");
        let real = dir.join("real.json");
        fs::write(&real, r#"{"version":1,"timestamp":1798371190}"#).unwrap();
        let link = dir.join("link.json");
        symlink(&real, &link).unwrap();

        let err = read_file(&cfg("s", link, false), 1_798_371_200).unwrap_err();
        assert!(err.contains("symlink"));

        let big = dir.join("big.json");
        fs::write(&big, vec![b' '; MAX_EXTERNAL_BYTES + 1]).unwrap();
        let err = read_file(&cfg("b", big, false), 1_798_371_200).unwrap_err();
        assert!(err.contains("too large"));

        let fifo = dir.join("pipe.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let err = read_file(&cfg("p", fifo, false), 1_798_371_200).unwrap_err();
        assert!(err.contains("not a regular file"));

        let _ = fs::remove_dir_all(&dir);
    }
}
