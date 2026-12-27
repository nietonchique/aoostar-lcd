//! Display, page-rotation, and serial-link configuration.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::bail;
use serde::Deserialize;

/// Permanent dashboard pages: at least one must appear in a custom `[display] pages` list.
pub const PERMANENT_PAGE_SLUGS: &[&str] = &["home", "temps", "load", "space"];

/// Valid normal rotating page slugs (excludes full-screen takeovers `alarm` and `startup`).
pub const NORMAL_PAGE_SLUGS: &[&str] = &[
    "home", "problems", "ci", "hdd", "zfs", "temps", "load", "space", "external",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayConfig {
    /// Serial device of the front LCD.
    pub device: PathBuf,
    /// Panel UI language: "auto" (follow the system locale, fall back to
    /// English) or a code with an `i18n/<code>.toml` table, embedded or
    /// found in `i18n_dir`.
    #[serde(default = "default_language")]
    pub language: String,
    /// Extra or overridden translation tables (`<dir>/<code>.toml`).
    #[serde(default)]
    pub i18n_dir: Option<PathBuf>,
    /// Base seconds each page stays on screen.
    #[serde(default = "default_page_seconds")]
    pub page_seconds: u64,
    /// Optional ordered list of rotating page slugs. When omitted, the
    /// built-in rotation order is used.
    #[serde(default)]
    pub pages: Option<Vec<String>>,
    /// Per-page duration overrides in seconds, keyed by page slug.
    #[serde(default)]
    pub durations: HashMap<String, u64>,
    /// Target interval between frames in milliseconds.
    #[serde(default = "default_frame_interval_ms")]
    pub frame_interval_ms: u64,
    /// Force a full non-differential refresh at least every N seconds.
    #[serde(default = "default_full_refresh_secs")]
    pub full_refresh_secs: u64,
    /// Maximum backoff in seconds when reconnecting to the serial device.
    #[serde(default = "default_reconnect_max_secs")]
    pub reconnect_max_secs: u64,
    /// Number of complete 59-byte data packets batched into one serial write.
    #[serde(default = "default_batch_chunks")]
    pub batch_chunks: usize,
    /// Heartbeat file touched after every frame successfully sent to the LCD.
    #[serde(default = "default_heartbeat")]
    pub heartbeat: PathBuf,
    /// Offset of the wall clock shown in the status bar in minutes from UTC.
    #[serde(default)]
    pub clock_utc_offset_minutes: i32,
}

impl DisplayConfig {
    pub fn frame_interval(&self) -> Duration {
        Duration::from_millis(self.frame_interval_ms)
    }

    pub fn full_refresh(&self) -> Duration {
        Duration::from_secs(self.full_refresh_secs)
    }

    pub fn reconnect_max(&self) -> Duration {
        Duration::from_secs(self.reconnect_max_secs)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.page_seconds == 0 {
            bail!("display.page_seconds must be positive");
        }
        if self.page_seconds.checked_mul(2).is_none() {
            bail!("display.page_seconds overflows duration");
        }
        if self.frame_interval_ms == 0 {
            bail!("display.frame_interval_ms must be positive");
        }
        if self.full_refresh_secs == 0 {
            bail!("display.full_refresh_secs must be positive");
        }
        if self.reconnect_max_secs == 0 {
            bail!("display.reconnect_max_secs must be positive");
        }
        let max_chunks = max_batch_chunks();
        if self.batch_chunks == 0 || self.batch_chunks > max_chunks {
            bail!("display.batch_chunks must be between 1 and {max_chunks}");
        }
        if let Some(pages) = &self.pages {
            let mut seen = HashSet::new();
            let mut has_permanent = false;
            for slug in pages {
                validate_normal_slug("display.pages", slug)?;
                if !seen.insert(slug.as_str()) {
                    bail!("display.pages: duplicate page {slug:?}");
                }
                if PERMANENT_PAGE_SLUGS.contains(&slug.as_str()) {
                    has_permanent = true;
                }
            }
            if !has_permanent {
                bail!(
                    "display.pages must include at least one permanent page ({})",
                    PERMANENT_PAGE_SLUGS.join(", ")
                );
            }
        }
        for (slug, &secs) in &self.durations {
            validate_normal_slug("display.durations", slug)?;
            if secs == 0 {
                bail!("display.durations.{slug} must be positive");
            }
        }
        Ok(())
    }
}

fn validate_normal_slug(field: &str, slug: &str) -> anyhow::Result<()> {
    if matches!(slug, "alarm" | "startup") {
        bail!("{field}: takeover page {slug:?} cannot be configured in rotation");
    }
    if !NORMAL_PAGE_SLUGS.contains(&slug) {
        bail!(
            "{field}: unknown page {slug:?} (expected one of {})",
            NORMAL_PAGE_SLUGS.join(", ")
        );
    }
    Ok(())
}

pub const fn max_batch_chunks() -> usize {
    let (w, h) = asterctl_lcd::DISPLAY_SIZE;
    (w as usize * h as usize * 2).div_ceil(47)
}

const fn default_page_seconds() -> u64 {
    10
}

const fn default_frame_interval_ms() -> u64 {
    1000
}

const fn default_full_refresh_secs() -> u64 {
    30
}

const fn default_reconnect_max_secs() -> u64 {
    30
}

const fn default_batch_chunks() -> usize {
    1
}

fn default_language() -> String {
    "auto".to_owned()
}

fn default_heartbeat() -> PathBuf {
    PathBuf::from("/run/aoostar-lcd/heartbeat")
}
